//! Recall: from a fragment to the exchange, grouped by session, with evidence the user can
//! inspect.
//!
//! * Filters (project, source, role, time, tool, failure) and the text query are applied
//!   **before** grouping, so a session never qualifies on an event the filters exclude.
//! * Results are grouped by session and ranked by each session's best matching event
//!   (BM25 from the engine: conversation text is boosted over tool names and tool output).
//!   Ties break on time (newest first) then session id, so the same snapshot always yields
//!   the same order. Fetching is adaptive: if the top-K is dominated by one noisy session,
//!   K grows up to the engine's limit so that other sessions still surface.
//! * The report distinguishes *no matches*, *no indexed messages*, *unsupported filters*,
//!   *partial coverage* and *stale data*, each with one suggested next action.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jld_core::filter::{TypedFilter, parse_filters, validate_filters};
use jld_core::query::{TextQuery, parse_optional_query};
use jld_engine::{Hit, PayloadMode, SearchRequest};
use jld_sessions::Event;

use crate::disk;
use crate::reference::Reference;
use crate::refresh::{self, RefreshOptions, SourceCoverage};
use crate::store::Project;
use crate::timefmt;
use crate::{
    DEFAULT_SESSIONS, Locations, MAX_RESULTS, OUTPUT_VERSION, Progress, RecallError, Result,
    canonical_root,
};

/// Result ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    /// Best matching event first (default).
    #[default]
    Relevance,
    /// Most recent matching event first.
    Newest,
    Oldest,
}

impl Sort {
    pub fn parse(s: &str) -> Result<Sort> {
        match s {
            "relevance" => Ok(Sort::Relevance),
            "newest" => Ok(Sort::Newest),
            "oldest" => Ok(Sort::Oldest),
            other => Err(RecallError::usage(format!(
                "unknown sort {other:?} (relevance, newest, oldest)"
            ))),
        }
    }
}

/// One recall request.
#[derive(Debug, Clone)]
pub struct RecallRequest<'a> {
    /// Project root; defaults to `cwd`.
    pub project: Option<&'a Path>,
    pub cwd: &'a Path,
    pub query: &'a str,
    /// `user`, `assistant` or `tool`.
    pub role: Option<&'a str>,
    /// Restrict to these approved sources by name.
    pub sources: Vec<String>,
    pub tool: Option<&'a str>,
    pub failed: bool,
    /// `30d`, `12h`, `2w`, `90m`, a local date `2026-12-01`, or a full instant.
    pub since: Option<&'a str>,
    pub until: Option<&'a str>,
    pub sort: Sort,
    /// List events instead of sessions.
    pub ungrouped: bool,
    /// Sessions (or events when ungrouped) to return.
    pub limit: usize,
    /// Do not check sources; answer from the last snapshot and say so.
    pub last_snapshot: bool,
    pub now_ms: i64,
}

impl Default for RecallRequest<'_> {
    fn default() -> RecallRequest<'static> {
        RecallRequest {
            project: None,
            cwd: Path::new("."),
            query: "",
            role: None,
            sources: Vec::new(),
            tool: None,
            failed: false,
            since: None,
            until: None,
            sort: Sort::Relevance,
            ungrouped: false,
            limit: DEFAULT_SESSIONS,
            last_snapshot: false,
            now_ms: 0,
        }
    }
}

/// The resolved time window, shown to the user in their zone.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Window {
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub since_local: Option<String>,
    pub until_local: Option<String>,
    pub zone: String,
}

/// What was asked.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct QueryInfo {
    pub text: String,
    pub role: Option<String>,
    pub sources: Vec<String>,
    pub tool: Option<String>,
    pub failed: bool,
    pub window: Window,
    pub sort: Sort,
    pub grouped: bool,
    pub limit: usize,
}

/// How current the answer is.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Freshness {
    /// `fresh` (sources checked for this answer) or `stale` (`--last-snapshot`).
    pub status: String,
    pub snapshot: u64,
    pub refreshed_at_ms: Option<i64>,
    pub refreshed_local: Option<String>,
    pub checked_at_ms: Option<i64>,
    pub refresh: Option<RefreshSummary>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RefreshSummary {
    pub files_changed: u64,
    pub bytes_read: u64,
    pub duration_ms: u64,
}

/// One matching event.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HitInfo {
    pub reference: String,
    pub id: String,
    pub source: String,
    pub path: String,
    pub line: u64,
    pub session: String,
    pub entry: String,
    pub event_id: String,
    pub time_ms: Option<i64>,
    pub time_local: Option<String>,
    pub role: String,
    pub kind: String,
    pub speaker: String,
    pub tool: Option<String>,
    pub outcome: Option<String>,
    pub excerpt: String,
    pub excerpt_truncated: bool,
    pub score: f32,
}

/// One matching session.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SessionInfo {
    pub session: String,
    pub source: String,
    pub project: Option<String>,
    pub matches: u64,
    pub best_score: f32,
    pub first_time_ms: Option<i64>,
    pub last_time_ms: Option<i64>,
    pub best: HitInfo,
    /// References of up to three further matching events, best first.
    pub more: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ProjectInfo {
    pub key: String,
    pub root: PathBuf,
    pub name: String,
}

/// Overall outcome of a recall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    NoMatches,
    /// The index is empty: nothing visible was recognized, or nothing is in scope.
    NoIndexedMessages,
    /// Results were produced, but some approved sources could not support a filter, are no
    /// longer understood, or hold partially written lines.
    PartialCoverage,
    /// Answered from the last snapshot without checking sources.
    Stale,
}

/// The complete, versioned answer of a recall.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RecallReport {
    pub version: u32,
    pub project: ProjectInfo,
    pub query: QueryInfo,
    pub freshness: Freshness,
    pub coverage: Vec<SourceCoverage>,
    pub status: Status,
    pub notices: Vec<String>,
    /// One specific next action.
    pub next: Option<String>,
    /// The engine's result limit cut the candidate set; more sessions may exist.
    pub truncated: bool,
    pub total_matches: u64,
    pub sessions: Vec<SessionInfo>,
    /// Present when `ungrouped`.
    pub events: Vec<HitInfo>,
}

/// Characters of an excerpt at most.
pub const EXCERPT_CHARS: usize = 240;

/// Run a recall.
pub fn recall(
    locs: &Locations,
    req: &RecallRequest<'_>,
    progress: &dyn Progress,
) -> Result<RecallReport> {
    let now = if req.now_ms > 0 {
        req.now_ms
    } else {
        timefmt::now_ms()
    };
    // ---- validate the request before any source is touched -----------------------------
    let query = parse_optional_query(Some(req.query))?;
    let window = resolve_window(req, now)?;
    if query.is_none()
        && req.role.is_none()
        && req.tool.is_none()
        && !req.failed
        && req.sources.is_empty()
        && window.since_ms.is_none()
        && window.until_ms.is_none()
    {
        return Err(RecallError::usage(
            "recall needs a QUERY or at least one filter",
        ));
    }
    if let Some(role) = req.role
        && !matches!(role, "user" | "assistant" | "tool")
    {
        return Err(RecallError::usage("role must be user, assistant or tool"));
    }
    let limit = req.limit.clamp(1, MAX_RESULTS);
    let zone = timefmt::zone_label(timefmt::local_offset_ms(now));

    let root = canonical_root(req.project.unwrap_or(req.cwd))?;
    let project = match Project::open_root(locs, &root)? {
        Some(p) => p,
        None => {
            let candidates = crate::discover::discover(&root);
            let storage = locs.projects_cache_dir().join(Project::key_for(&root));
            return Err(RecallError::approval(crate::ApprovalInfo {
                command: format!("jld project add --project {}", root.display()),
                free_bytes: disk::free_bytes(&locs.projects_cache_dir()),
                storage,
                candidates: candidates.iter().map(|c| c.summary()).collect(),
                root,
            }));
        }
    };
    let mut state = project.load_state()?;
    let (coverage, unapproved) = if req.last_snapshot {
        (refresh::coverage_of_project(&project, &state), Vec::new())
    } else {
        progress.phase("checking sources");
        let report = refresh::refresh(&project, &mut state, &RefreshOptions::default(), progress)?;
        (report.coverage, report.unapproved)
    };
    let collection = project.open_collection(&state)?.ok_or_else(|| {
        RecallError::unavailable("no snapshot yet; run jld recall without --last-snapshot")
    })?;
    let snapshot = collection.snapshot().map_err(|e| match e {
        jld_engine::EngineError::Unavailable(m) => RecallError::unavailable(m),
        other => RecallError::from(other),
    })?;
    let schema = collection.schema().clone();
    let snapshot_id = snapshot.manifest().update_id;
    let mut notices = Vec::new();
    for c in &unapproved {
        notices.push(format!(
            "a source in a known location is not approved: {} ({} files); approve with `jld project add --project {} --source {} --format {}`",
            c.path.display(),
            disk::thousands(c.files),
            project.config.root.display(),
            c.path.display(),
            c.format
        ));
    }

    // ---- select sources, check filter support ----------------------------------
    let requested = jld_sessions::Requested {
        role: req.role.is_some(),
        tool: req.tool.is_some(),
        failure: req.failed,
    };
    let known: Vec<String> = project.sources().iter().map(|s| s.name.clone()).collect();
    for s in &req.sources {
        if !known.contains(s) {
            return Err(RecallError::usage(format!(
                "unknown source {s:?} (approved: {})",
                if known.is_empty() {
                    "none".to_owned()
                } else {
                    known.join(", ")
                }
            )));
        }
    }
    let mut selected: Vec<crate::store::SourceConfig> = Vec::new();
    let mut unsupported = BTreeMap::<String, Vec<&'static str>>::new();
    for source in project.sources() {
        if !req.sources.is_empty() && !req.sources.contains(&source.name) {
            continue;
        }
        if !source.enabled {
            notices.push(format!(
                "source {:?} is disabled; enable it with `jld project enable {}`",
                source.name, source.name
            ));
            continue;
        }
        let missing = jld_sessions::unsupported_filters(&source.format, requested);
        if missing.is_empty() {
            selected.push(source.clone());
        } else {
            unsupported.insert(source.name.clone(), missing);
        }
    }
    if !unsupported.is_empty() {
        for (name, flags) in &unsupported {
            notices.push(format!(
                "source {name:?} cannot filter by {}; it is left out of this search",
                flags.join(", ")
            ));
        }
        let supported: Vec<String> = selected.iter().map(|s| s.name.clone()).collect();
        if selected.is_empty() {
            let suggestion = project.sources().iter().map(|s| s.name.clone()).find(|n| {
                jld_sessions::unsupported_filters(
                    &project
                        .source(n)
                        .map(|s| s.format.clone())
                        .unwrap_or_default(),
                    requested,
                )
                .is_empty()
            });
            return Err(RecallError::usage(match suggestion {
                Some(s) => format!(
                    "no approved source can filter by {}; narrow the search to the supported source: --source {s}",
                    unsupported
                        .values()
                        .flatten()
                        .copied()
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                None => "no approved source can apply these filters; drop them".to_owned(),
            }));
        } else {
            notices.push(format!(
                "narrow the search to supported sources to make this explicit: --source {}",
                supported.join(" --source ")
            ));
        }
    }
    if selected.is_empty() {
        return Err(RecallError::unavailable(format!(
            "no enabled approved source for project {}; approve one with `jld project add --project {}`",
            project.name(),
            project.config.root.display()
        )));
    }

    // ---- coverage notices --------------------------------------------------------
    let mut partial = false;
    for c in &coverage {
        if !selected.iter().any(|s| s.name == c.name) {
            continue;
        }
        if c.status == crate::refresh::SourceStatus::Incompatible {
            notices.push(format!(
                "source {:?} is no longer understood by the {:?} preset ({} files); the last usable copy is kept, re-enable by updating jld or remove the source",
                c.name, c.format, c.incompatible_files.len()
            ));
            partial = true;
        }
        if c.pending_tails > 0 {
            notices.push(format!(
                "{} file(s) end with a partially written line; it will appear once complete",
                c.pending_tails
            ));
            partial = true;
        }
        if c.malformed > 0 {
            notices.push(format!(
                "{} malformed line(s) were skipped",
                disk::thousands(c.malformed)
            ));
        }
        if c.unrecognized > 0 {
            notices.push(format!(
                "{} line(s) were not understood by the preset",
                disk::thousands(c.unrecognized)
            ));
        }
    }
    let num_docs = snapshot.num_docs();
    if num_docs == 0 {
        let recognized: u64 = coverage.iter().map(|c| c.recognized).sum();
        let out_of_scope: u64 = coverage
            .iter()
            .map(|c| c.out_of_scope + c.unknown_project)
            .sum();
        let next = if recognized == 0 && out_of_scope == 0 {
            Some(format!(
                "no visible messages were recognized; inspect what the sources hold: jld project show --project {}",
                project.config.root.display()
            ))
        } else {
            Some(format!(
                "no indexed message belongs to {}; sessions may have been recorded under another directory: jld project show --project {}",
                project.name(),
                project.config.root.display()
            ))
        };
        return Ok(RecallReport {
            version: OUTPUT_VERSION,
            project: project_info(&project),
            query: query_info(req, &window),
            freshness: freshness(&state, snapshot_id, req.last_snapshot, now),
            coverage,
            status: Status::NoIndexedMessages,
            notices,
            next,
            truncated: false,
            total_matches: 0,
            sessions: Vec::new(),
            events: Vec::new(),
        });
    }

    // ---- search ----------------------------------------------------------------
    let mut session_acc: BTreeMap<String, SessionAcc> = BTreeMap::new();
    let mut all_hits: Vec<(HitInfo, Option<i64>)> = Vec::new();
    let mut truncated;
    let mut k = 50usize.min(MAX_RESULTS);
    loop {
        session_acc.clear();
        all_hits.clear();
        truncated = false;
        for source in &selected {
            let parsed = parse_filters(filter_strings(req, Some(&source.name), &window))?;
            let typed = validate_filters(&schema, &parsed)?;
            let hits = fetch(&snapshot, query.as_ref(), &typed, k)?;
            if hits.len() >= k {
                truncated = true;
            }
            for hit in hits {
                let Some(record) = &hit.record else { continue };
                let ev: Event = match serde_json::from_slice(record) {
                    Ok(ev) => ev,
                    Err(_) => continue,
                };
                let info = hit_info(
                    &project,
                    &collection,
                    snapshot_id,
                    &hit,
                    &ev,
                    query.as_ref(),
                    &zone,
                );
                all_hits.push((info.clone(), ev.time_ms));
                let acc = session_acc
                    .entry(ev.session.clone())
                    .or_insert_with(|| SessionAcc {
                        source: source.name.clone(),
                        project: ev.project.clone(),
                        best: None,
                        best_score: f32::MIN,
                        first: None,
                        last: None,
                        hits: Vec::new(),
                    });
                acc.hits.push((info.clone(), ev.time_ms));
                if info.score > acc.best_score
                    || (info.score == acc.best_score && acc.best.is_none())
                {
                    acc.best_score = info.score;
                    acc.best = Some(info.clone());
                }
                acc.first = min_time(acc.first, ev.time_ms);
                acc.last = max_time(acc.last, ev.time_ms);
            }
        }
        if !req.ungrouped && session_acc.len() < limit && truncated && k < MAX_RESULTS {
            k = if k == 50 { 200 } else { MAX_RESULTS };
            continue;
        }
        break;
    }

    // ---- per-session match counts and ranking -----------------------------------
    let mut sessions: Vec<SessionInfo> = Vec::new();
    for (session, acc) in session_acc {
        let best = acc.best.expect("a session with hits has a best hit");
        let mut sorted_hits = acc.hits.clone();
        sorted_hits.sort_by(|a, b| ranks_before(&a.0, a.1, &b.0, b.1));
        let matches = count_session(
            &snapshot,
            query.as_ref(),
            &schema,
            req,
            &acc.source,
            &session,
            &window,
        )?;
        sessions.push(SessionInfo {
            session: session.clone(),
            source: acc.source.clone(),
            project: acc.project.clone(),
            matches,
            best_score: acc.best_score,
            first_time_ms: acc.first,
            last_time_ms: acc.last,
            best,
            more: sorted_hits
                .iter()
                .skip(1)
                .take(3)
                .map(|(h, _)| h.reference.clone())
                .collect(),
        });
    }
    sessions.sort_by(|a, b| {
        let key = |s: &SessionInfo| {
            let score = -(ord_f32(s.best_score) as i64);
            let time = s.best.time_ms;
            match req.sort {
                Sort::Relevance => (score, neg_time(time), s.session.clone()),
                Sort::Newest => (neg_time(time), score, s.session.clone()),
                Sort::Oldest => (pos_time(time), score, s.session.clone()),
            }
        };
        key(a).cmp(&key(b))
    });
    let total_matches: u64 = sessions.iter().map(|s| s.matches).sum();
    if sessions.len() > limit {
        sessions.truncate(limit);
    }

    all_hits.sort_by(|a, b| {
        let ((ha, ta), (hb, tb)) = ((&a.0, a.1), (&b.0, b.1));
        match req.sort {
            Sort::Relevance => ord_f32(hb.score)
                .cmp(&ord_f32(ha.score))
                .then(neg_time(ta).cmp(&neg_time(tb)))
                .then(ha.source.cmp(&hb.source))
                .then(ha.path.cmp(&hb.path))
                .then(ha.line.cmp(&hb.line)),
            Sort::Newest => neg_time(ta)
                .cmp(&neg_time(tb))
                .then(ord_f32(hb.score).cmp(&ord_f32(ha.score))),
            Sort::Oldest => pos_time(ta)
                .cmp(&pos_time(tb))
                .then(ord_f32(hb.score).cmp(&ord_f32(ha.score))),
        }
    });
    if req.ungrouped && all_hits.len() > limit {
        all_hits.truncate(limit);
        truncated = true;
    }
    // In grouped mode `truncated` means the engine's result limit cut the candidate set
    // (more sessions may exist); showing fewer sessions than match is not truncation.
    if !req.ungrouped && !truncated {
        truncated = false;
    }

    // ---- status and next action -----------------------------------------------
    let mut status = if req.last_snapshot {
        Status::Stale
    } else {
        Status::Ok
    };
    if sessions.is_empty() && all_hits.is_empty() {
        status = Status::NoMatches;
    } else if partial && status == Status::Ok {
        status = Status::PartialCoverage;
    }
    if req.last_snapshot {
        let when = state
            .last_refresh
            .as_ref()
            .map(|r| timefmt::ago(now, r.at_ms))
            .unwrap_or_else(|| "never".to_owned());
        notices.push(format!(
            "showing the last snapshot (refreshed {when}); sources were not checked — run without --last-snapshot to refresh"
        ));
    }
    let next = if status == Status::NoMatches {
        Some(no_match_next(req, &window, &project))
    } else if let Some(best) = sessions.first() {
        Some(format!(
            "jld context {} --before 2 --after 4",
            best.best.reference
        ))
    } else {
        all_hits
            .first()
            .map(|(h, _)| format!("jld context {} --before 2 --after 4", h.reference))
    };

    Ok(RecallReport {
        version: OUTPUT_VERSION,
        project: project_info(&project),
        query: query_info(req, &window),
        freshness: freshness(&state, snapshot_id, req.last_snapshot, now),
        coverage,
        status,
        notices,
        next,
        truncated,
        total_matches,
        sessions,
        events: if req.ungrouped {
            all_hits.into_iter().map(|(h, _)| h).collect()
        } else {
            Vec::new()
        },
    })
}

/// The per-source K strategy cannot see beyond the engine's result limit.
fn fetch(
    snapshot: &jld_engine::Snapshot,
    query: Option<&TextQuery>,
    filters: &[TypedFilter<'_>],
    k: usize,
) -> Result<Vec<Hit>> {
    let req = SearchRequest {
        query,
        filters,
        k,
        payload: PayloadMode::Record,
        after: None,
    };
    Ok(snapshot.search(&req, None)?)
}

fn count_session(
    snapshot: &jld_engine::Snapshot,
    query: Option<&TextQuery>,
    schema: &jld_core::schema::Schema,
    req: &RecallRequest<'_>,
    source: &str,
    session: &str,
    window: &Window,
) -> Result<u64> {
    let mut strings = filter_strings(req, Some(source), window);
    strings.push(format!(
        "/session={}",
        serde_json::to_string(session).unwrap()
    ));
    let parsed = parse_filters(&strings)?;
    let typed = validate_filters(schema, &parsed)?;
    Ok(snapshot.count_matching(query, &typed)?)
}

fn no_match_next(req: &RecallRequest<'_>, window: &Window, project: &Project) -> String {
    if window.since_ms.is_some() || window.until_ms.is_some() {
        return "nothing in the time window; widen it (a larger --since) or drop the window"
            .to_owned();
    }
    if req.role.is_some() || req.tool.is_some() || req.failed {
        return "nothing matches these filters; drop one (for example --role) and search again"
            .to_owned();
    }
    let _ = project;
    "nothing matches; try fewer or different words (no stemming: 'run' does not match 'running'), or list what is indexed: jld project show".to_owned()
}

struct SessionAcc {
    source: String,
    project: Option<String>,
    best: Option<HitInfo>,
    best_score: f32,
    first: Option<i64>,
    last: Option<i64>,
    hits: Vec<(HitInfo, Option<i64>)>,
}

fn ranks_before(a: &HitInfo, ta: Option<i64>, b: &HitInfo, tb: Option<i64>) -> std::cmp::Ordering {
    ord_f32(b.score)
        .cmp(&ord_f32(a.score))
        .then(neg_time(ta).cmp(&neg_time(tb)))
        .then(a.id.cmp(&b.id))
}

fn ord_f32(s: f32) -> u32 {
    let b = s.to_bits();
    b ^ ((((b >> 31) as i32) >> 1) as u32)
}

fn neg_time(t: Option<i64>) -> i64 {
    -t.unwrap_or(i64::MIN / 2)
}

fn pos_time(t: Option<i64>) -> i64 {
    t.unwrap_or(i64::MIN / 2)
}

fn min_time(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, b) => b,
    }
}

fn max_time(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, b) => b,
    }
}

pub fn project_info(project: &Project) -> ProjectInfo {
    ProjectInfo {
        key: project.key.clone(),
        root: project.config.root.clone(),
        name: project.name(),
    }
}

pub fn freshness(
    state: &crate::store::State,
    snapshot: u64,
    last_snapshot: bool,
    now: i64,
) -> Freshness {
    Freshness {
        status: if last_snapshot {
            "stale".to_owned()
        } else {
            "fresh".to_owned()
        },
        snapshot,
        refreshed_at_ms: state.last_refresh.as_ref().map(|r| r.at_ms),
        refreshed_local: state
            .last_refresh
            .as_ref()
            .map(|r| timefmt::format_local_zoned(r.at_ms)),
        checked_at_ms: (!last_snapshot).then_some(now),
        refresh: state.last_refresh.as_ref().map(|r| RefreshSummary {
            files_changed: r.files_changed,
            bytes_read: r.bytes_read,
            duration_ms: r.duration_ms,
        }),
    }
}

fn query_info(req: &RecallRequest<'_>, window: &Window) -> QueryInfo {
    QueryInfo {
        text: req.query.to_owned(),
        role: req.role.map(str::to_owned),
        sources: req.sources.clone(),
        tool: req.tool.map(str::to_owned),
        failed: req.failed,
        window: window.clone(),
        sort: req.sort,
        grouped: !req.ungrouped,
        limit: req.limit,
    }
}

fn resolve_window(req: &RecallRequest<'_>, now: i64) -> Result<Window> {
    let bound = |v: Option<&str>, name: &str| -> Result<Option<i64>> {
        match v {
            None => Ok(None),
            Some(s) => timefmt::parse_window_bound(s, now).map(Some).ok_or_else(|| {
                RecallError::usage(format!(
                    "cannot read {name} {s:?}: use a relative span (30d, 12h, 2w, 90m), a local date (2026-12-01) or a full instant"
                ))
            }),
        }
    };
    let since_ms = bound(req.since, "--since")?;
    let until_ms = bound(req.until, "--until")?;
    if let (Some(s), Some(u)) = (since_ms, until_ms)
        && s > u
    {
        return Err(RecallError::usage("--since is after --until"));
    }
    Ok(Window {
        since_local: since_ms.map(timefmt::format_local_zoned),
        until_local: until_ms.map(timefmt::format_local_zoned),
        zone: timefmt::zone_label(timefmt::local_offset_ms(now)),
        since_ms,
        until_ms,
    })
}

fn filter_strings(req: &RecallRequest<'_>, source: Option<&str>, window: &Window) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(s) = source {
        out.push(format!("/source={}", serde_json::to_string(s).unwrap()));
    }
    if let Some(role) = req.role {
        out.push(format!("/role={}", serde_json::to_string(role).unwrap()));
    }
    if let Some(tool) = req.tool {
        out.push(format!("/tool={}", serde_json::to_string(tool).unwrap()));
    }
    if req.failed {
        out.push("/outcome=\"error\"".to_owned());
    }
    if let Some(s) = window.since_ms {
        out.push(format!("/time_ms>={s}"));
    }
    if let Some(u) = window.until_ms {
        out.push(format!("/time_ms<{u}"));
    }
    out
}

/// Build the public description of one hit.
pub fn hit_info(
    project: &Project,
    collection: &jld_engine::Collection,
    snapshot: u64,
    hit: &Hit,
    ev: &Event,
    query: Option<&TextQuery>,
    zone: &str,
) -> HitInfo {
    let reference = reference_for(project, collection, snapshot, hit, ev).encode();
    // Tool events have no text of their own: show what they are and how they ended.
    let (excerpt, excerpt_truncated) = if ev.kind == "message" {
        excerpt(ev.visible_text(), query, EXCERPT_CHARS)
    } else {
        let tool = ev.tool.as_deref().unwrap_or("?");
        let what = match (ev.kind.as_str(), ev.outcome.as_deref()) {
            ("tool_call", _) => format!("{tool} (call)"),
            (_, Some("ok")) => format!("{tool} → ok"),
            (_, Some("error")) => format!("{tool} → error"),
            _ => format!("{tool} → outcome unknown"),
        };
        (what, false)
    };
    HitInfo {
        reference: reference.clone(),
        id: hit.id.clone(),
        source: ev.source.clone(),
        path: ev.path.clone(),
        line: ev.line,
        session: ev.session.clone(),
        entry: ev.entry.clone(),
        event_id: ev.event_id.clone(),
        time_ms: ev.time_ms,
        time_local: ev.time_ms.map(|ms| {
            format!(
                "{} {}",
                timefmt::format_short(ms, timefmt::local_offset_ms(ms)),
                zone
            )
        }),
        role: ev.role.clone(),
        kind: ev.kind.clone(),
        speaker: ev.speaker.clone(),
        tool: ev.tool.clone(),
        outcome: ev.outcome.clone(),
        excerpt,
        excerpt_truncated,
        score: hit.score,
    }
}

pub fn reference_for(
    project: &Project,
    _collection: &jld_engine::Collection,
    snapshot: u64,
    hit: &Hit,
    ev: &Event,
) -> Reference {
    Reference {
        v: 1,
        p: project.key.clone(),
        i: hit.id.clone(),
        s: snapshot,
        src: ev.source.clone(),
        line: ev.line,
        sess: ev.session.clone(),
        e: ev.event_id.clone(),
    }
}

/// A match-centered excerpt: collapses whitespace, escapes control characters, and shows
/// the window around the first occurrence of a query clause — so a phrase near the end of a
/// 1 MiB message is still visible.
pub fn excerpt(text: &str, query: Option<&TextQuery>, max_chars: usize) -> (String, bool) {
    let collapsed = collapse(text);
    let chars: Vec<char> = collapsed.chars().collect();
    let truncated = chars.len() > max_chars;
    let find = |tokens: &[String]| -> Option<(usize, usize)> {
        let analyzed = jld_core::analyzer::analyze(&collapsed).ok()?;
        for (i, t) in analyzed.iter().enumerate() {
            if i + tokens.len() > analyzed.len() {
                break;
            }
            if analyzed[i..i + tokens.len()]
                .iter()
                .map(|t| t.term.as_str())
                .eq(tokens.iter().map(String::as_str))
            {
                let end = analyzed[i + tokens.len() - 1].end;
                return Some((t.start, end));
            }
        }
        None
    };
    let mut match_range = None;
    if let Some(q) = query {
        for clause in q.clauses.iter().filter(|c| !c.is_excluded()) {
            if let Some(r) = find(clause.tokens()) {
                match_range = Some(r);
                break;
            }
        }
    }
    let byte_to_char = |b: usize| collapsed[..b.min(collapsed.len())].chars().count();
    let (start, end) = match match_range {
        Some((ms, _)) => {
            let mc = byte_to_char(ms);
            let start = mc.saturating_sub(max_chars / 3);
            (start, (start + max_chars).min(chars.len()))
        }
        None => (0, max_chars.min(chars.len())),
    };
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(chars[start..end].iter());
    if end < chars.len() {
        out.push('…');
    }
    (out, truncated || start > 0)
}

fn collapse(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_space = false;
    for c in text.chars() {
        if c.is_control() || c == '\u{2028}' || c == '\u{2029}' {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(c);
            last_space = c == ' ';
        }
    }
    out.trim().to_owned()
}

/// Plain-text rendering of a report, for a terminal or a pipe (no colours, control
/// characters escaped).
pub fn render_text(report: &RecallReport) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let root = crate::tilde(&report.project.root.display().to_string());
    let _ = writeln!(out, "Project   {} ({})", report.project.name, root);
    let fresh = match report.freshness.status.as_str() {
        "stale" => "last snapshot, not checked".to_owned(),
        _ => report
            .freshness
            .refreshed_at_ms
            .map(|ms| {
                format!(
                    "checked {}",
                    timefmt::ago(report.freshness.checked_at_ms.unwrap_or(ms), ms)
                )
            })
            .unwrap_or_else(|| "checked just now".to_owned()),
    };
    let n = if report.query.grouped {
        report.sessions.len()
    } else {
        report.events.len()
    };
    let what = if report.query.grouped {
        "session"
    } else {
        "event"
    };
    let _ = writeln!(
        out,
        "{} matching {what}{} · {fresh}",
        n,
        if n == 1 { "" } else { "s" }
    );
    if let Some(w) = &report.query.window.since_local {
        let _ = write!(out, "Window    since {w}");
        match &report.query.window.until_local {
            Some(u) => {
                let _ = writeln!(out, " until {u}");
            }
            None => {
                let _ = writeln!(out);
            }
        }
    }
    for notice in &report.notices {
        let _ = writeln!(out, "Note      {notice}");
    }
    match report.status {
        Status::NoMatches | Status::NoIndexedMessages => {
            let _ = writeln!(
                out,
                "No {}{}",
                what,
                if report.status == Status::NoIndexedMessages {
                    " indexed for this project"
                } else {
                    " matched"
                }
            );
        }
        _ => {}
    }
    if report.query.grouped {
        for (i, s) in report.sessions.iter().enumerate() {
            let when = s
                .best
                .time_ms
                .map(|ms| timefmt::format_short(ms, timefmt::local_offset_ms(ms)))
                .unwrap_or_else(|| "no date".to_owned());
            let _ = writeln!(
                out,
                "{}  {when} · {} · {} match{} · {}:{}",
                i + 1,
                s.source,
                s.matches,
                if s.matches == 1 { "" } else { "es" },
                s.best.path,
                s.best.line
            );
            let _ = writeln!(out, "   {:<10} {}", s.best.speaker, s.best.excerpt);
            let _ = writeln!(out, "   {:<10} {}", "Reference", s.best.reference);
            let _ = writeln!(
                out,
                "   {:<10} jld context {} --before 2 --after 4",
                "Open", s.best.reference
            );
        }
    } else {
        for h in &report.events {
            let when = h.time_local.clone().unwrap_or_else(|| "no date".to_owned());
            let _ = writeln!(
                out,
                "{when} · {} · {} · {}:{} · {:.3}",
                h.source, h.speaker, h.path, h.line, h.score
            );
            let _ = writeln!(out, "   {}", h.excerpt);
            let _ = writeln!(out, "   Reference {}", h.reference);
        }
    }
    if report.truncated {
        let _ = writeln!(
            out,
            "Truncated  more matches exist than the result limit shows; narrow with filters or --since"
        );
    }
    if let Some(next) = &report.next {
        let _ = writeln!(out, "Next      {next}");
    }
    out
}
