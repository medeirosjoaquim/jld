//! Directory schema inference: detect the session format and layout from existing files.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::ConvertError;
use crate::generic::{self, GenericSchema};
use crate::util;

/// Known session formats plus a schema inferred from arbitrary JSONL.
#[derive(Debug)]
pub enum FormatKind {
    ClaudeCode,
    Pi,
    Codex,
    Generic(Box<GenericSchema>),
}

/// Public description of the schema found in a directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SchemaInfo {
    pub format: String,
    /// `inferred`, `explicit` or `builtin`.
    pub source: String,
    pub files_sampled: usize,
    pub records_sampled: usize,
    pub layout: String,
    pub timestamp: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub markers: Vec<String>,
}

/// How a target writer should place a new session file relative to `root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Nesting {
    /// Write `<root>/<filename>`.
    Direct,
    /// Write `<root>/<project-slug-for-cwd>/<filename>`.
    Project,
    /// Write `<root>/<YYYY>/<MM>/<DD>/<filename>`.
    Dated,
    /// Layout learned from a generic target directory.
    Generic,
}

/// Generic filename/layout conventions observed in a target directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlugTransform {
    Claude,
    Pi,
    SlashToDash,
    SlashToUnderscore,
    RawCwd,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutInfo {
    /// Effective sessions root (may be `dir/projects` or `dir/sessions`).
    pub root: PathBuf,
    pub nesting: Nesting,
    pub extension: String,
    /// Observed cwd -> relative directory mappings (generic layout).
    pub project_dirs: Vec<(String, String)>,
    pub slug_transform: Option<SlugTransform>,
    /// Filename pattern with `{id}` placeholder.
    pub filename_pattern: String,
    pub description: String,
}

/// Inferred schema of a directory of sessions.
#[derive(Debug)]
pub struct DirSchema {
    pub root: PathBuf,
    pub format: FormatKind,
    pub info: SchemaInfo,
    pub layout: LayoutInfo,
    pub files: Vec<PathBuf>,
}

/// Normalize a known format name.
pub fn normalize_format(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "codex" => Some(crate::CODEX),
        "claude" | "claude-code" | "claude_code" => Some(crate::CLAUDE_CODE),
        "pi" => Some(crate::PI),
        _ => None,
    }
}

fn detect_format(records: &[Map<String, Value>]) -> Option<&'static str> {
    // Codex rollout records.
    for obj in records {
        let ty = obj.get("type").and_then(Value::as_str);
        if matches!(
            ty,
            Some("session_meta" | "response_item" | "event_msg" | "turn_context" | "world_state")
        ) {
            return Some(crate::CODEX);
        }
    }
    // Claude Code: explicit parent/session/chain keys, or user/assistant envelopes with message.
    for obj in records {
        if obj.contains_key("parentUuid")
            || obj.contains_key("sessionId")
            || obj.contains_key("isSidechain")
        {
            return Some(crate::CLAUDE_CODE);
        }
        let ty = obj.get("type").and_then(Value::as_str);
        if matches!(ty, Some("user" | "assistant"))
            && obj
                .get("message")
                .and_then(Value::as_object)
                .is_some_and(|m| m.get("role").is_some())
        {
            return Some(crate::CLAUDE_CODE);
        }
    }
    // pi: session header plus pi entries (`message` with message.role, model/thinking changes).
    let has_pi_header = records.iter().any(|o| {
        o.get("type").and_then(Value::as_str) == Some("session")
            && (o.contains_key("cwd") || o.contains_key("version"))
            && !o.contains_key("payload")
    });
    let has_pi_entries = records.iter().any(|o| {
        let ty = o.get("type").and_then(Value::as_str);
        matches!(ty, Some("model_change" | "thinking_level_change"))
            || (ty == Some("message")
                && o.get("message")
                    .and_then(Value::as_object)
                    .is_some_and(|m| m.get("role").is_some()))
    });
    if has_pi_header && has_pi_entries {
        return Some(crate::PI);
    }
    if has_pi_entries
        && !records.iter().any(|o| {
            matches!(
                o.get("type").and_then(Value::as_str),
                Some("msg" | "message")
            )
        })
    {
        // model_change/thinking_level_change alone are still distinctly pi.
        return Some(crate::PI);
    }
    None
}

type SampleSet = Vec<(PathBuf, Vec<Map<String, Value>>)>;

fn collect_sample(
    files: &[PathBuf],
    max_files: usize,
    max_records: usize,
) -> (SampleSet, usize, usize) {
    let mut sampled_files = 0usize;
    let mut sampled_records = 0usize;
    let mut out = Vec::new();
    // Prefer recent files for version detection, but cap the number read.
    let mut sorted: Vec<PathBuf> = files.to_vec();
    sorted.sort_by(|a, b| {
        util::mtime_ms(b)
            .cmp(&util::mtime_ms(a))
            .then_with(|| a.cmp(b))
    });
    for path in sorted.into_iter().take(max_files) {
        let recs = util::read_head_objects(&path, 512 * 1024);
        if recs.is_empty() {
            continue;
        }
        let recs: Vec<Map<String, Value>> = recs.into_iter().take(max_records).collect();
        sampled_records += recs.len();
        sampled_files += 1;
        out.push((path, recs));
    }
    (out, sampled_files, sampled_records)
}

fn timestamp_style(samples: &[(PathBuf, Vec<Map<String, Value>>)]) -> String {
    let mut iso = 0usize;
    let mut epoch = 0usize;
    for (_, recs) in samples {
        for obj in recs {
            for key in ["timestamp", "time", "ts"] {
                match obj.get(key) {
                    Some(Value::String(s))
                        if jld_core::datetime::parse_rfc3339_millis(s).is_some() =>
                    {
                        iso += 1
                    }
                    Some(Value::Number(n))
                        if n.as_i64().is_some_and(|v| v.abs() > 100_000_000_000) =>
                    {
                        epoch += 1
                    }
                    _ => {}
                }
            }
            if let Some(msg) = obj.get("message").and_then(Value::as_object) {
                match msg.get("timestamp") {
                    Some(Value::Number(n))
                        if n.as_i64().is_some_and(|v| v.abs() > 100_000_000_000) =>
                    {
                        epoch += 1
                    }
                    Some(Value::String(s))
                        if jld_core::datetime::parse_rfc3339_millis(s).is_some() =>
                    {
                        iso += 1
                    }
                    _ => {}
                }
            }
        }
    }
    match (iso > 0, epoch > 0) {
        (true, false) => "iso8601".to_owned(),
        (false, true) => "epoch_ms".to_owned(),
        (true, true) => "mixed".to_owned(),
        (false, false) => "unknown".to_owned(),
    }
}

fn content_style(samples: &[(PathBuf, Vec<Map<String, Value>>)]) -> (String, Vec<String>) {
    let mut strings = 0usize;
    let mut arrays = 0usize;
    let mut markers: Vec<String> = Vec::new();
    let mut note = |m: &str| {
        if !markers.iter().any(|x| x == m) {
            markers.push(m.to_owned());
        }
    };
    for (_, recs) in samples {
        for obj in recs {
            let blocks = obj
                .get("message")
                .and_then(Value::as_object)
                .and_then(|m| m.get("content"))
                .or_else(|| obj.get("content"));
            match blocks {
                Some(Value::String(_)) => strings += 1,
                Some(Value::Array(items)) => {
                    arrays += 1;
                    for item in items {
                        if let Some(b) = item.as_object() {
                            match b.get("type").and_then(Value::as_str) {
                                Some("text") => note("text blocks"),
                                Some("thinking") => note("thinking blocks"),
                                Some("tool_use") => note("tool_use blocks"),
                                Some("tool_result") => note("tool_result blocks"),
                                Some("toolCall") => note("toolCall blocks"),
                                Some("image") | Some("input_image") => note("image blocks"),
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let style = match (strings > 0, arrays > 0) {
        (true, false) => "string",
        (false, true) => "blocks",
        (true, true) => "mixed",
        (false, false) => "unknown",
    };
    (style.to_owned(), markers)
}

fn version_marker(format: &str, samples: &[(PathBuf, Vec<Map<String, Value>>)]) -> Option<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (_, recs) in samples {
        for obj in recs {
            let v = match format {
                crate::CLAUDE_CODE => obj
                    .get("version")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                crate::PI => {
                    if obj.get("type").and_then(Value::as_str) == Some("session") {
                        obj.get("version")
                            .and_then(Value::as_u64)
                            .map(|v| v.to_string())
                    } else {
                        None
                    }
                }
                crate::CODEX => {
                    if obj.get("type").and_then(Value::as_str) == Some("session_meta") {
                        obj.get("payload")
                            .and_then(Value::as_object)
                            .and_then(|p| p.get("cli_version"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(v) = v {
                *counts.entry(v).or_insert(0) += 1;
            }
        }
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
        .map(|(v, _)| v)
}

fn relative_parents(root: &Path, files: &[PathBuf]) -> Vec<PathBuf> {
    files
        .iter()
        .map(|f| {
            let comps = util::rel_components(root, f);
            if comps.len() <= 1 {
                PathBuf::new()
            } else {
                comps[..comps.len() - 1].iter().collect()
            }
        })
        .collect()
}

fn known_layout(
    format: &str,
    root: PathBuf,
    dir: &Path,
    files: &[PathBuf],
    root_descended: bool,
) -> LayoutInfo {
    let parents = relative_parents(&root, files);
    let any_nested = parents.iter().any(|p| !p.as_os_str().is_empty());
    let basename = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let nesting = match format {
        crate::CLAUDE_CODE => {
            if files.is_empty() {
                if basename == "projects" {
                    Nesting::Project
                } else {
                    Nesting::Direct
                }
            } else if any_nested {
                Nesting::Project
            } else {
                Nesting::Direct
            }
        }
        crate::PI => {
            if files.is_empty() {
                if basename == "sessions" {
                    Nesting::Project
                } else {
                    Nesting::Direct
                }
            } else if any_nested {
                Nesting::Project
            } else {
                Nesting::Direct
            }
        }
        crate::CODEX => {
            if files.is_empty() {
                if basename == "sessions" || root_descended {
                    Nesting::Dated
                } else {
                    Nesting::Direct
                }
            } else if any_nested {
                Nesting::Dated
            } else {
                Nesting::Direct
            }
        }
        _ => Nesting::Direct,
    };
    let description = match (format, &nesting) {
        (crate::CLAUDE_CODE, Nesting::Project) => "<project-slug>/<session-id>.jsonl",
        (crate::CLAUDE_CODE, _) => "<session-id>.jsonl",
        (crate::PI, Nesting::Project) => "<project-slug>/<timestamp>_<session-id>.jsonl",
        (crate::PI, _) => "<timestamp>_<session-id>.jsonl",
        (crate::CODEX, Nesting::Dated) => "<YYYY>/<MM>/<DD>/rollout-<timestamp>-<session-id>.jsonl",
        (crate::CODEX, _) => "rollout-<timestamp>-<session-id>.jsonl",
        _ => "<session-id>.jsonl",
    };
    LayoutInfo {
        root,
        nesting,
        extension: "jsonl".to_owned(),
        project_dirs: Vec::new(),
        slug_transform: None,
        filename_pattern: "<session-id>.jsonl".to_owned(),
        description: description.to_owned(),
    }
}

fn is_container(dir: &Path, _files: &[PathBuf], sub: &str) -> Option<PathBuf> {
    let candidate = dir.join(sub);
    if !candidate.is_dir() {
        return None;
    }
    // Descend when the container itself holds session files; unrelated loose `.jsonl`
    // files next to it (for example `~/.claude/history.jsonl` or
    // `~/.codex/session_index.jsonl`) do not prevent finding `projects/` or `sessions/`.
    let has_sessions = util::collect_jsonl(&candidate)
        .ok()
        .is_some_and(|v| !v.is_empty());
    has_sessions.then_some(candidate)
}

/// Infer the schema of a directory of sessions. `explicit` forces a known format when
/// the directory is empty or its files are ambiguous.
pub fn infer_dir(dir: &Path, explicit: Option<&str>) -> Result<DirSchema, ConvertError> {
    let explicit_norm = match explicit {
        Some(name) => Some(normalize_format(name).ok_or_else(|| {
            ConvertError::Usage(format!(
                "unknown session format {name:?} (known: codex, claude-code, pi; omit the flag to infer it from the directory)"
            ))
        })?),
        None => None,
    };
    if !dir.is_dir() && explicit_norm.is_none() {
        return Err(ConvertError::Usage(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    let all_files = if dir.is_dir() {
        util::collect_jsonl(dir)?
    } else {
        Vec::new()
    };
    if all_files.is_empty() && explicit_norm.is_none() {
        return Err(ConvertError::Usage(format!(
            "cannot infer a session schema from {}: no .jsonl files found; add existing sessions there or name the format explicitly (--from/--to codex|claude-code|pi)",
            dir.display()
        )));
    }

    let (samples, files_sampled, records_sampled) = collect_sample(&all_files, 32, 120);

    // Tally detected formats across sampled files.
    let mut detected_counts: HashMap<&'static str, usize> = HashMap::new();
    let mut generic_records: Vec<Map<String, Value>> = Vec::new();
    for (_, recs) in &samples {
        match detect_format(recs) {
            Some(f) => *detected_counts.entry(f).or_insert(0) += 1,
            None => {
                generic_records.extend(recs.iter().cloned());
            }
        }
    }
    let detected = detected_counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(b.0)))
        .map(|(f, _)| f);

    // If files were mixed with unrecognized ones and no known format dominates, try generic.
    let chosen = explicit_norm.or(detected);
    let format = match chosen {
        Some(crate::CLAUDE_CODE) => FormatKind::ClaudeCode,
        Some(crate::PI) => FormatKind::Pi,
        Some(crate::CODEX) => FormatKind::Codex,
        Some(other) => {
            return Err(ConvertError::Usage(format!(
                "unsupported session format {other}"
            )));
        }
        None => {
            let mut recs = generic_records;
            if recs.is_empty() {
                for (_, r) in &samples {
                    recs.extend(r.iter().cloned());
                }
            }
            let schema = generic::infer_schema(&recs)?;
            FormatKind::Generic(Box::new(schema))
        }
    };
    let format_name = match &format {
        FormatKind::ClaudeCode => crate::CLAUDE_CODE.to_owned(),
        FormatKind::Pi => crate::PI.to_owned(),
        FormatKind::Codex => crate::CODEX.to_owned(),
        FormatKind::Generic(_) => "inferred".to_owned(),
    };

    // Effective root: descend into the known container directory when the user pointed at
    // `~/.claude`, `~/.pi/agent` or `~/.codex` instead of the sessions root.
    let descended = match &format {
        FormatKind::ClaudeCode => is_container(dir, &all_files, "projects"),
        FormatKind::Pi | FormatKind::Codex => is_container(dir, &all_files, "sessions"),
        FormatKind::Generic(_) => None,
    };
    let root_descended = descended.is_some();
    let root = descended.unwrap_or_else(|| dir.to_path_buf());
    let files = if root == dir {
        all_files
    } else {
        util::collect_jsonl(&root)?
    };

    let style_markers = content_style(&samples);
    let content = style_markers.0;
    let mut markers = style_markers.1;
    let timestamp = timestamp_style(&samples);
    let version = version_marker(&format_name, &samples).or_else(|| match &format {
        FormatKind::Pi => Some("3".to_owned()),
        _ => None,
    });
    match &format {
        FormatKind::ClaudeCode => {
            markers.push("parentUuid/sessionId chain".to_owned());
            markers.push("message.content blocks".to_owned());
        }
        FormatKind::Pi => {
            markers.push("session header".to_owned());
            markers.push("id/parentId entries".to_owned());
            markers.push("message.role entries".to_owned());
        }
        FormatKind::Codex => {
            markers.push("session_meta header".to_owned());
            markers.push("response_item events".to_owned());
        }
        FormatKind::Generic(schema) => {
            markers.extend(schema.markers.clone());
        }
    }

    let layout = match &format {
        FormatKind::Generic(schema) => generic::infer_layout(schema, &root, &samples)?,
        _ => known_layout(&format_name, root.clone(), dir, &files, root_descended),
    };

    let info = SchemaInfo {
        format: format_name,
        source: if explicit_norm.is_some() {
            "explicit".to_owned()
        } else {
            "inferred".to_owned()
        },
        files_sampled,
        records_sampled,
        layout: layout.description.clone(),
        timestamp,
        content,
        version,
        markers,
    };

    Ok(DirSchema {
        root,
        format,
        info,
        layout,
        files,
    })
}
