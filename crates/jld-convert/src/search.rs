//! Find one session inside any inferred source directory schema.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use jld_core::analyzer::analyze_terms;
use jld_core::query::{Clause, TextQuery, parse_query};

use crate::schema::{DirSchema, FormatKind};
use crate::{ConvertError, SessionInfo};

/// A resolved source session.
#[derive(Debug, Clone)]
pub struct Selection {
    pub info: SessionInfo,
    pub path: PathBuf,
}

struct Candidate {
    info: SessionInfo,
    score: i64,
}

fn normalize_tokens(text: &str) -> String {
    analyze_terms(text).unwrap_or_default().join(" ")
}

fn build_search_text(info: &SessionInfo, user_text: &str, assistant_text: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for part in [
        info.title.as_deref().unwrap_or(""),
        user_text,
        assistant_text,
        info.cwd.as_deref().unwrap_or(""),
        info.model.as_deref().unwrap_or(""),
        info.provider.as_deref().unwrap_or(""),
        &info.id,
        &info.format,
        &info.path.to_string_lossy(),
    ] {
        let norm = normalize_tokens(part);
        if !norm.is_empty() {
            parts.push(norm);
        }
    }
    parts.join(" | ")
}

fn tokens_of(s: &str) -> Vec<String> {
    analyze_terms(s).unwrap_or_default()
}

fn occurrences(clause: &Clause, tokens: &[String]) -> usize {
    match clause {
        Clause::Term(t) => tokens.iter().filter(|x| *x == t).count(),
        Clause::Phrase(p) => {
            if p.is_empty() || p.len() > tokens.len() {
                0
            } else {
                tokens
                    .windows(p.len())
                    .filter(|w| w.iter().eq(p.iter()))
                    .count()
            }
        }
        Clause::Exclude(inner) => occurrences(inner, tokens),
    }
}

fn score_query(
    query: &TextQuery,
    info: &SessionInfo,
    user_text: &str,
    assistant_text: &str,
) -> Option<i64> {
    let title_tokens = tokens_of(info.title.as_deref().unwrap_or(""));
    let user_tokens = tokens_of(user_text);
    let assistant_tokens = tokens_of(assistant_text);
    let meta = format!(
        "{} {} {} {} {}",
        info.id,
        info.cwd.as_deref().unwrap_or(""),
        info.model.as_deref().unwrap_or(""),
        info.provider.as_deref().unwrap_or(""),
        info.path.display()
    );
    let meta_tokens = tokens_of(&meta);
    let mut score = 0i64;
    for clause in &query.clauses {
        if clause.is_excluded() {
            let inner = clause.positive();
            if [&title_tokens, &user_tokens, &assistant_tokens, &meta_tokens]
                .iter()
                .any(|t| occurrences(inner, t) > 0)
            {
                return None;
            }
            continue;
        }
        let t = occurrences(clause, &title_tokens).min(5) as i64;
        let u = occurrences(clause, &user_tokens).min(5) as i64;
        let a = occurrences(clause, &assistant_tokens).min(5) as i64;
        let m = occurrences(clause, &meta_tokens).min(5) as i64;
        if t + u + a + m == 0 {
            return None;
        }
        score += t * 20 + u * 3 + a + m;
    }
    Some(score)
}

fn looks_like_id(s: &str) -> bool {
    let s = s.trim();
    s.len() >= 8
        && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && s.chars().any(|c| c.is_ascii_hexdigit())
}

fn normalize_id(s: &str) -> String {
    s.chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn project_ok(info: &SessionInfo, project: Option<&str>) -> bool {
    let Some(project) = project else {
        return true;
    };
    info.cwd
        .as_deref()
        .is_some_and(|cwd| jld_sessions::is_within(project, cwd))
}

fn codex_index_for(path: &Path, source: &DirSchema) -> HashMap<String, crate::codex::IndexEntry> {
    // Find `<home>/session_index.jsonl` in the session directory's parent.
    let mut cur = path.parent();
    for _ in 0..5 {
        if let Some(dir) = cur {
            if dir.join("session_index.jsonl").is_file() {
                return crate::codex::load_index(dir);
            }
            if dir.join("sessions").join("session_index.jsonl").is_file() {
                return crate::codex::load_index(&dir.join("sessions"));
            }
            cur = dir.parent();
        }
    }
    if let Some(parent) = source.layout.root.parent()
        && parent.join("session_index.jsonl").is_file()
    {
        return crate::codex::load_index(parent);
    }
    HashMap::new()
}

fn scan_file(
    source: &DirSchema,
    path: &Path,
    codex_index: &HashMap<String, crate::codex::IndexEntry>,
) -> Result<(SessionInfo, String, String), ConvertError> {
    match &source.format {
        FormatKind::ClaudeCode => crate::claude::scan_session(path),
        FormatKind::Pi => crate::pi::scan_session(path),
        FormatKind::Codex => {
            let scanned = crate::codex::scan_session(path, codex_index)?;
            Ok((scanned.info, scanned.user_text, scanned.assistant_text))
        }
        FormatKind::Generic(schema) => crate::generic::scan_session(schema, path),
    }
}

fn scan_all(
    source: &DirSchema,
    project: Option<&str>,
    query: Option<&TextQuery>,
    with_text: bool,
) -> Result<Vec<Candidate>, ConvertError> {
    if source.files.is_empty() {
        return Err(ConvertError::NotFound(format!(
            "no session files found in {}",
            source.root.display()
        )));
    }
    let codex_index = if matches!(source.format, FormatKind::Codex) {
        source
            .files
            .first()
            .map(|p| codex_index_for(p, source))
            .unwrap_or_default()
    } else {
        HashMap::new()
    };
    let mut out = Vec::new();
    for path in &source.files {
        let (info, user_text, assistant_text) = match scan_file(source, path, &codex_index) {
            Ok(x) => x,
            Err(ConvertError::Io(e)) => return Err(ConvertError::Io(e)),
            Err(_) => continue,
        };
        if !project_ok(&info, project) {
            continue;
        }
        let score = match query {
            Some(q) => match score_query(q, &info, &user_text, &assistant_text) {
                Some(s) => s,
                None => continue,
            },
            None => 0,
        };
        let mut info = info;
        if with_text {
            info.search_text = Some(build_search_text(&info, &user_text, &assistant_text));
        }
        out.push(Candidate { info, score });
    }
    Ok(out)
}

fn sort_candidates(out: &mut [Candidate]) {
    out.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.info.updated_ms.cmp(&a.info.updated_ms))
            .then_with(|| a.info.id.cmp(&b.info.id))
    });
}

fn id_prefix_matches(
    source: &DirSchema,
    project: Option<&str>,
    needle: &str,
) -> Result<Vec<SessionInfo>, ConvertError> {
    if source.files.is_empty() {
        return Ok(Vec::new());
    }
    let codex_index = if matches!(source.format, FormatKind::Codex) {
        source
            .files
            .first()
            .map(|p| codex_index_for(p, source))
            .unwrap_or_default()
    } else {
        HashMap::new()
    };
    let mut out = Vec::new();
    for path in &source.files {
        let (info, _, _) = match scan_file(source, path, &codex_index) {
            Ok(x) => x,
            Err(ConvertError::Io(e)) => return Err(ConvertError::Io(e)),
            Err(_) => continue,
        };
        if project_ok(&info, project) && normalize_id(&info.id).starts_with(needle) {
            out.push(info);
        }
    }
    out.sort_by(|a, b| {
        b.updated_ms
            .cmp(&a.updated_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

/// List sessions matching `query` (or all sessions, newest/relevance first).
pub fn list_source(
    source: &DirSchema,
    project: Option<&str>,
    query: Option<&str>,
    latest: bool,
    with_text: bool,
) -> Result<Vec<SessionInfo>, ConvertError> {
    let parsed = match query {
        Some(q) => Some(parse_query(q).map_err(|e| ConvertError::Usage(e.to_string()))?),
        None => None,
    };
    let mut combined: Vec<Candidate> = Vec::new();
    if let Some(q) = query
        && looks_like_id(q)
    {
        let needle = normalize_id(q);
        for info in id_prefix_matches(source, project, &needle)? {
            combined.push(Candidate { info, score: 1000 });
        }
    }
    if combined.is_empty() {
        let mut rest = scan_all(source, project, parsed.as_ref(), with_text)?;
        sort_candidates(&mut rest);
        combined = rest;
    } else {
        sort_candidates(&mut combined);
    }
    if latest && combined.len() > 1 {
        combined.sort_by(|a, b| {
            b.info
                .updated_ms
                .cmp(&a.info.updated_ms)
                .then_with(|| a.info.id.cmp(&b.info.id))
        });
        combined.truncate(1);
    }
    Ok(combined.into_iter().map(|c| c.info).collect())
}

/// Resolve exactly one source session by path, id prefix, text query or `--latest`.
pub fn resolve_source(
    source: &DirSchema,
    project: Option<&str>,
    query: Option<&str>,
    latest: bool,
) -> Result<Selection, ConvertError> {
    if let Some(q) = query {
        let candidate_path = Path::new(q);
        if candidate_path.is_file() {
            let codex_index = codex_index_for(candidate_path, source);
            let (info, _, _) = scan_file(source, candidate_path, &codex_index)?;
            return Ok(Selection {
                path: candidate_path.to_path_buf(),
                info,
            });
        }
    }
    if query.is_none() && !latest {
        return Err(ConvertError::Usage(
            "give a session to find (a path, session id/prefix or text query) or pass --latest"
                .into(),
        ));
    }
    if let Some(q) = query
        && looks_like_id(q)
    {
        let needle = normalize_id(q);
        let matches = id_prefix_matches(source, project, &needle)?;
        if matches.len() == 1 {
            let info = matches.into_iter().next().expect("checked length");
            return Ok(Selection {
                path: info.path.clone(),
                info,
            });
        }
        if matches.len() > 1 {
            return Err(ConvertError::Ambiguous {
                query: q.to_owned(),
                candidates: matches.into_iter().take(5).collect(),
            });
        }
    }
    let parsed = match query {
        Some(q) => Some(parse_query(q).map_err(|e| ConvertError::Usage(e.to_string()))?),
        None => None,
    };
    let mut candidates = scan_all(source, project, parsed.as_ref(), false)?;
    if candidates.is_empty() {
        return Err(ConvertError::NotFound(match query {
            Some(q) => format!("no session in {} matches {q:?}", source.root.display()),
            None => format!("no sessions found in {}", source.root.display()),
        }));
    }
    if latest {
        candidates.sort_by(|a, b| {
            b.info
                .updated_ms
                .cmp(&a.info.updated_ms)
                .then_with(|| a.info.id.cmp(&b.info.id))
        });
        let info = candidates
            .into_iter()
            .next()
            .expect("checked non-empty")
            .info;
        return Ok(Selection {
            path: info.path.clone(),
            info,
        });
    }
    sort_candidates(&mut candidates);
    if candidates.len() == 1 || candidates[0].score > candidates[1].score {
        let info = candidates
            .into_iter()
            .next()
            .expect("checked non-empty")
            .info;
        Ok(Selection {
            path: info.path.clone(),
            info,
        })
    } else {
        Err(ConvertError::Ambiguous {
            query: query.unwrap_or("").to_owned(),
            candidates: candidates.into_iter().take(5).map(|c| c.info).collect(),
        })
    }
}
