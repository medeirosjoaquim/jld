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

use std::collections::{BTreeMap, BTreeSet};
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

/// Conservative label of the outcome evidence found near a session's matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    Confirmed,
    SuccessReported,
    ToolSuccessOnly,
    Rejected,
    Ambiguous,
    Unresolved,
}

impl EvidenceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EvidenceKind::Confirmed => "confirmed",
            EvidenceKind::SuccessReported => "success_reported",
            EvidenceKind::ToolSuccessOnly => "tool_success_only",
            EvidenceKind::Rejected => "rejected",
            EvidenceKind::Ambiguous => "ambiguous",
            EvidenceKind::Unresolved => "unresolved",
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
    /// Short `@…` ID for the current project snapshot, when issued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_id: Option<String>,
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
    /// Raw BM25 score of the chosen `best` event.
    pub best_score: f32,
    /// Score used to order sessions: the session's best-event score adjusted by the
    /// bounded evidence rerank pass (equal to `best_score` when reranking is not applied).
    pub rank_score: f32,
    pub first_time_ms: Option<i64>,
    pub last_time_ms: Option<i64>,
    pub best: HitInfo,
    /// References of up to three further matching events, best first.
    pub more: Vec<String>,
    /// Non-matching turns near the result that explain or confirm the outcome. They are
    /// context, not query matches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nearby: Vec<NearbyTurn>,
    /// Conservative outcome-evidence label from the rerank pass, when reranked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<EvidenceKind>,
}

/// One non-matching turn shown separately as surrounding context.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NearbyTurn {
    pub reference: String,
    pub line: u64,
    pub time_ms: Option<i64>,
    pub time_local: Option<String>,
    pub speaker: String,
    pub role: String,
    pub kind: String,
    pub tool: Option<String>,
    pub outcome: Option<String>,
    pub excerpt: String,
    pub excerpt_truncated: bool,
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
    let mut k = if req.ungrouped {
        limit.clamp(1, MAX_RESULTS)
    } else {
        50usize.min(MAX_RESULTS)
    };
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
            rank_score: acc.best_score,
            first_time_ms: acc.first,
            last_time_ms: acc.last,
            best,
            more: sorted_hits
                .iter()
                .skip(1)
                .take(3)
                .map(|(h, _)| h.reference.clone())
                .collect(),
            nearby: Vec::new(),
            evidence: None,
        });
    }
    // Bounded evidence rerank over distinct matching turns and nearby outcomes. Explicit
    // chronological sorts and the ungrouped event view keep their own ordering.
    if !req.ungrouped && req.sort == Sort::Relevance && query.is_some() {
        rerank_sessions(
            &snapshot,
            &collection,
            &project,
            &schema,
            snapshot_id,
            &zone,
            query.as_ref(),
            req,
            &window,
            &mut sessions,
        )?;
    }
    sessions.sort_by(|a, b| {
        let key = |s: &SessionInfo| {
            let score = -(ord_f32(s.rank_score) as i64);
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

    let mut report = RecallReport {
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
    };
    assign_short_ids(&project, snapshot_id, &mut report)?;
    Ok(report)
}

/// Register every reference the report can show and attach its `@…` ID.
fn assign_short_ids(project: &Project, snapshot: u64, report: &mut RecallReport) -> Result<()> {
    let mut refs: Vec<String> = Vec::new();
    for s in &report.sessions {
        refs.push(s.best.reference.clone());
        refs.extend(s.more.iter().cloned());
        refs.extend(s.nearby.iter().map(|n| n.reference.clone()));
    }
    refs.extend(report.events.iter().map(|h| h.reference.clone()));
    let ids = crate::short::register(project, snapshot, &refs)?;
    for s in &mut report.sessions {
        s.best.short_id = ids.get(&s.best.reference).cloned();
    }
    for h in &mut report.events {
        h.short_id = ids.get(&h.reference).cloned();
    }
    Ok(())
}

/// Maximum sessions inspected by the bounded evidence rerank pass.
const RERANK_SESSIONS: usize = 32;
/// Maximum matching events fetched per session during reranking.
const RERANK_MATCHES: usize = 24;
/// Maximum session events loaded for nearby evidence (file order, first N).
const RERANK_EVENTS: usize = 400;
/// Maximum non-matching turns shown as nearby context.
const NEARBY_LIMIT: usize = 3;
/// Characters of a nearby turn's excerpt.
const NEARBY_CHARS: usize = 160;

struct Evidence {
    adjustment: f32,
    confirmed_line: Option<u64>,
    kind: EvidenceKind,
    branch: Option<BTreeSet<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UserFeedback {
    Positive,
    Negative,
    Question,
    Neutral,
}

fn normalize_dedup(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn feedback_tokens(text: &str) -> Vec<String> {
    let cleaned = text
        .to_lowercase()
        .replace(['\'', '\u{2019}'], "")
        .replace(['\u{2018}', '\u{201c}', '\u{201d}'], " ");
    cleaned
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

fn has_sequence(tokens: &[String], words: &[&str]) -> bool {
    if words.is_empty() || tokens.len() < words.len() {
        return false;
    }
    tokens
        .windows(words.len())
        .any(|w| w.iter().zip(words).all(|(a, b)| a == b))
}

fn has_negative_feedback(text: &str) -> bool {
    let tokens = feedback_tokens(text);
    if tokens.is_empty() {
        return false;
    }
    if matches!(tokens[0].as_str(), "no" | "nope" | "not") {
        return true;
    }
    const NEGATIVE_WORDS: [&str; 11] = [
        "failed", "fails", "fail", "failing", "failure", "broken", "wrong", "error", "but",
        "however", "though",
    ];
    if tokens.iter().any(|t| NEGATIVE_WORDS.contains(&t.as_str())) {
        return true;
    }
    const NEGATIVE_SEQUENCES: &[&[&str]] = &[
        &["still", "fail"],
        &["still", "fails"],
        &["still", "failing"],
        &["still", "broken"],
        &["still", "not"],
        &["doesnt", "work"],
        &["does", "not", "work"],
        &["didnt", "work"],
        &["did", "not", "work"],
        &["not", "fixed"],
        &["not", "solved"],
        &["not", "working"],
        &["not", "resolved"],
    ];
    NEGATIVE_SEQUENCES
        .iter()
        .any(|seq| has_sequence(&tokens, seq))
}

fn has_positive_feedback(text: &str) -> bool {
    let tokens = feedback_tokens(text);
    const POSITIVE_WORDS: [&str; 20] = [
        "thanks",
        "thank",
        "great",
        "perfect",
        "confirmed",
        "confirm",
        "solved",
        "fixed",
        "resolved",
        "resolve",
        "ship",
        "works",
        "working",
        "unblocked",
        "awesome",
        "nice",
        "lgtm",
        "excellent",
        "succeeded",
        "success",
    ];
    if tokens.iter().any(|t| POSITIVE_WORDS.contains(&t.as_str())) {
        return true;
    }
    const POSITIVE_SEQUENCES: &[&[&str]] = &[
        &["that", "fixed"],
        &["that", "solved"],
        &["that", "worked"],
        &["looks", "good"],
    ];
    POSITIVE_SEQUENCES
        .iter()
        .any(|seq| has_sequence(&tokens, seq))
}

fn classify_user_followup(text: &str) -> UserFeedback {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return UserFeedback::Neutral;
    }
    if has_negative_feedback(trimmed) {
        return UserFeedback::Negative;
    }
    if trimmed.contains('?') {
        return UserFeedback::Question;
    }
    if has_positive_feedback(trimmed) {
        UserFeedback::Positive
    } else {
        UserFeedback::Neutral
    }
}

fn in_window(ev: &Event, window: &Window) -> bool {
    match ev.time_ms {
        Some(t) => window.since_ms.is_none_or(|s| t >= s) && window.until_ms.is_none_or(|u| t < u),
        None => true,
    }
}

/// The strongest branch chain so far: `(adjustment, kind priority)`, chain index, outcome and entries.
struct ChainBest {
    rank: (f32, u8),
    outcome: BranchOutcome,
    entries: BTreeSet<String>,
}

struct BranchOutcome {
    adjustment: f32,
    confirmed_line: Option<u64>,
    kind: EvidenceKind,
    error_results: usize,
}

fn kind_priority(kind: EvidenceKind) -> u8 {
    match kind {
        EvidenceKind::Confirmed => 5,
        EvidenceKind::SuccessReported => 4,
        EvidenceKind::ToolSuccessOnly => 3,
        EvidenceKind::Ambiguous => 2,
        EvidenceKind::Rejected => 1,
        EvidenceKind::Unresolved => 0,
    }
}

/// Score outcome evidence on one branch chain. Only events on this chain are considered;
/// callers pick one chain per session so sibling branches never lend each other success.
fn analyze_chain(
    events: &[&Event],
    earliest_line: u64,
    match_entries: &BTreeSet<&str>,
    window: &Window,
) -> BranchOutcome {
    let mut ok_lines: Vec<u64> = Vec::new();
    let mut error_lines: Vec<u64> = Vec::new();
    let mut explanation = false;
    for ev in events {
        if !in_window(ev, window) {
            continue;
        }
        if ev.kind == "tool_result" {
            match ev.outcome.as_deref() {
                Some("ok") if ev.line > earliest_line => ok_lines.push(ev.line),
                Some("error") if ev.line > earliest_line => error_lines.push(ev.line),
                _ => {}
            }
        }
        if ev.role == "assistant"
            && ev.kind == "message"
            && ev.line > earliest_line
            && !ev.visible_text().trim().is_empty()
            && !match_entries.contains(ev.entry.as_str())
        {
            explanation = true;
        }
    }
    let error_results = error_lines.len();
    let latest_ok = ok_lines.iter().copied().max();
    let latest_error = error_lines.iter().copied().max();

    let mut kind = EvidenceKind::Unresolved;
    let mut confirmed_line = None;
    let mut outcome_adjustment = 0.0f32;

    let success_stands = match (latest_ok, latest_error) {
        (Some(ok), Some(err)) => ok > err,
        (Some(_), None) => true,
        _ => false,
    };
    if let Some(ok_line) = latest_ok
        && success_stands
    {
        let assistants: Vec<&Event> = events
            .iter()
            .copied()
            .filter(|e| {
                in_window(e, window)
                    && e.line > ok_line
                    && e.role == "assistant"
                    && e.kind == "message"
                    && !e.visible_text().trim().is_empty()
            })
            .collect();
        let users: Vec<&Event> = events
            .iter()
            .copied()
            .filter(|e| {
                in_window(e, window)
                    && e.line > ok_line
                    && e.role == "user"
                    && e.kind == "message"
                    && !e.visible_text().trim().is_empty()
            })
            .collect();
        if users.is_empty() {
            if let Some(a) = assistants.iter().max_by_key(|e| e.line) {
                if has_negative_feedback(a.visible_text()) {
                    kind = EvidenceKind::Rejected;
                    outcome_adjustment = 0.0;
                } else {
                    kind = EvidenceKind::SuccessReported;
                    outcome_adjustment = 0.8;
                }
            } else {
                kind = EvidenceKind::ToolSuccessOnly;
                outcome_adjustment = 0.15;
            }
        } else {
            let last_user = users
                .iter()
                .max_by_key(|e| e.line)
                .expect("users is non-empty");
            let feedback = classify_user_followup(last_user.visible_text());
            let assistant_before = assistants
                .iter()
                .filter(|a| a.line < last_user.line)
                .max_by_key(|a| a.line);
            let assistant_negative =
                assistant_before.is_some_and(|a| has_negative_feedback(a.visible_text()));
            match feedback {
                UserFeedback::Positive if assistant_before.is_some() && !assistant_negative => {
                    kind = EvidenceKind::Confirmed;
                    outcome_adjustment = 2.5;
                    confirmed_line = Some(last_user.line);
                }
                UserFeedback::Negative => {
                    kind = EvidenceKind::Rejected;
                    outcome_adjustment = 0.0;
                }
                UserFeedback::Positive | UserFeedback::Question | UserFeedback::Neutral => {
                    kind = EvidenceKind::Ambiguous;
                    outcome_adjustment = 0.0;
                }
            }
        }
    } else if latest_ok.is_some() && latest_error.is_some() {
        // A later failure contradicts the earlier success.
        kind = EvidenceKind::Rejected;
    } else {
        // No successful tool result: never infer resolution from turn order.
        let last_user = events
            .iter()
            .copied()
            .filter(|e| {
                in_window(e, window)
                    && e.line > earliest_line
                    && e.role == "user"
                    && e.kind == "message"
                    && !e.visible_text().trim().is_empty()
            })
            .max_by_key(|e| e.line);
        if last_user
            .is_some_and(|u| classify_user_followup(u.visible_text()) == UserFeedback::Negative)
        {
            kind = EvidenceKind::Rejected;
        }
    }

    let mut adjustment = outcome_adjustment;
    if explanation {
        adjustment += 0.25;
    }
    adjustment -= 0.15 * (error_results.min(4)) as f32;
    BranchOutcome {
        adjustment,
        confirmed_line,
        kind,
        error_results,
    }
}

fn build_branch_chains(pairs: &[(Hit, Event)]) -> Vec<Vec<String>> {
    struct Node {
        entry: String,
        line: u64,
        parent: Option<String>,
    }
    let mut nodes: Vec<Node> = Vec::new();
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    for (_, ev) in pairs {
        if let Some(&i) = index.get(&ev.entry) {
            if nodes[i].parent.is_none()
                && let Some(p) = ev.parent_id.as_deref()
                && !p.is_empty()
            {
                nodes[i].parent = Some(p.to_owned());
            }
        } else {
            index.insert(ev.entry.clone(), nodes.len());
            nodes.push(Node {
                entry: ev.entry.clone(),
                line: ev.line,
                parent: ev
                    .parent_id
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned),
            });
        }
    }
    if nodes.is_empty() {
        return Vec::new();
    }
    let known: BTreeSet<String> = nodes.iter().map(|n| n.entry.clone()).collect();
    let has_links = nodes
        .iter()
        .any(|n| n.parent.as_deref().is_some_and(|p| known.contains(p)));
    if !has_links {
        return vec![nodes.into_iter().map(|n| n.entry).collect()];
    }
    let line_of: BTreeMap<&str, u64> = nodes.iter().map(|n| (n.entry.as_str(), n.line)).collect();
    let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut roots: Vec<String> = Vec::new();
    for n in &nodes {
        match n.parent.as_deref() {
            Some(p) if known.contains(p) => children
                .entry(p.to_owned())
                .or_default()
                .push(n.entry.clone()),
            _ => roots.push(n.entry.clone()),
        }
    }
    for kids in children.values_mut() {
        kids.sort_by_key(|e| (line_of.get(e.as_str()).copied().unwrap_or(0), e.clone()));
    }
    roots.sort_by_key(|e| (line_of.get(e.as_str()).copied().unwrap_or(0), e.clone()));
    let mut chains = Vec::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    fn walk(
        entry: &str,
        children: &BTreeMap<String, Vec<String>>,
        path: &mut Vec<String>,
        visited: &mut BTreeSet<String>,
        chains: &mut Vec<Vec<String>>,
    ) {
        if path.len() > 512 || path.iter().any(|p| p == entry) {
            return;
        }
        visited.insert(entry.to_owned());
        path.push(entry.to_owned());
        match children.get(entry) {
            Some(kids) if !kids.is_empty() => {
                for kid in kids {
                    walk(kid, children, path, visited, chains);
                }
            }
            _ => chains.push(path.clone()),
        }
        path.pop();
    }
    for root in &roots {
        let mut path = Vec::new();
        walk(root, &children, &mut path, &mut visited, &mut chains);
    }
    // Any cycle-only entries not reached from a root are handled as one file-order chain.
    for n in &nodes {
        if !visited.contains(&n.entry) {
            chains.push(vec![n.entry.clone()]);
        }
    }
    if chains.is_empty() {
        vec![nodes.into_iter().map(|n| n.entry).collect()]
    } else {
        chains
    }
}

/// Bounded reranking pass over distinct matching turns and nearby evidence.
///
/// The base score is the session's best raw BM25 hit. The adjustment is deliberately
/// structural and independent of fixture words or dates:
/// * a successful tool result followed by an assistant turn and a clearly positive later
///   user confirmation is the strongest signal (+2.5);
/// * a successful tool result plus a follow-up assistant turn without user feedback is
///   weaker (+0.8); a successful tool result alone is only a small hint (+0.15) because it
///   cannot establish that the user's problem was solved;
/// * rejection, questions, topic changes and ambiguous follow-ups earn no confirmation
///   bonus; a later failure or rejection contradicts an earlier success;
/// * evidence is evaluated per branch chain using parent links, so a sibling branch never
///   lends success to a failing branch;
/// * a non-matching assistant explanation after a match adds a small amount (+0.25);
/// * distinct matching turns add a small amount, while duplicate matching text and errors
///   on the chosen branch are discounted (repeated retries).
///
/// BM25 magnitude grows with corpus statistics (IDF), so the raw best-event score is
/// compressed into a bounded lexical prior (at most 4) before adding the structural
/// adjustment. Lexical relevance still orders otherwise-equal sessions, but repeated
/// keyword-stuffed failures cannot drown out a confirmed outcome across corpus sizes.
#[allow(clippy::too_many_arguments)]
fn rerank_sessions(
    snapshot: &jld_engine::Snapshot,
    collection: &jld_engine::Collection,
    project: &Project,
    schema: &jld_core::schema::Schema,
    snapshot_id: u64,
    zone: &str,
    query: Option<&TextQuery>,
    req: &RecallRequest<'_>,
    window: &Window,
    sessions: &mut [SessionInfo],
) -> Result<()> {
    // Bounded pool: sessions already near the top by raw BM25.
    let mut order: Vec<usize> = (0..sessions.len()).collect();
    order.sort_by(|&a, &b| {
        ord_f32(sessions[b].best_score)
            .cmp(&ord_f32(sessions[a].best_score))
            .then(neg_time(sessions[a].best.time_ms).cmp(&neg_time(sessions[b].best.time_ms)))
            .then(sessions[a].session.cmp(&sessions[b].session))
    });
    order.truncate(RERANK_SESSIONS);
    for idx in order {
        let source = sessions[idx].source.clone();
        let session = sessions[idx].session.clone();
        let matches = session_matches(
            snapshot,
            collection,
            project,
            schema,
            snapshot_id,
            zone,
            query,
            req,
            &source,
            &session,
            window,
        )?;
        if matches.is_empty() {
            continue;
        }
        let anchor = matches.iter().map(|h| h.line).max().unwrap_or(1);
        let pairs = load_session_pairs(
            snapshot,
            schema,
            &source,
            &session,
            RERANK_EVENTS,
            Some(anchor),
        )?;
        let evidence = analyze_evidence(&pairs, &matches, query, window);
        let chosen = pick_best_hit(&matches, &evidence);
        let base = sessions[idx]
            .best_score
            .max(matches.iter().map(|h| h.score).fold(f32::MIN, f32::max));
        let match_entries: BTreeSet<String> = matches.iter().map(|h| h.entry.clone()).collect();
        let mut sorted = matches.clone();
        sorted.sort_by(|a, b| ranks_before(a, a.time_ms, b, b.time_ms));
        let more = sorted
            .iter()
            .filter(|h| h.id != chosen.id)
            .take(3)
            .map(|h| h.reference.clone())
            .collect();
        let nearby = build_nearby(
            &pairs,
            &chosen,
            &match_entries,
            evidence.branch.as_ref(),
            project,
            collection,
            snapshot_id,
            zone,
            query,
        );
        let lexical = base.max(0.0) / (1.0 + base.max(0.0) / 4.0);
        let s = &mut sessions[idx];
        s.best_score = chosen.score;
        s.rank_score = lexical + evidence.adjustment;
        s.best = chosen;
        s.more = more;
        s.nearby = nearby;
        s.evidence = Some(evidence.kind);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn session_matches(
    snapshot: &jld_engine::Snapshot,
    collection: &jld_engine::Collection,
    project: &Project,
    schema: &jld_core::schema::Schema,
    snapshot_id: u64,
    zone: &str,
    query: Option<&TextQuery>,
    req: &RecallRequest<'_>,
    source: &str,
    session: &str,
    window: &Window,
) -> Result<Vec<HitInfo>> {
    let mut strings = filter_strings(req, Some(source), window);
    strings.push(format!(
        "/session={}",
        serde_json::to_string(session).unwrap()
    ));
    let parsed = parse_filters(&strings)?;
    let typed = validate_filters(schema, &parsed)?;
    let hits = fetch(snapshot, query, &typed, RERANK_MATCHES)?;
    let mut out = Vec::new();
    for hit in hits {
        let Some(record) = &hit.record else { continue };
        let Ok(ev) = serde_json::from_slice::<Event>(record) else {
            continue;
        };
        out.push(hit_info(
            project,
            collection,
            snapshot_id,
            &hit,
            &ev,
            query,
            zone,
        ));
    }
    Ok(out)
}

fn load_session_pairs(
    snapshot: &jld_engine::Snapshot,
    schema: &jld_core::schema::Schema,
    source: &str,
    session: &str,
    max: usize,
    anchor_line: Option<u64>,
) -> Result<Vec<(Hit, Event)>> {
    let mut strings = vec![
        format!("/source={}", serde_json::to_string(source).unwrap()),
        format!("/session={}", serde_json::to_string(session).unwrap()),
    ];
    if let Some(anchor) = anchor_line {
        let half = (max as u64) / 2;
        let start = anchor.saturating_sub(half).max(1);
        let end = anchor.saturating_add(half);
        strings.push(format!("/line>={start}"));
        strings.push(format!("/line<{}", end.saturating_add(1)));
    }
    let parsed = parse_filters(strings)?;
    let typed = validate_filters(schema, &parsed)?;
    let hits = fetch(snapshot, None, &typed, max)?;
    let mut pairs: Vec<(Hit, Event)> = Vec::new();
    for hit in hits {
        let Some(record) = &hit.record else { continue };
        if let Ok(ev) = serde_json::from_slice::<Event>(record) {
            pairs.push((hit, ev));
        }
    }
    pairs.sort_by(|a, b| {
        a.1.path
            .cmp(&b.1.path)
            .then(a.1.line.cmp(&b.1.line))
            .then(a.1.event_id.cmp(&b.1.event_id))
    });
    Ok(pairs)
}

fn analyze_evidence(
    pairs: &[(Hit, Event)],
    matches: &[HitInfo],
    query: Option<&TextQuery>,
    window: &Window,
) -> Evidence {
    let _ = query;
    let Some(_) = matches.iter().map(|h| h.line).min() else {
        return Evidence {
            adjustment: 0.0,
            confirmed_line: None,
            kind: EvidenceKind::Unresolved,
            branch: None,
        };
    };
    // Distinct matching turns: deduplicate by visible text (falling back to the excerpt).
    let mut text_by_entry: BTreeMap<&str, String> = BTreeMap::new();
    for (_, ev) in pairs {
        if !ev.visible_text().is_empty() {
            text_by_entry.entry(ev.entry.as_str()).or_insert_with(|| {
                if ev.kind == "message" {
                    ev.visible_text().to_owned()
                } else {
                    format!(
                        "{} {}",
                        ev.tool.as_deref().unwrap_or(""),
                        ev.outcome.as_deref().unwrap_or("")
                    )
                }
            });
        }
    }
    let mut texts: BTreeMap<String, usize> = BTreeMap::new();
    let mut unique_entries: BTreeSet<&str> = BTreeSet::new();
    for h in matches {
        unique_entries.insert(h.entry.as_str());
        let text = text_by_entry
            .get(h.entry.as_str())
            .cloned()
            .unwrap_or_else(|| h.excerpt.clone());
        let norm = normalize_dedup(&text);
        *texts.entry(norm).or_default() += 1;
    }
    let distinct_texts = texts.len();
    let duplicates = unique_entries.len().saturating_sub(distinct_texts);

    // Group pairs by entry once so each branch chain can be evaluated in order.
    let mut by_entry: BTreeMap<&str, Vec<&Event>> = BTreeMap::new();
    for (_, ev) in pairs {
        by_entry.entry(ev.entry.as_str()).or_default().push(ev);
    }
    let chains = build_branch_chains(pairs);
    let mut best: Option<ChainBest> = None;
    for chain in &chains {
        let chain_set: BTreeSet<&str> = chain.iter().map(String::as_str).collect();
        let chain_matches: Vec<&HitInfo> = matches
            .iter()
            .filter(|h| chain_set.contains(h.entry.as_str()))
            .collect();
        if chain_matches.is_empty() {
            continue;
        }
        let Some(earliest_line) = chain_matches.iter().map(|h| h.line).min() else {
            continue;
        };
        let chain_match_entries: BTreeSet<&str> =
            chain_matches.iter().map(|h| h.entry.as_str()).collect();
        let mut events: Vec<&Event> = Vec::new();
        for entry in chain {
            if let Some(evs) = by_entry.get(entry.as_str()) {
                events.extend(evs.iter().copied());
            }
        }
        let outcome = analyze_chain(&events, earliest_line, &chain_match_entries, window);
        let rank = (outcome.adjustment, kind_priority(outcome.kind));
        let branch_entries: BTreeSet<String> = chain_set.iter().map(|s| (*s).to_owned()).collect();
        if best.as_ref().is_none_or(|best| {
            rank > best.rank
                || (rank == best.rank && outcome.error_results < best.outcome.error_results)
        }) {
            best = Some(ChainBest {
                rank,
                outcome,
                entries: branch_entries,
            });
        }
    }
    let (branch_adj, kind, confirmed_line, branch) = match best {
        Some(ChainBest {
            outcome, entries, ..
        }) => (
            outcome.adjustment,
            outcome.kind,
            outcome.confirmed_line,
            Some(entries),
        ),
        None => (0.0, EvidenceKind::Unresolved, None, None),
    };
    let distinct_boost = 0.15 * ((distinct_texts.saturating_sub(1)).min(3)) as f32;
    let duplicate_penalty = 0.25 * (duplicates.min(4)) as f32;
    Evidence {
        adjustment: branch_adj + distinct_boost - duplicate_penalty,
        confirmed_line,
        kind,
        branch,
    }
}

fn pick_best_hit(matches: &[HitInfo], evidence: &Evidence) -> HitInfo {
    let pool: Vec<&HitInfo> = match &evidence.branch {
        Some(branch) => matches
            .iter()
            .filter(|h| branch.contains(&h.entry))
            .collect(),
        None => matches.iter().collect(),
    };
    let pool: Vec<&HitInfo> = if pool.is_empty() {
        matches.iter().collect()
    } else {
        pool
    };
    if let Some(line) = evidence.confirmed_line {
        // Prefer the latest matching turn at or before the confirmation, so the default
        // context window opens on the outcome rather than the initial question.
        let strictly_before = pool
            .iter()
            .copied()
            .filter(|h| h.line < line)
            .max_by(|a, b| {
                a.line
                    .cmp(&b.line)
                    .then(ord_f32(a.score).cmp(&ord_f32(b.score)))
            });
        if let Some(best) = strictly_before {
            return best.clone();
        }
        if let Some(best) = pool
            .iter()
            .copied()
            .filter(|h| h.line <= line)
            .max_by(|a, b| {
                a.line
                    .cmp(&b.line)
                    .then(ord_f32(a.score).cmp(&ord_f32(b.score)))
            })
        {
            return best.clone();
        }
    }
    pool.iter()
        .copied()
        .max_by(|a, b| {
            ord_f32(a.score)
                .cmp(&ord_f32(b.score))
                .then(neg_time(a.time_ms).cmp(&neg_time(b.time_ms)))
                .then(b.id.cmp(&a.id))
        })
        .cloned()
        .expect("a session has at least one match")
}

#[allow(clippy::too_many_arguments)]
fn build_nearby(
    pairs: &[(Hit, Event)],
    centre: &HitInfo,
    match_entries: &BTreeSet<String>,
    branch: Option<&BTreeSet<String>>,
    project: &Project,
    collection: &jld_engine::Collection,
    snapshot: u64,
    zone: &str,
    query: Option<&TextQuery>,
) -> Vec<NearbyTurn> {
    struct Turn<'a> {
        entry: &'a str,
        events: Vec<(&'a Hit, &'a Event)>,
    }
    let mut turns: Vec<Turn<'_>> = Vec::new();
    let mut index: BTreeMap<&str, usize> = BTreeMap::new();
    for (hit, ev) in pairs {
        if let Some(entries) = branch
            && !entries.contains(&ev.entry)
        {
            continue;
        }
        match index.get(ev.entry.as_str()) {
            Some(&i) => turns[i].events.push((hit, ev)),
            None => {
                index.insert(ev.entry.as_str(), turns.len());
                turns.push(Turn {
                    entry: ev.entry.as_str(),
                    events: vec![(hit, ev)],
                });
            }
        }
    }
    let Some(centre_idx) = index.get(centre.entry.as_str()).copied() else {
        return Vec::new();
    };
    // Closest non-matching turns within two turns on each side, max NEARBY_LIMIT.
    let mut candidates: Vec<(usize, usize)> = Vec::new();
    for offset in 1..=2isize {
        for sign in [-1isize, 1] {
            let i = centre_idx as isize + sign * offset;
            if i < 0 || i as usize >= turns.len() {
                continue;
            }
            let i = i as usize;
            if match_entries.contains(turns[i].entry) {
                continue;
            }
            candidates.push((offset as usize, i));
        }
    }
    candidates.sort();
    candidates.dedup_by_key(|(_, i)| *i);
    let mut out = Vec::new();
    for (_, i) in candidates.into_iter().take(NEARBY_LIMIT) {
        let turn = &turns[i];
        let chosen = turn
            .events
            .iter()
            .find(|(_, e)| e.kind == "message" && !e.visible_text().trim().is_empty())
            .or_else(|| turn.events.iter().find(|(_, e)| e.kind == "tool_result"))
            .or_else(|| turn.events.first());
        let Some(&(hit, ev)) = chosen else { continue };
        let (excerpt, excerpt_truncated) = if ev.kind == "message" {
            excerpt(ev.visible_text(), query, NEARBY_CHARS)
        } else {
            let tool = ev.tool.as_deref().unwrap_or("?");
            let text = match (ev.kind.as_str(), ev.outcome.as_deref()) {
                ("tool_call", _) => format!("{tool} (call)"),
                (_, Some("ok")) => format!("{tool} → ok"),
                (_, Some("error")) => format!("{tool} → error"),
                _ => format!("{tool} → outcome unknown"),
            };
            (text, false)
        };
        out.push(NearbyTurn {
            reference: reference_for(project, collection, snapshot, hit, ev).encode(),
            line: ev.line,
            time_ms: ev.time_ms,
            time_local: ev.time_ms.map(|ms| {
                format!(
                    "{} {}",
                    timefmt::format_short(ms, timefmt::local_offset_ms(ms)),
                    zone
                )
            }),
            speaker: ev.speaker.clone(),
            role: ev.role.clone(),
            kind: ev.kind.clone(),
            tool: ev.tool.clone(),
            outcome: ev.outcome.clone(),
            excerpt,
            excerpt_truncated,
        });
    }
    out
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
        short_id: None,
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

/// POSIX shell quoting for a path or argument included in a copyable command.
pub fn shell_quote(text: &str) -> String {
    if !text.is_empty()
        && text.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '@' | ':' | '=' | '+')
        })
    {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// Whether a printed command needs `--project`: when the current directory is not the
/// approved project root. Returns the canonical root to pass.
pub fn project_arg_if_needed(cwd: &Path, project_root: &Path) -> Option<PathBuf> {
    match std::fs::canonicalize(cwd) {
        Ok(current) if current == project_root => None,
        _ => Some(project_root.to_path_buf()),
    }
}

/// Plain-text rendering of a report, for a terminal or a pipe (no colours, control
/// characters escaped).
pub fn render_text(report: &RecallReport) -> String {
    render_text_with_project(report, None)
}

/// Plain-text rendering with an optional `--project` argument for copyable commands when
/// the command will be run outside the project directory.
pub fn render_text_with_project(report: &RecallReport, project_arg: Option<&Path>) -> String {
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
            if let Some(evidence) = s.evidence {
                let _ = writeln!(out, "   {:<10} {}", "Evidence", evidence.as_str());
            }
            for n in &s.nearby {
                let text = if n.kind == "message" {
                    format!("{} {}", n.speaker, n.excerpt)
                } else {
                    format!("Tool {}", n.excerpt)
                };
                let _ = writeln!(out, "   {:<10} {}", "Nearby", text);
            }
            let _ = writeln!(
                out,
                "   {:<10} {}",
                "Open",
                context_command(s.best.short_id.as_deref(), &s.best.reference, project_arg)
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
            let _ = writeln!(
                out,
                "   {:<10} {}",
                "Open",
                context_command(h.short_id.as_deref(), &h.reference, project_arg)
            );
        }
    }
    if report.truncated {
        let _ = writeln!(
            out,
            "Truncated  more matches exist than the result limit shows; narrow with filters or --since"
        );
    }
    let has_results = if report.query.grouped {
        !report.sessions.is_empty()
    } else {
        !report.events.is_empty()
    };
    if !has_results && let Some(next) = &report.next {
        let _ = writeln!(out, "Next      {next}");
    }
    out
}

/// One copyable context command: short when a short ID was issued, otherwise the full
/// reference with explicit defaults.
fn context_command(short_id: Option<&str>, reference: &str, project_arg: Option<&Path>) -> String {
    let mut command = match short_id {
        Some(short) => format!("jld context {short}"),
        None => format!("jld context {reference} --before 2 --after 4"),
    };
    if let Some(root) = project_arg {
        command.push_str(" --project ");
        command.push_str(&shell_quote(&root.to_string_lossy()));
    }
    command
}

#[cfg(test)]
mod evidence_tests {
    use super::*;

    fn ev(
        id: &str,
        line: u64,
        role: &str,
        kind: &str,
        text: Option<&str>,
        outcome: Option<&str>,
    ) -> Event {
        Event {
            v: 1,
            format: "pi".to_owned(),
            source: "pi".to_owned(),
            path: "fixture.jsonl".to_owned(),
            line,
            session: "fixture".to_owned(),
            entry: id.to_owned(),
            event_id: id.to_owned(),
            parent_id: None,
            time_ms: Some(line as i64),
            role: role.to_owned(),
            kind: kind.to_owned(),
            speaker: role.to_owned(),
            text: text.map(str::to_owned),
            tool_text: None,
            tool: (kind != "message").then(|| "bash".to_owned()),
            outcome: outcome.map(str::to_owned),
            project: None,
            model: None,
        }
    }

    fn window() -> Window {
        Window {
            since_ms: None,
            until_ms: None,
            since_local: None,
            until_local: None,
            zone: "UTC".to_owned(),
        }
    }

    #[test]
    fn feedback_classification_is_conservative() {
        assert_eq!(
            classify_user_followup("Great, ship it."),
            UserFeedback::Positive
        );
        assert_eq!(
            classify_user_followup("Confirmed, that fixed the sync deadlock."),
            UserFeedback::Positive
        );
        assert_eq!(
            classify_user_followup("No, this still fails."),
            UserFeedback::Negative
        );
        assert_eq!(
            classify_user_followup("Thanks, but it still fails."),
            UserFeedback::Negative
        );
        assert_eq!(
            classify_user_followup("Does that work?"),
            UserFeedback::Question
        );
        assert_eq!(
            classify_user_followup("Now update the README."),
            UserFeedback::Neutral
        );
        assert!(!has_negative_feedback(
            "The sync completed with no deadlock."
        ));
    }

    #[test]
    fn chain_scoring_requires_positive_feedback_and_no_later_failure() {
        let positive = [
            ev(
                "u1",
                2,
                "user",
                "message",
                Some("The queue is stuck."),
                None,
            ),
            ev("a1", 3, "assistant", "message", Some("Checking."), None),
            ev("t1", 4, "tool", "tool_result", None, Some("ok")),
            ev(
                "a2",
                5,
                "assistant",
                "message",
                Some("The queue is fixed."),
                None,
            ),
            ev("u2", 6, "user", "message", Some("Great, ship it."), None),
        ];
        let refs: Vec<&Event> = positive.iter().collect();
        let outcome = analyze_chain(&refs, 2, &BTreeSet::new(), &window());
        assert_eq!(outcome.kind, EvidenceKind::Confirmed);
        assert_eq!(outcome.confirmed_line, Some(6));
        assert!(outcome.adjustment >= 2.5);

        for feedback in [
            "No, this still fails.",
            "Does that work?",
            "Now update the README.",
            "Thanks, but it still fails.",
        ] {
            let mut case = positive.to_vec();
            case[4] = ev("u2", 6, "user", "message", Some(feedback), None);
            let refs: Vec<&Event> = case.iter().collect();
            let outcome = analyze_chain(&refs, 2, &BTreeSet::new(), &window());
            assert_ne!(
                outcome.kind,
                EvidenceKind::Confirmed,
                "{feedback} must not confirm"
            );
            assert_eq!(outcome.confirmed_line, None, "{feedback}");
            assert!(
                outcome.adjustment < 1.0,
                "{feedback}: {}",
                outcome.adjustment
            );
        }

        let mut contradicted = positive.to_vec();
        contradicted.push(ev("t2", 7, "tool", "tool_result", None, Some("error")));
        let refs: Vec<&Event> = contradicted.iter().collect();
        let outcome = analyze_chain(&refs, 2, &BTreeSet::new(), &window());
        assert_eq!(outcome.kind, EvidenceKind::Rejected);
        assert_eq!(outcome.confirmed_line, None);
    }
}
