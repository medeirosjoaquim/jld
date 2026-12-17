//! Context: the turns around a hit, so a match can be verified in the conversation.
//!
//! A reference is resolved strictly. The record ID is looked up in the collection the
//! reference names; the record found must still be the same event (same source, path,
//! physical line and event id) — otherwise the reference has *expired*, because the source
//! file was replaced, and the report says so. When an event with the same id exists at a
//! new location it is offered as a **candidate**, never substituted silently.
//!
//! The window is computed over the session's visible events in file order (one source file
//! is one session). Where the format records parent links, the turns *before* the hit are
//! its ancestors and the turns *after* follow the branch that leads to the session's last
//! event; when a link is missing or a branch is ambiguous the window falls back to file
//! order and the report says which. Unrelated branches never enter the window.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use jld_core::filter::{TypedFilter, parse_filters, validate_filters};
use jld_engine::{Cursor, Hit, PayloadMode, SearchRequest, Snapshot};
use jld_sessions::Event;

use crate::recall::{
    Freshness, HitInfo, ProjectInfo, excerpt, freshness, hit_info, project_info, reference_for,
};
use crate::reference::Reference;
use crate::refresh::{self, RefreshOptions};
use crate::store::Project;
use crate::timefmt;
use crate::{OUTPUT_VERSION, Progress, RecallError, Result, canonical_root};

/// Largest number of session events loaded to compute a window.
pub const MAX_EVENTS_LOAD: usize = 5_000;
/// Largest `--before`/`--after`.
pub const MAX_TURNS: usize = 50;
/// Characters of each turn's text in the output.
pub const TURN_CHARS: usize = 400;
/// Default turns on each side.
pub const DEFAULT_TURNS: usize = 2;

/// A context request: a reference, or a record ID plus a project.
#[derive(Debug, Clone)]
pub struct ContextRequest<'a> {
    pub reference: Option<&'a str>,
    pub id: Option<&'a str>,
    pub project: Option<&'a Path>,
    pub cwd: &'a Path,
    pub before: usize,
    pub after: usize,
    /// Check sources first (off by default: a reference names its snapshot).
    pub refresh: bool,
    pub now_ms: i64,
}

impl Default for ContextRequest<'_> {
    fn default() -> ContextRequest<'static> {
        ContextRequest {
            reference: None,
            id: None,
            project: None,
            cwd: Path::new("."),
            before: DEFAULT_TURNS,
            after: DEFAULT_TURNS,
            refresh: false,
            now_ms: 0,
        }
    }
}

/// How the reference fared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// Same snapshot as issued.
    Current,
    /// The snapshot moved (appends, compaction) but the record is the same event.
    SameEvent,
    /// The record no longer exists: the source file was replaced or removed.
    Expired,
    /// The record no longer exists, but an event with the same id exists elsewhere.
    ExpiredCandidate,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ResolutionInfo {
    pub status: Resolution,
    pub message: String,
    /// Reference of the event with the same id, when one exists. Never substituted.
    pub candidate: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolInfo {
    pub kind: String,
    pub tool: Option<String>,
    pub outcome: Option<String>,
    pub reference: String,
    pub line: u64,
}

/// One visible turn (one source entry) in the window.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Turn {
    pub entry: String,
    pub line: u64,
    pub time_ms: Option<i64>,
    pub time_local: Option<String>,
    pub speaker: String,
    pub role: String,
    pub text: String,
    pub text_truncated: bool,
    pub tools: Vec<ToolInfo>,
    pub references: Vec<String>,
    pub is_centre: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub source: String,
    pub path: String,
    pub events_total: u64,
    pub events_loaded: usize,
    pub truncated: bool,
    /// Whether every loaded event carries a parent identifier.
    pub parent_links: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Mode {
    pub before: String,
    pub after: String,
    pub branch_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ContextReport {
    pub version: u32,
    pub project: ProjectInfo,
    pub reference: Reference,
    pub freshness: Freshness,
    pub resolution: ResolutionInfo,
    pub session: Option<SessionInfo>,
    pub centre: Option<HitInfo>,
    /// Short `@…` ID of the centre turn at the current snapshot, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_id: Option<String>,
    pub turns: Vec<Turn>,
    pub mode: Option<Mode>,
    pub notices: Vec<String>,
    pub next: Option<String>,
}

/// Open a context.
pub fn context(
    locs: &crate::Locations,
    req: &ContextRequest<'_>,
    progress: &dyn Progress,
) -> Result<ContextReport> {
    let now = if req.now_ms > 0 {
        req.now_ms
    } else {
        timefmt::now_ms()
    };
    let before = req.before.min(MAX_TURNS);
    let after = req.after.min(MAX_TURNS);
    let mut notices = Vec::new();

    // ---- locate the project and the reference --------------------------------------
    let (project, mut state, reference) = match (req.reference, req.id) {
        (Some(text), _) => {
            let reference = Reference::decode(text).ok_or_else(|| {
                RecallError::usage(format!(
                    "{} is not a JLD reference (expected jldref1.…); pass the value printed by `jld recall`",
                    abbreviate(text)
                ))
            })?;
            let project = Project::open(locs, &reference.p).map_err(|_| {
                RecallError::unavailable(format!(
                    "project {} is not approved (was it forgotten?)",
                    reference.p
                ))
            })?;
            let state = project.load_state()?;
            (project, state, reference)
        }
        (None, Some(id)) => {
            if jld_core::id::decode(id).is_err() {
                return Err(RecallError::usage(format!(
                    "{} is neither a JLD reference (jldref1.…) nor a record ID",
                    abbreviate(id)
                )));
            }
            let root = canonical_root(req.project.unwrap_or(req.cwd))?;
            let project = Project::open_root(locs, &root)?.ok_or_else(|| {
                RecallError::unavailable(format!("project {} is not approved", root.display()))
            })?;
            let state = project.load_state()?;
            let coll = project
                .open_collection(&state)?
                .ok_or_else(|| RecallError::unavailable("no snapshot yet; run jld recall first"))?;
            let snapshot = coll.snapshot().map_err(RecallError::from)?;
            let hit = Hit {
                id: id.to_owned(),
                path: String::new(),
                line: 0,
                offset: 0,
                score: 0.0,
                record: None,
            };
            let ev = snapshot
                .get(id)?
                .map(|b| serde_json::from_slice::<Event>(&b))
                .transpose()?
                .ok_or_else(|| RecallError::io(format!("id not found: {id}")))?;
            let reference =
                reference_for(&project, &coll, snapshot.manifest().update_id, &hit, &ev);
            (project, state, reference)
        }
        (None, None) => {
            return Err(RecallError::usage(
                "context needs a REFERENCE (jldref1.…) or a record ID with --project",
            ));
        }
    };
    if req.refresh {
        progress.phase("checking sources");
        refresh::refresh(&project, &mut state, &RefreshOptions::default(), progress)?;
    }
    let collection = project
        .open_collection(&state)?
        .ok_or_else(|| RecallError::unavailable("no snapshot yet; run jld recall first"))?;
    let snapshot = collection.snapshot().map_err(RecallError::from)?;
    let current = snapshot.manifest().update_id;
    let zone = timefmt::zone_label(timefmt::local_offset_ms(now));
    let mut resolution = ResolutionInfo {
        status: Resolution::Expired,
        message: String::new(),
        candidate: None,
    };

    // ---- resolve the reference strictly ------------------------------------------------
    let mut centre: Option<(Hit, Event)> = None;
    if let Some(bytes) = snapshot.get(&reference.i)?
        && let Ok(ev) = serde_json::from_slice::<Event>(&bytes)
        && ev.source == reference.src
        && ev.line == reference.line
        && ev.event_id == reference.e
        && ev.session == reference.sess
    {
        resolution.status = if current == reference.s {
            Resolution::Current
        } else {
            Resolution::SameEvent
        };
        centre = Some((
            Hit {
                id: reference.i.clone(),
                path: ev.path.clone(),
                line: ev.line,
                offset: 0,
                score: 0.0,
                record: Some(bytes),
            },
            ev,
        ));
    }
    let Some((centre_hit, centre_ev)) = centre else {
        // The record is gone or no longer that event. Offer a same-id event, if any.
        let parsed = parse_filters([
            format!("/source={}", serde_json::to_string(&reference.src).unwrap()),
            format!(
                "/session={}",
                serde_json::to_string(&reference.sess).unwrap()
            ),
            format!("/event_id={}", serde_json::to_string(&reference.e).unwrap()),
        ])?;
        let typed = validate_filters(collection.schema(), &parsed)?;
        let hits = snapshot.search(
            &SearchRequest {
                query: None,
                filters: &typed,
                k: 1,
                payload: PayloadMode::Record,
                after: None,
            },
            None,
        )?;
        if let Some(hit) = hits.into_iter().next()
            && let Some(bytes) = &hit.record
            && let Ok(ev) = serde_json::from_slice::<Event>(bytes)
        {
            resolution.status = Resolution::ExpiredCandidate;
            resolution.message = format!(
                "the source file was replaced after snapshot {}; an event with the same id now lives at {}:{} (snapshot {current}) and was NOT substituted",
                reference.s, ev.path, ev.line
            );
            resolution.candidate =
                Some(reference_for(&project, &collection, current, &hit, &ev).encode());
        } else {
            resolution.status = Resolution::Expired;
            resolution.message = format!(
                "the record no longer exists: its source file was replaced or removed after snapshot {}",
                reference.s
            );
        }
        let next = resolution
            .candidate
            .as_ref()
            .map(|c| format!("jld context {c}"));
        return Ok(ContextReport {
            version: OUTPUT_VERSION,
            project: project_info(&project),
            reference,
            freshness: freshness(&state, current, !req.refresh, now),
            resolution,
            session: None,
            centre: None,
            short_id: None,
            turns: Vec::new(),
            mode: None,
            notices,
            next: Some(next.unwrap_or_else(|| {
                "search again to find the current location: jld recall \"<your terms>\"".to_owned()
            })),
        });
    };

    // ---- load the session -------------------------------------------------------------
    let parsed = parse_filters([
        format!(
            "/source={}",
            serde_json::to_string(&centre_ev.source).unwrap()
        ),
        format!(
            "/session={}",
            serde_json::to_string(&centre_ev.session).unwrap()
        ),
    ])?;
    let typed = validate_filters(collection.schema(), &parsed)?;
    let (pairs, total) = load_session(&snapshot, &typed)?;
    let truncated = (pairs.len() as u64) < total;
    if truncated {
        notices.push(format!(
            "the session has {} events; the window was computed over the first {}",
            total,
            pairs.len()
        ));
    }

    // ---- turns in file order, grouped by source entry ------------------------------------
    let mut turns: Vec<Turn> = Vec::new();
    let mut index_of_entry: HashMap<&str, usize> = HashMap::new();
    let mut parent_of: HashMap<&str, Option<&str>> = HashMap::new();
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut parent_links = true;
    for (hit, ev) in &pairs {
        if !ev.parent_id.as_ref().is_some_and(|p| !p.is_empty()) && ev.entry != pairs[0].1.entry {
            parent_links = false;
        }
        let reference = reference_for(&project, &collection, current, hit, ev).encode();
        let text = ev.text.as_deref().map(|t| excerpt(t, None, TURN_CHARS));
        let (text, text_truncated) = match &text {
            Some((t, tr)) => (t.clone(), *tr),
            None => (String::new(), false),
        };
        let tool = (ev.kind != "message").then(|| ToolInfo {
            kind: ev.kind.clone(),
            tool: ev.tool.clone(),
            outcome: ev.outcome.clone(),
            reference: reference.clone(),
            line: ev.line,
        });
        match index_of_entry.get(ev.entry.as_str()) {
            Some(&i) => {
                let turn = &mut turns[i];
                turn.references.push(reference);
                if !text.is_empty() {
                    if turn.text.is_empty() {
                        turn.text = text;
                        turn.text_truncated = text_truncated;
                    } else {
                        turn.text.push('\n');
                        turn.text.push_str(&text);
                    }
                }
                if let Some(tool) = tool {
                    turn.tools.push(tool);
                }
            }
            None => {
                // One node per source entry: its parent link is recorded once.
                parent_of.insert(ev.entry.as_str(), ev.parent_id.as_deref());
                if let Some(p) = ev.parent_id.as_deref() {
                    children.entry(p).or_default().push(ev.entry.as_str());
                }
                index_of_entry.insert(ev.entry.as_str(), turns.len());
                turns.push(Turn {
                    entry: ev.entry.clone(),
                    line: ev.line,
                    time_ms: ev.time_ms,
                    time_local: ev.time_ms.map(|ms| {
                        format!(
                            "{} {}",
                            timefmt::format_short(ms, timefmt::local_offset_ms(ms)),
                            zone
                        )
                    }),
                    speaker: display_speaker(ev),
                    role: ev.role.clone(),
                    text,
                    text_truncated,
                    tools: tool.into_iter().collect(),
                    references: vec![reference],
                    is_centre: ev.entry == centre_ev.entry,
                });
            }
        }
    }
    let Some(centre_idx) = index_of_entry.get(centre_ev.entry.as_str()).copied() else {
        notices.push("the centre event is outside the loaded part of the session".to_owned());
        return Ok(ContextReport {
            version: OUTPUT_VERSION,
            project: project_info(&project),
            reference,
            freshness: freshness(&state, current, !req.refresh, now),
            resolution,
            session: None,
            centre: Some(hit_info(
                &project,
                &collection,
                current,
                &centre_hit,
                &centre_ev,
                None,
                &zone,
            )),
            short_id: None,
            turns: Vec::new(),
            mode: None,
            notices,
            next: None,
        });
    };

    // ---- the window: ancestors before, the active branch after ----------------------------
    let mut before_idx: Vec<usize> = Vec::new();
    let mut by_links = 0;
    let mut cur = centre_ev.entry.as_str();
    for _ in 0..before {
        let Some(Some(p)) = parent_of.get(cur).copied() else {
            break;
        };
        let Some(&idx) = index_of_entry.get(p) else {
            break;
        };
        before_idx.push(idx);
        by_links += 1;
        cur = p;
    }
    let mut i = centre_idx;
    let filled_before = before_idx.len();
    while before_idx.len() < before && i > 0 {
        i -= 1;
        if !before_idx.contains(&i) {
            before_idx.push(i);
        }
    }
    let before_mode =
        if before_idx.len() < filled_before + 1 && by_links < before && before_idx.len() > by_links
        {
            "parent links, then file order"
        } else if by_links == 0 {
            "file order"
        } else if before_idx.len() > by_links {
            "parent links, then file order"
        } else {
            "parent links"
        };
    before_idx.reverse();
    before_idx.retain(|i| *i != centre_idx);

    let active = active_path(&pairs, &parent_of);
    let mut after_idx: Vec<usize> = Vec::new();
    let mut branch_note = None;
    let mut linked = 0;
    let mut visited: HashSet<&str> = HashSet::new();
    cur = centre_ev.entry.as_str();
    for _ in 0..after {
        visited.insert(cur);
        let kids: Vec<&str> = children
            .get(cur)
            .map(|c| {
                c.iter()
                    .copied()
                    .filter(|k| !visited.contains(*k))
                    .collect()
            })
            .unwrap_or_default();
        if kids.is_empty() {
            break;
        }
        let on_path: Vec<&str> = kids
            .iter()
            .copied()
            .filter(|k| active.contains(*k))
            .collect();
        if on_path.is_empty() {
            branch_note = Some(format!(
                "this turn has {} continuation(s) and none leads to the session's last event; file order follows",
                kids.len()
            ));
            break;
        }
        if on_path.len() > 1 {
            branch_note = Some(format!(
                "this turn has {} continuations on the current branch; the first in file order follows",
                on_path.len()
            ));
        }
        let Some(&idx) = index_of_entry.get(on_path[0]) else {
            break;
        };
        after_idx.push(idx);
        linked += 1;
        cur = on_path[0];
    }
    let linked_after = after_idx.len();
    i = centre_idx;
    while after_idx.len() < after && i + 1 < turns.len() {
        i += 1;
        if !after_idx.contains(&i) {
            after_idx.push(i);
        }
    }
    let after_mode = if linked == 0 {
        "file order"
    } else if after_idx.len() > linked_after {
        "parent links, then file order"
    } else {
        "parent links"
    };

    let mut window: Vec<usize> = before_idx;
    window.push(centre_idx);
    window.extend(after_idx.iter().copied());
    window.sort_unstable();
    window.dedup();

    let session = SessionInfo {
        id: centre_ev.session.clone(),
        source: centre_ev.source.clone(),
        path: centre_ev.path.clone(),
        events_total: total,
        events_loaded: pairs.len(),
        truncated,
        parent_links,
    };
    let mut centre_info = hit_info(
        &project,
        &collection,
        current,
        &centre_hit,
        &centre_ev,
        None,
        &zone,
    );
    let short_id = crate::short::register_one(&project, current, &centre_info.reference)?;
    centre_info.short_id = Some(short_id.clone());
    let project_arg = crate::recall::project_arg_if_needed(req.cwd, &project.config.root);
    let project_flag = project_arg
        .as_deref()
        .map(|p| {
            format!(
                " --project {}",
                crate::recall::shell_quote(&p.to_string_lossy())
            )
        })
        .unwrap_or_default();
    let next = (before < MAX_TURNS || after < MAX_TURNS).then(|| {
        format!(
            "jld context {} --before {} --after {}{}",
            short_id,
            (before * 2).clamp(DEFAULT_TURNS, MAX_TURNS),
            (after * 2).clamp(DEFAULT_TURNS, MAX_TURNS),
            project_flag
        )
    });
    Ok(ContextReport {
        version: OUTPUT_VERSION,
        project: project_info(&project),
        reference,
        freshness: freshness(&state, current, !req.refresh, now),
        resolution,
        session: Some(session),
        centre: Some(centre_info),
        short_id: Some(short_id),
        turns: window.into_iter().map(|i| turns[i].clone()).collect(),
        mode: Some(Mode {
            before: before_mode.to_owned(),
            after: after_mode.to_owned(),
            branch_note,
        }),
        notices,
        next,
    })
}

/// Every event of the session with its engine hit, in file order, bounded by
/// [`MAX_EVENTS_LOAD`]; and the session's exact event count.
fn load_session(
    snapshot: &Snapshot,
    typed: &[TypedFilter<'_>],
) -> Result<(Vec<(Hit, Event)>, u64)> {
    let total = snapshot.count_matching(None, typed)?;
    let mut pairs: Vec<(Hit, Event)> = Vec::new();
    let mut cursor: Option<Cursor> = None;
    loop {
        let k = 1_000.min(MAX_EVENTS_LOAD - pairs.len()).max(1);
        let hits = snapshot.search(
            &SearchRequest {
                query: None,
                filters: typed,
                k,
                payload: PayloadMode::Record,
                after: cursor,
            },
            None,
        )?;
        let n = hits.len();
        let mut last: Option<Cursor> = None;
        for hit in hits {
            last = snapshot.cursor_at(&hit.path, hit.line)?;
            if let Some(bytes) = &hit.record
                && let Ok(ev) = serde_json::from_slice::<Event>(bytes)
            {
                pairs.push((hit, ev));
            }
        }
        if n < k || pairs.len() >= MAX_EVENTS_LOAD || last.is_none() {
            break;
        }
        cursor = last;
    }
    pairs.sort_by(|a, b| a.1.path.cmp(&b.1.path).then(a.1.line.cmp(&b.1.line)));
    Ok((pairs, total))
}

fn display_speaker(ev: &Event) -> String {
    let tool = ev.tool.as_deref().unwrap_or("?");
    match ev.kind.as_str() {
        "tool_call" => format!("Tool {tool}"),
        "tool_result" => format!("Tool {tool} →"),
        _ => ev.speaker.clone(),
    }
}

/// The entries on the path from the session's last event to its root.
fn active_path<'a>(
    pairs: &'a [(Hit, Event)],
    parent_of: &HashMap<&'a str, Option<&'a str>>,
) -> HashSet<&'a str> {
    let mut path = HashSet::new();
    let Some((_, last)) = pairs.last() else {
        return path;
    };
    let mut cur: &str = last.entry.as_str();
    path.insert(cur);
    while let Some(Some(p)) = parent_of.get(cur).copied() {
        if !path.insert(p) {
            break;
        }
        cur = p;
    }
    path
}

fn abbreviate(text: &str) -> String {
    if text.len() > 40 {
        format!("{}…", &text[..40])
    } else {
        text.to_owned()
    }
}

/// Plain-text rendering.
pub fn render_text(report: &ContextReport) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Project   {} ({})",
        report.project.name,
        crate::tilde(&report.project.root.display().to_string())
    );
    let r = &report.reference;
    let _ = writeln!(
        out,
        "Record    {} · line {} · session {}",
        r.src, r.line, r.sess
    );
    if let Some(path) = report.centre.as_ref().map(|c| &c.path)
        && !path.is_empty()
    {
        let _ = writeln!(out, "File      {path}");
    }
    let fresh = match report.freshness.status.as_str() {
        "stale" => "sources not checked (last snapshot)".to_owned(),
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
    let _ = writeln!(
        out,
        "Snapshot  {} · {} · {}",
        report.freshness.snapshot,
        match report.resolution.status {
            Resolution::Current => "reference is current",
            Resolution::SameEvent =>
                "same event; the snapshot has moved on since the reference was issued",
            Resolution::Expired | Resolution::ExpiredCandidate => "REFERENCE EXPIRED",
        },
        fresh
    );
    if !report.resolution.message.is_empty() {
        let _ = writeln!(out, "Note      {}", report.resolution.message);
    }
    if let Some(c) = &report.resolution.candidate {
        let _ = writeln!(out, "Candidate {c}  (not substituted; open it explicitly)");
    }
    for n in &report.notices {
        let _ = writeln!(out, "Note      {n}");
    }
    if let Some(s) = &report.session {
        let _ = writeln!(
            out,
            "Session   {} · {} of {} events{} · {}",
            s.id,
            s.events_loaded,
            s.events_total,
            if s.truncated { " (truncated)" } else { "" },
            if s.parent_links {
                "parent links recorded"
            } else {
                "no parent links recorded"
            }
        );
    }
    if let Some(m) = &report.mode {
        let _ = writeln!(out, "Window    before: {} · after: {}", m.before, m.after);
        if let Some(b) = &m.branch_note {
            let _ = writeln!(out, "Branch    {b}");
        }
    }
    for t in &report.turns {
        let when = t.time_local.clone().unwrap_or_else(|| "no date".to_owned());
        let mark = if t.is_centre { ">" } else { " " };
        let outcome = |tool: &ToolInfo| match (tool.kind.as_str(), tool.outcome.as_deref()) {
            ("tool_call", _) => "→ call".to_owned(),
            (_, Some("ok")) => "✓ ok".to_owned(),
            (_, Some("error")) => "✗ error".to_owned(),
            _ => "outcome unknown".to_owned(),
        };
        if t.text.is_empty()
            && let Some(tool) = t.tools.first()
        {
            // A turn that is only a tool call or result: one line says what happened.
            let _ = writeln!(
                out,
                "{mark} {:>5}  {when:<12} {:<14} {}",
                t.line,
                t.speaker,
                outcome(tool)
            );
        } else {
            let _ = writeln!(
                out,
                "{mark} {:>5}  {when:<12} {:<14} {}",
                t.line,
                t.speaker,
                t.text.replace('\n', " ⏎ ")
            );
            for tool in &t.tools {
                let _ = writeln!(
                    out,
                    "          {:>5}  {:<14}{} {}",
                    tool.line,
                    "",
                    tool.kind.replace('_', " "),
                    outcome(tool)
                );
            }
        }
    }
    if let Some(c) = &report.centre {
        let shown = c
            .short_id
            .as_deref()
            .or(report.short_id.as_deref())
            .unwrap_or(&c.reference);
        let _ = writeln!(out, "Reference {shown}");
    }
    if let Some(next) = &report.next {
        let _ = writeln!(out, "Expand    {next}");
    }
    out
}
