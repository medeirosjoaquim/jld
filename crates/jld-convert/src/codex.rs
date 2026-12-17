//! Codex rollout sessions (`$CODEX_HOME/sessions/YYYY/MM/DD/rollout-…-<session-id>.jsonl`).
//!
//! Codex writes a stream of typed records: `session_meta`, `turn_context`, `event_msg`,
//! `response_item`, `world_state`, `token_usage_record`, … Conversation content lives in
//! `response_item` records:
//!
//! | `response_item.payload.type` | Meaning |
//! | --- | --- |
//! | `message` (`role: user`) | `input_text` prompts and `input_image` data URLs; environment wrappers are injected context |
//! | `message` (`role: assistant`) | `output_text` replies |
//! | `custom_tool_call` / `function_call` | tool call with `call_id`, name and input |
//! | `custom_tool_call_output` / `function_call_output` | tool output for that `call_id` |
//! | `reasoning` | hidden/encrypted reasoning — skipped |
//!
//! `event_msg.item_completed` duplicates the `response_item` content and is skipped; model
//! changes come from `turn_context` and `event_msg.thread_settings_applied`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use jld_core::analyzer::analyze_terms;
use jld_core::datetime::{format_rfc3339_millis, parse_rfc3339_millis};
use jld_core::query::{Clause, TextQuery, parse_query};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::ir::{Built, CheckOutcome, ImageData, Item, ItemKind, SourceStats, Transcript};
use crate::{CODEX, ConversionCounts, ConvertError, RoundTrip, SessionInfo};

/// A resolved source session (the path is what `read_session` opens).
#[derive(Debug, Clone)]
pub struct Selection {
    pub info: SessionInfo,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct IndexEntry {
    title: Option<String>,
    updated_at: Option<String>,
    updated_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub(crate) struct Scanned {
    pub(crate) info: SessionInfo,
    pub(crate) user_text: String,
    pub(crate) assistant_text: String,
}

pub(crate) fn load_index(home: &Path) -> HashMap<String, IndexEntry> {
    let mut out = HashMap::new();
    let Ok(text) = fs::read_to_string(home.join("session_index.jsonl")) else {
        return out;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(id) = v.get("id").and_then(Value::as_str) else {
            continue;
        };
        let title = v
            .get("thread_name")
            .or_else(|| v.get("title"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        let updated_at = v
            .get("updated_at")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let updated_ms = updated_at.as_deref().and_then(parse_rfc3339_millis);
        out.insert(
            id.to_ascii_lowercase(),
            IndexEntry {
                title,
                updated_at,
                updated_ms,
            },
        );
    }
    out
}

fn collect_jsonl(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), ConvertError> {
    let rd = fs::read_dir(dir)
        .map_err(|e| ConvertError::Io(format!("cannot read directory {}: {e}", dir.display())))?;
    for entry in rd {
        let entry = entry.map_err(|e| {
            ConvertError::Io(format!("cannot read directory {}: {e}", dir.display()))
        })?;
        let Ok(ty) = entry.file_type() else { continue };
        if ty.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ty.is_dir() {
            collect_jsonl(&p, out)?;
        } else if ty.is_file() && p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
            out.push(p);
        }
    }
    Ok(())
}

fn list_files(home: &Path) -> Result<Vec<PathBuf>, ConvertError> {
    let dir = home.join("sessions");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    collect_jsonl(&dir, &mut files)?;
    files.sort();
    Ok(files)
}

fn file_mtime_ms(md: &fs::Metadata) -> Option<i64> {
    md.modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

fn id_from_filename(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    if stem.len() < 36 {
        return None;
    }
    let tail = stem.get(stem.len() - 36..)?;
    Uuid::parse_str(tail)
        .ok()
        .map(|u| u.to_string())
        .or_else(|| Some(tail.to_ascii_lowercase()).filter(|s| looks_like_id(s) && s.len() == 36))
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i >= max {
            out.push('…');
            break;
        }
        out.push(if c == '\n' || c == '\r' || c == '\t' {
            ' '
        } else {
            c
        });
    }
    out
}

fn parse_line(bytes: &[u8]) -> Option<serde_json::Map<String, Value>> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    match v {
        Value::Object(o) => Some(o),
        _ => None,
    }
}

fn first_text(list: &Value) -> Option<String> {
    let items = list.as_array()?;
    let mut texts = Vec::new();
    for item in items {
        let Some(b) = item.as_object() else { continue };
        let ty = b.get("type").and_then(Value::as_str).unwrap_or("");
        if matches!(ty, "input_text" | "output_text" | "text")
            && let Some(t) = b.get("text").and_then(Value::as_str)
        {
            texts.push(t);
        }
    }
    let joined: Vec<&str> = texts.into_iter().filter(|t| !t.trim().is_empty()).collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined.join("\n\n"))
    }
}

fn message_text(content: Option<&Value>) -> Option<String> {
    match content {
        Some(Value::String(s)) => (!s.trim().is_empty()).then(|| s.clone()),
        Some(v @ Value::Array(_)) => first_text(v),
        _ => None,
    }
}

fn is_injected_context(text: &str) -> bool {
    text.trim_start().starts_with("<environment_context>")
}

fn parse_data_url(url: &str) -> Option<ImageData> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(";base64,")?;
    let media_type = meta.trim();
    if media_type.is_empty() || !media_type.starts_with("image/") || data.is_empty() {
        return None;
    }
    if data.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    Some(ImageData {
        media_type: media_type.to_owned(),
        data: data.to_owned(),
    })
}

fn extract_user(
    content: Option<&Value>,
    stats: &mut SourceStats,
) -> (Option<String>, Vec<ImageData>) {
    let mut texts = Vec::new();
    let mut images = Vec::new();
    match content {
        Some(Value::String(s)) => texts.push(s.clone()),
        Some(Value::Array(items)) => {
            for item in items {
                let Some(b) = item.as_object() else {
                    stats.unsupported_content += 1;
                    continue;
                };
                match b.get("type").and_then(Value::as_str) {
                    Some("input_text") | Some("output_text") | Some("text") => {
                        if let Some(t) = b.get("text").and_then(Value::as_str) {
                            texts.push(t.to_owned());
                        }
                    }
                    Some("input_image") => match b.get("image_url").and_then(Value::as_str) {
                        Some(url) => match parse_data_url(url) {
                            Some(img) => images.push(img),
                            None => stats.dropped_images += 1,
                        },
                        None => stats.dropped_images += 1,
                    },
                    _ => stats.unsupported_content += 1,
                }
            }
        }
        _ => {}
    }
    let joined: Vec<String> = texts.into_iter().filter(|t| !t.trim().is_empty()).collect();
    let text = (!joined.is_empty()).then(|| joined.join("\n\n"));
    (text, images)
}

fn extract_assistant(content: Option<&Value>) -> Option<String> {
    match content {
        Some(Value::String(s)) => (!s.trim().is_empty()).then(|| s.clone()),
        Some(v @ Value::Array(_)) => first_text(v),
        _ => None,
    }
}

fn call_id_of(payload: &serde_json::Map<String, Value>, line_no: u64) -> String {
    payload
        .get("call_id")
        .and_then(Value::as_str)
        .or_else(|| payload.get("id").and_then(Value::as_str))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("call_L{line_no}"))
}

fn extract_tool_input(ty: &str, payload: &serde_json::Map<String, Value>) -> Value {
    match ty {
        "function_call" => match payload.get("arguments") {
            Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
                Ok(v @ Value::Object(_)) => v,
                _ => json!({ "arguments": s }),
            },
            Some(v @ Value::Object(_)) => v.clone(),
            Some(Value::Null) | None => json!({}),
            Some(v) => json!({ "arguments": v }),
        },
        _ => match payload.get("input") {
            Some(Value::String(s)) => json!({ "code": s }),
            Some(v @ Value::Object(_)) => v.clone(),
            Some(Value::Null) | None => json!({}),
            Some(v) => json!({ "input": v }),
        },
    }
}

fn extract_tool_output(payload: &serde_json::Map<String, Value>) -> String {
    match payload.get("output") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => {
            let mut parts = Vec::new();
            for item in items {
                if let Some(s) = item.as_str() {
                    parts.push(s.to_owned());
                } else if let Some(b) = item.as_object() {
                    let ty = b.get("type").and_then(Value::as_str).unwrap_or("");
                    if matches!(ty, "" | "input_text" | "output_text" | "text")
                        && let Some(t) = b.get("text").and_then(Value::as_str)
                    {
                        parts.push(t.to_owned());
                    }
                }
            }
            parts.join("\n")
        }
        Some(Value::Null) | None => String::new(),
        Some(v) => serde_json::to_string(v).unwrap_or_default(),
    }
}

fn base_info(path: &Path, md: &fs::Metadata, index: &HashMap<String, IndexEntry>) -> SessionInfo {
    let mtime = file_mtime_ms(md);
    let mut info = SessionInfo {
        format: CODEX.to_owned(),
        id: id_from_filename(path).unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("session")
                .to_owned()
        }),
        title: None,
        cwd: None,
        model: None,
        provider: None,
        search_text: None,
        path: path.to_path_buf(),
        started_at: None,
        updated_at: mtime.map(jld_core::datetime::format_rfc3339_millis),
        last_activity_at: None,
        updated_ms: mtime,
    };
    if let Some(entry) = index.get(&info.id.to_ascii_lowercase()) {
        info.title = entry.title.clone();
        if entry.updated_at.is_some() {
            info.updated_at = entry.updated_at.clone();
        }
        if entry.updated_ms.is_some() {
            info.updated_ms = entry.updated_ms;
        }
    }
    info
}

fn apply_index(info: &mut SessionInfo, index: &HashMap<String, IndexEntry>) {
    if let Some(entry) = index.get(&info.id.to_ascii_lowercase()) {
        if info.title.is_none() {
            info.title = entry.title.clone();
        }
        if entry.updated_ms.is_some() {
            info.updated_at = entry.updated_at.clone();
            info.updated_ms = entry.updated_ms;
        }
    }
}

pub(crate) fn scan_session(
    path: &Path,
    index: &HashMap<String, IndexEntry>,
) -> Result<Scanned, ConvertError> {
    let md = fs::metadata(path)
        .map_err(|e| ConvertError::Io(format!("cannot read {}: {e}", path.display())))?;
    let mut info = base_info(path, &md, index);
    let file = fs::File::open(path)
        .map_err(|e| ConvertError::Io(format!("cannot read {}: {e}", path.display())))?;
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut saw_codex = false;
    let mut user_text = String::new();
    let mut assistant_text = String::new();
    let mut first_user: Option<String> = None;
    let mut meta_cwd: Option<String> = None;
    let mut meta_started: Option<String> = None;
    let mut model: Option<String> = None;
    let mut last_activity_ms: Option<i64> = None;
    loop {
        buf.clear();
        let n = reader
            .read_until(b'\n', &mut buf)
            .map_err(|e| ConvertError::Io(format!("cannot read {}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        let line = trim_bytes(&buf);
        if line.is_empty() {
            continue;
        }
        let Some(obj) = parse_line(line) else {
            continue;
        };
        let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = obj.get("payload").and_then(Value::as_object);
        match ty {
            "session_meta" => {
                saw_codex = true;
                if let Some(p) = payload {
                    if let Some(id) = p
                        .get("session_id")
                        .or_else(|| p.get("id"))
                        .and_then(Value::as_str)
                    {
                        info.id = id.to_owned();
                    }
                    if let Some(cwd) = p.get("cwd").and_then(Value::as_str) {
                        meta_cwd = jld_sessions::clean_path(cwd);
                    }
                    if let Some(ts) = p.get("timestamp").and_then(Value::as_str) {
                        meta_started = Some(ts.to_owned());
                    } else if let Some(ts) = obj.get("timestamp").and_then(Value::as_str) {
                        meta_started = Some(ts.to_owned());
                    }
                }
            }
            "turn_context" => {
                saw_codex = true;
                if let Some(p) = payload
                    && let Some(m) = p.get("model").and_then(Value::as_str)
                {
                    model = Some(m.to_owned());
                }
            }
            "event_msg" => {
                saw_codex = true;
                if let Some(p) = payload
                    && p.get("type").and_then(Value::as_str) == Some("thread_settings_applied")
                    && let Some(m) = p
                        .get("thread_settings")
                        .and_then(Value::as_object)
                        .and_then(|s| s.get("model"))
                        .and_then(Value::as_str)
                {
                    model = Some(m.to_owned());
                }
            }
            "response_item" => {
                saw_codex = true;
                let Some(p) = payload else { continue };
                let ptype = p.get("type").and_then(Value::as_str).unwrap_or("");
                let is_conv = match ptype {
                    "message" => matches!(
                        p.get("role").and_then(Value::as_str),
                        Some("user" | "assistant")
                    ),
                    "custom_tool_call"
                    | "function_call"
                    | "custom_tool_call_output"
                    | "function_call_output" => true,
                    _ => false,
                };
                if is_conv
                    && let Some(ms) = obj
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .and_then(parse_rfc3339_millis)
                {
                    last_activity_ms = Some(last_activity_ms.map_or(ms, |prev| prev.max(ms)));
                }
                if ptype != "message" {
                    continue;
                }
                let role = p.get("role").and_then(Value::as_str).unwrap_or("");
                let text = message_text(p.get("content"));
                match role {
                    "user" => {
                        if let Some(t) = text
                            && !is_injected_context(&t)
                        {
                            if first_user.is_none() {
                                first_user = Some(truncate_chars(t.trim(), 80));
                            }
                            if !user_text.is_empty() {
                                user_text.push('\n');
                            }
                            user_text.push_str(&t);
                        }
                    }
                    "assistant" => {
                        if let Some(t) = text {
                            if !assistant_text.is_empty() {
                                assistant_text.push('\n');
                            }
                            assistant_text.push_str(&t);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if !saw_codex {
        return Err(ConvertError::Format(format!(
            "{} does not look like a Codex session (no session_meta or response_item entries)",
            path.display()
        )));
    }
    info.cwd = meta_cwd;
    info.started_at = meta_started;
    info.model = model;
    apply_index(&mut info, index);
    if info.title.is_none() {
        info.title = first_user;
    }
    info.last_activity_at = last_activity_ms.map(jld_core::datetime::format_rfc3339_millis);
    Ok(Scanned {
        info,
        user_text,
        assistant_text,
    })
}

fn trim_bytes(buf: &[u8]) -> &[u8] {
    let mut end = buf.len();
    while end > 0 && matches!(buf[end - 1], b'\n' | b'\r' | b' ' | b'\t') {
        end -= 1;
    }
    let mut start = 0;
    while start < end && matches!(buf[start], b' ' | b'\t') {
        start += 1;
    }
    &buf[start..end]
}

/// Parse one Codex session file in full, preserving visible messages, tool calls/results and images.
pub fn read_session(path: &Path) -> Result<Transcript, ConvertError> {
    let md = fs::metadata(path)
        .map_err(|e| ConvertError::Io(format!("cannot read {}: {e}", path.display())))?;
    let index = HashMap::new();
    let mut info = base_info(path, &md, &index);
    let file = fs::File::open(path)
        .map_err(|e| ConvertError::Io(format!("cannot read {}: {e}", path.display())))?;
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut stats = SourceStats::default();
    let mut items: Vec<Item> = Vec::new();
    let mut saw_codex = false;
    let mut line_no = 0u64;
    let mut current_model: Option<String> = None;
    let mut last_model: Option<String> = None;
    let mut created_ms: Option<i64> = None;
    let mut meta_started: Option<String> = None;
    let mut meta_cwd: Option<String> = None;

    loop {
        buf.clear();
        let n = reader
            .read_until(b'\n', &mut buf)
            .map_err(|e| ConvertError::Io(format!("cannot read {}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        line_no += 1;
        let line = trim_bytes(&buf);
        if line.is_empty() {
            continue;
        }
        let Some(obj) = parse_line(line) else {
            stats.malformed_lines += 1;
            continue;
        };
        let top_time = obj
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_millis);
        let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = obj.get("payload").and_then(Value::as_object);
        match ty {
            "session_meta" => {
                saw_codex = true;
                if let Some(p) = payload {
                    if let Some(id) = p
                        .get("session_id")
                        .or_else(|| p.get("id"))
                        .and_then(Value::as_str)
                    {
                        info.id = id.to_owned();
                    }
                    if let Some(cwd) = p.get("cwd").and_then(Value::as_str) {
                        meta_cwd = jld_sessions::clean_path(cwd);
                    }
                    if let Some(ts) = p.get("timestamp").and_then(Value::as_str) {
                        meta_started = Some(ts.to_owned());
                        created_ms = parse_rfc3339_millis(ts).or(created_ms);
                    }
                    if let Some(m) = p.get("model").and_then(Value::as_str) {
                        current_model = Some(m.to_owned());
                        last_model = current_model.clone();
                    }
                }
                if created_ms.is_none() {
                    created_ms = top_time;
                }
            }
            "turn_context" => {
                saw_codex = true;
                if let Some(p) = payload
                    && let Some(m) = p.get("model").and_then(Value::as_str)
                {
                    current_model = Some(m.to_owned());
                    last_model = current_model.clone();
                }
            }
            "event_msg" => {
                saw_codex = true;
                let ptype = payload
                    .and_then(|p| p.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if ptype == "item_completed" {
                    stats.duplicate_events += 1;
                } else {
                    stats.bookkeeping += 1;
                    if ptype == "thread_settings_applied"
                        && let Some(m) = payload
                            .and_then(|p| p.get("thread_settings"))
                            .and_then(Value::as_object)
                            .and_then(|s| s.get("model"))
                            .and_then(Value::as_str)
                    {
                        current_model = Some(m.to_owned());
                        last_model = current_model.clone();
                    }
                }
            }
            "response_item" => {
                saw_codex = true;
                let Some(p) = payload else {
                    stats.bookkeeping += 1;
                    continue;
                };
                let ptype = p.get("type").and_then(Value::as_str).unwrap_or("");
                match ptype {
                    "message" => {
                        let role = p.get("role").and_then(Value::as_str).unwrap_or("");
                        match role {
                            "developer" | "system" => stats.developer_messages += 1,
                            "user" => {
                                let (text, images) = extract_user(p.get("content"), &mut stats);
                                if text.as_deref().is_some_and(is_injected_context) {
                                    stats.injected_context += 1;
                                    continue;
                                }
                                if text.is_none() && images.is_empty() {
                                    stats.unsupported_content += 1;
                                    continue;
                                }
                                items.push(Item {
                                    time_ms: top_time,
                                    model: None,
                                    provider: None,
                                    kind: ItemKind::User { text, images },
                                });
                            }
                            "assistant" => {
                                let Some(text) = extract_assistant(p.get("content")) else {
                                    stats.unsupported_content += 1;
                                    continue;
                                };
                                items.push(Item {
                                    time_ms: top_time,
                                    model: current_model.clone(),
                                    provider: None,
                                    kind: ItemKind::Assistant { text },
                                });
                            }
                            _ => stats.bookkeeping += 1,
                        }
                    }
                    "reasoning" => stats.reasoning += 1,
                    "custom_tool_call" | "function_call" => {
                        let call_id = call_id_of(p, line_no);
                        let name = p
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_owned();
                        let input = extract_tool_input(ptype, p);
                        items.push(Item {
                            time_ms: top_time,
                            model: current_model.clone(),
                            provider: None,
                            kind: ItemKind::ToolCall {
                                call_id,
                                name,
                                input,
                            },
                        });
                    }
                    "custom_tool_call_output" | "function_call_output" => {
                        let call_id = call_id_of(p, line_no);
                        let output = extract_tool_output(p);
                        items.push(Item {
                            time_ms: top_time,
                            model: None,
                            provider: None,
                            kind: ItemKind::ToolResult {
                                call_id,
                                output,
                                images: Vec::new(),
                                is_error: None,
                            },
                        });
                    }
                    _ => stats.bookkeeping += 1,
                }
            }
            _ => stats.bookkeeping += 1,
        }
    }
    if !saw_codex {
        return Err(ConvertError::Format(format!(
            "{} does not look like a Codex session (no session_meta or response_item entries)",
            path.display()
        )));
    }
    if items.is_empty() {
        return Err(ConvertError::Format(format!(
            "{} contains no convertible Codex conversation entries",
            path.display()
        )));
    }
    info.cwd = meta_cwd;
    info.started_at = meta_started;
    info.model = last_model.or(info.model);
    info.updated_ms = file_mtime_ms(&md);
    info.updated_at = info
        .updated_ms
        .map(jld_core::datetime::format_rfc3339_millis);
    info.last_activity_at = items
        .iter()
        .filter_map(|i| i.time_ms)
        .max()
        .map(jld_core::datetime::format_rfc3339_millis);
    Ok(Transcript {
        info,
        created_ms,
        items,
        stats,
    })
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

fn score_query(query: &TextQuery, scanned: &Scanned) -> Option<i64> {
    let title_tokens = tokens_of(scanned.info.title.as_deref().unwrap_or(""));
    let user_tokens = tokens_of(&scanned.user_text);
    let assistant_tokens = tokens_of(&scanned.assistant_text);
    let meta = format!(
        "{} {} {} {}",
        scanned.info.id,
        scanned.info.cwd.as_deref().unwrap_or(""),
        scanned.info.model.as_deref().unwrap_or(""),
        scanned.info.path.display()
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

struct Candidate {
    info: SessionInfo,
    score: i64,
}

fn project_ok(info: &SessionInfo, project: Option<&str>) -> bool {
    let Some(project) = project else {
        return true;
    };
    info.cwd
        .as_deref()
        .is_some_and(|cwd| jld_sessions::is_within(project, cwd))
}

fn scan_all(
    home: &Path,
    project: Option<&str>,
    query: Option<&TextQuery>,
) -> Result<Vec<Candidate>, ConvertError> {
    let files = list_files(home)?;
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let index = load_index(home);
    let mut out = Vec::new();
    for path in files {
        let scanned = match scan_session(&path, &index) {
            Ok(s) => s,
            Err(ConvertError::Io(e)) => return Err(ConvertError::Io(e)),
            Err(_) => continue,
        };
        if !project_ok(&scanned.info, project) {
            continue;
        }
        let score = match query {
            Some(q) => match score_query(q, &scanned) {
                Some(s) => s,
                None => continue,
            },
            None => 0,
        };
        out.push(Candidate {
            info: scanned.info,
            score,
        });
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
    files: &[PathBuf],
    index: &HashMap<String, IndexEntry>,
    project: Option<&str>,
    needle: &str,
) -> Result<Vec<SessionInfo>, ConvertError> {
    let mut out = Vec::new();
    for path in files {
        let scanned = match scan_session(path, index) {
            Ok(s) => s,
            Err(ConvertError::Io(e)) => return Err(ConvertError::Io(e)),
            Err(_) => continue,
        };
        if project_ok(&scanned.info, project) && normalize_id(&scanned.info.id).starts_with(needle)
        {
            out.push(scanned.info);
        }
    }
    out.sort_by(|a, b| {
        b.updated_ms
            .cmp(&a.updated_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

/// List source sessions matching `query` (or all, newest first, when `query` is absent).
pub fn list_matching(
    home: &Path,
    project: Option<&str>,
    query: Option<&str>,
    latest: bool,
) -> Result<Vec<SessionInfo>, ConvertError> {
    let parsed = match query {
        Some(q) => Some(parse_query(q).map_err(|e| ConvertError::Usage(e.to_string()))?),
        None => None,
    };
    let files = list_files(home)?;
    if files.is_empty() {
        return Err(ConvertError::NotFound(format!(
            "no Codex sessions found under {}",
            home.join("sessions").display()
        )));
    }
    let index = load_index(home);
    let mut combined: Vec<Candidate> = Vec::new();
    let id_norm = query.filter(|q| looks_like_id(q)).map(normalize_id);
    if let Some(needle) = id_norm.as_deref() {
        for info in id_prefix_matches(&files, &index, project, needle)? {
            combined.push(Candidate { info, score: 1000 });
        }
    }
    if combined.is_empty() {
        let mut rest = scan_all(home, project, parsed.as_ref())?;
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

/// Find exactly one source session (path, id prefix, text query, or `--latest`).
pub fn resolve(
    home: &Path,
    project: Option<&str>,
    query: Option<&str>,
    latest: bool,
) -> Result<Selection, ConvertError> {
    if let Some(q) = query {
        let candidate_path = Path::new(q);
        if candidate_path.is_file() {
            let index = load_index(home);
            let scanned = scan_session(candidate_path, &index)?;
            return Ok(Selection {
                path: scanned.info.path.clone(),
                info: scanned.info,
            });
        }
    }
    if query.is_none() && !latest {
        return Err(ConvertError::Usage(
            "give a Codex session to find (a path, session id/prefix or text query) or pass --latest"
                .into(),
        ));
    }
    let files = list_files(home)?;
    if files.is_empty() {
        return Err(ConvertError::NotFound(format!(
            "no Codex sessions found under {}",
            home.join("sessions").display()
        )));
    }
    let index = load_index(home);

    if let Some(q) = query
        && looks_like_id(q)
    {
        let needle = normalize_id(q);
        let matches = id_prefix_matches(&files, &index, project, &needle)?;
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
    let mut candidates = scan_all(home, project, parsed.as_ref())?;
    if candidates.is_empty() {
        return Err(ConvertError::NotFound(match query {
            Some(q) => format!("no Codex session matches {q:?}"),
            None => "no Codex sessions found".to_owned(),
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

// ---------------------------------------------------------------------------
// Target writer and format check
// ---------------------------------------------------------------------------

/// Options for rewriting a normalized transcript as a Codex rollout.
#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub session_id: String,
    pub cwd: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub now_ms: i64,
}

fn ordinal_value(n: u64) -> Value {
    json!(n)
}

/// Rewrite a normalized transcript as Codex `session_meta` + `turn_context` +
/// `response_item` records.
pub fn build(transcript: &Transcript, opts: &BuildOptions) -> Built {
    let mut values: Vec<Value> = Vec::new();
    let mut counts = ConversionCounts::default();
    let mut warnings: Vec<String> = Vec::new();
    let mut unmatched_results = 0u64;
    let mut lost_errors = 0u64;
    let mut dropped_result_images = 0u64;
    let start_ms = transcript
        .created_ms
        .or_else(|| transcript.items.first().and_then(|i| i.time_ms))
        .unwrap_or(opts.now_ms);
    let source_model = transcript.info.model.clone().or_else(|| {
        transcript.items.iter().find_map(|i| {
            if matches!(
                i.kind,
                ItemKind::Assistant { .. } | ItemKind::ToolCall { .. }
            ) {
                i.model.clone()
            } else {
                None
            }
        })
    });
    let model = opts
        .model
        .clone()
        .or(source_model)
        .unwrap_or_else(|| "unknown".to_owned());
    let provider = opts
        .provider
        .clone()
        .or_else(|| transcript.info.provider.clone())
        .unwrap_or_else(|| "jld-convert".to_owned());
    let mut ordinal = 0u64;
    values.push(json!({
        "timestamp": format_rfc3339_millis(start_ms),
        "ordinal": ordinal_value(ordinal),
        "type": "session_meta",
        "payload": {
            "id": opts.session_id,
            "session_id": opts.session_id,
            "timestamp": format_rfc3339_millis(start_ms),
            "cwd": opts.cwd,
            "originator": "jld-convert",
            "cli_version": "jld-convert",
            "model_provider": provider,
            "base_instructions": {"text": ""}
        }
    }));
    ordinal += 1;
    values.push(json!({
        "timestamp": format_rfc3339_millis(start_ms),
        "ordinal": ordinal_value(ordinal),
        "type": "turn_context",
        "payload": {
            "cwd": opts.cwd,
            "model": model
        }
    }));
    ordinal += 1;

    let mut last_time = start_ms;
    let mut adjusted = 0u64;
    let mut pending_order: Vec<String> = Vec::new();
    let mut pending: HashMap<String, bool> = HashMap::new();
    let mut used_ids: HashSet<String> = HashSet::new();

    for item in &transcript.items {
        let mut t = item.time_ms.unwrap_or(last_time);
        if t < last_time {
            t = last_time;
            adjusted += 1;
        }
        last_time = t;
        let ts = format_rfc3339_millis(t);
        match &item.kind {
            ItemKind::User { text, images } => {
                let mut content: Vec<Value> = Vec::new();
                if let Some(txt) = text.as_deref()
                    && !txt.trim().is_empty()
                {
                    content.push(json!({ "type": "input_text", "text": txt }));
                }
                for img in images {
                    content.push(json!({
                        "type": "input_image",
                        "image_url": format!("data:{};base64,{}", img.media_type, img.data)
                    }));
                    counts.images += 1;
                }
                if content.is_empty() {
                    continue;
                }
                if text.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                    counts.user_messages += 1;
                }
                values.push(json!({
                    "timestamp": ts,
                    "ordinal": ordinal_value(ordinal),
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "user",
                        "content": content
                    }
                }));
                ordinal += 1;
            }
            ItemKind::Assistant { text } => {
                values.push(json!({
                    "timestamp": ts,
                    "ordinal": ordinal_value(ordinal),
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "assistant",
                        "content": [{ "type": "output_text", "text": text }]
                    }
                }));
                ordinal += 1;
                counts.assistant_messages += 1;
            }
            ItemKind::ToolCall {
                call_id,
                name,
                input,
            } => {
                let call_id = if call_id.trim().is_empty() {
                    format!("call_{}", Uuid::new_v4().simple())
                } else if used_ids.insert(call_id.clone()) {
                    call_id.clone()
                } else {
                    format!("call_{}", Uuid::new_v4().simple())
                };
                pending_order.push(call_id.clone());
                pending.insert(call_id.clone(), false);
                let arguments = serde_json::to_string(input).unwrap_or_else(|_| "{}".into());
                values.push(json!({
                    "timestamp": ts,
                    "ordinal": ordinal_value(ordinal),
                    "type": "response_item",
                    "payload": {
                        "type": "function_call",
                        "call_id": call_id,
                        "name": name,
                        "arguments": arguments
                    }
                }));
                ordinal += 1;
                counts.tool_calls += 1;
            }
            ItemKind::ToolResult {
                call_id,
                output,
                images,
                is_error,
            } => {
                let Some(resolved) = pending.get_mut(call_id) else {
                    unmatched_results += 1;
                    continue;
                };
                if *resolved {
                    unmatched_results += 1;
                    continue;
                }
                *resolved = true;
                if !images.is_empty() {
                    dropped_result_images += images.len() as u64;
                }
                if is_error == &Some(true) {
                    lost_errors += 1;
                }
                values.push(json!({
                    "timestamp": ts,
                    "ordinal": ordinal_value(ordinal),
                    "type": "response_item",
                    "payload": {
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": output
                    }
                }));
                ordinal += 1;
                counts.tool_results += 1;
            }
        }
    }
    for call_id in &pending_order {
        let Some(false) = pending.get(call_id) else {
            continue;
        };
        values.push(json!({
            "timestamp": format_rfc3339_millis(last_time),
            "ordinal": ordinal_value(ordinal),
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": call_id,
                "output": "No tool result was recorded in the source session."
            }
        }));
        ordinal += 1;
        counts.tool_results += 1;
        counts.synthesized_results += 1;
    }
    if dropped_result_images > 0 {
        warnings.push(format!(
            "dropped {dropped_result_images} image(s) from tool result(s) (Codex tool outputs are text-only)"
        ));
    }
    if lost_errors > 0 {
        warnings.push(format!(
            "{lost_errors} failed tool result(s) lost their error flag (Codex function_call_output has no is_error)"
        ));
    }
    if adjusted > 0 {
        warnings.push(format!(
            "adjusted {adjusted} out-of-order or missing timestamp(s) to keep the transcript monotonic"
        ));
    }
    if unmatched_results > 0 {
        warnings.push(format!(
            "dropped {unmatched_results} tool result(s) without a matching tool call"
        ));
    }
    if counts.synthesized_results > 0 {
        warnings.push(format!(
            "added {} placeholder tool result(s) for calls missing an output in the source",
            counts.synthesized_results
        ));
    }
    let lines = values
        .iter()
        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "{}".to_owned()))
        .collect();
    Built {
        lines,
        counts,
        warnings,
        unmatched_results,
        unsupported_tools: 0,
    }
}

/// Check generated Codex lines structurally and count what a reader will see.
pub fn check_transcript(
    session_id: &str,
    lines: &[String],
    expected: &ConversionCounts,
) -> CheckOutcome {
    let mut errors: Vec<String> = Vec::new();
    let mut roundtrip = RoundTrip::default();
    let mut seen_meta = false;
    let mut open: HashMap<String, bool> = HashMap::new();
    let mut last_time: Option<i64> = None;
    for (idx, line) in lines.iter().enumerate() {
        let n = idx + 1;
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            errors.push(format!("line {n}: invalid JSON"));
            continue;
        };
        let Some(obj) = v.as_object() else {
            errors.push(format!("line {n}: not a JSON object"));
            continue;
        };
        if let Some(ts) = obj.get("timestamp").and_then(Value::as_str) {
            match parse_rfc3339_millis(ts) {
                Some(ms) => {
                    if let Some(last) = last_time
                        && ms < last
                    {
                        errors.push(format!("line {n}: timestamp goes backwards"));
                    }
                    last_time = Some(ms);
                }
                None => errors.push(format!("line {n}: timestamp is not RFC 3339")),
            }
        } else {
            errors.push(format!("line {n}: missing timestamp"));
        }
        let Some(payload) = obj.get("payload").and_then(Value::as_object) else {
            errors.push(format!("line {n}: missing payload object"));
            continue;
        };
        match obj.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                if idx != 0 {
                    errors.push(format!("line {n}: session_meta must be first"));
                }
                seen_meta = true;
                let id = payload
                    .get("id")
                    .or_else(|| payload.get("session_id"))
                    .and_then(Value::as_str);
                if id != Some(session_id) {
                    errors.push(format!(
                        "line {n}: session_meta id does not match {session_id}"
                    ));
                }
                if !payload
                    .get("cwd")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c.starts_with('/'))
                {
                    errors.push(format!("line {n}: session_meta cwd must be absolute"));
                }
            }
            Some("turn_context") => {
                if payload
                    .get("cwd")
                    .and_then(Value::as_str)
                    .is_none_or(|c| !c.starts_with('/'))
                {
                    errors.push(format!("line {n}: turn_context cwd must be absolute"));
                }
                if payload.get("model").and_then(Value::as_str).is_none() {
                    errors.push(format!("line {n}: turn_context needs model"));
                }
            }
            Some("response_item") => {
                if !seen_meta {
                    errors.push(format!("line {n}: response_item before session_meta"));
                }
                let ptype = payload.get("type").and_then(Value::as_str).unwrap_or("");
                match ptype {
                    "message" => {
                        let role = payload.get("role").and_then(Value::as_str).unwrap_or("");
                        let content = payload.get("content").and_then(Value::as_array);
                        if content.is_none() {
                            errors.push(format!("line {n}: message has no content array"));
                        }
                        let text: String = content
                            .map(|blocks| {
                                blocks
                                    .iter()
                                    .filter_map(|b| b.as_object())
                                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                                    .collect::<Vec<_>>()
                                    .join("\n\n")
                            })
                            .unwrap_or_default();
                        match role {
                            "user" => {
                                if !text.trim().is_empty() {
                                    roundtrip.user_messages += 1;
                                }
                            }
                            "assistant" => {
                                if content.is_none_or(|b| b.is_empty()) {
                                    errors.push(format!("line {n}: empty assistant content"));
                                }
                                roundtrip.assistant_messages += 1;
                            }
                            other => {
                                errors.push(format!("line {n}: unexpected message role {other:?}"))
                            }
                        }
                    }
                    "function_call" | "custom_tool_call" => {
                        let id = payload.get("call_id").and_then(Value::as_str).unwrap_or("");
                        let name = payload.get("name").and_then(Value::as_str).unwrap_or("");
                        if id.is_empty() || name.is_empty() {
                            errors.push(format!("line {n}: tool call needs call_id and name"));
                        } else if open.insert(id.to_owned(), false).is_some() {
                            errors.push(format!("line {n}: duplicate call_id {id}"));
                        }
                        roundtrip.tool_calls += 1;
                    }
                    "function_call_output" | "custom_tool_call_output" => {
                        let id = payload.get("call_id").and_then(Value::as_str).unwrap_or("");
                        match open.get_mut(id) {
                            Some(resolved) if !*resolved => *resolved = true,
                            _ => errors.push(format!(
                                "line {n}: output references unknown or already resolved call_id {id:?}"
                            )),
                        }
                        roundtrip.tool_results += 1;
                    }
                    other => errors.push(format!(
                        "line {n}: unexpected response_item payload type {other:?}"
                    )),
                }
            }
            Some(other) => errors.push(format!("line {n}: unexpected record type {other:?}")),
            None => errors.push(format!("line {n}: missing type")),
        }
    }
    if !seen_meta {
        errors.push("transcript has no session_meta".into());
    }
    if let Some((id, _)) = open.iter().find(|(_, resolved)| !**resolved) {
        errors.push(format!("tool call {id} has no output"));
    }
    if roundtrip.user_messages != expected.user_messages {
        roundtrip.mismatches.push(format!(
            "user messages: generated {} but codex round-trip saw {}",
            expected.user_messages, roundtrip.user_messages
        ));
    }
    if roundtrip.assistant_messages != expected.assistant_messages {
        roundtrip.mismatches.push(format!(
            "assistant messages: generated {} but codex round-trip saw {}",
            expected.assistant_messages, roundtrip.assistant_messages
        ));
    }
    if roundtrip.tool_calls != expected.tool_calls {
        roundtrip.mismatches.push(format!(
            "tool calls: generated {} but codex round-trip saw {}",
            expected.tool_calls, roundtrip.tool_calls
        ));
    }
    if roundtrip.tool_results != expected.tool_results {
        roundtrip.mismatches.push(format!(
            "tool results: generated {} but codex round-trip saw {}",
            expected.tool_results, roundtrip.tool_results
        ));
    }
    roundtrip.parsed_events = roundtrip.user_messages
        + roundtrip.assistant_messages
        + roundtrip.tool_calls
        + roundtrip.tool_results;
    CheckOutcome { errors, roundtrip }
}

/// Target path for a Codex rollout under an inferred destination layout.
pub fn target_path(
    layout: &crate::schema::LayoutInfo,
    cwd: &str,
    session_id: &str,
    start_ms: i64,
) -> PathBuf {
    let _ = cwd;
    let iso = format_rfc3339_millis(start_ms);
    let stamp = iso.get(..19).unwrap_or(&iso).replace([':', '.'], "-");
    let filename = format!("rollout-{stamp}-{session_id}.jsonl");
    match layout.nesting {
        crate::schema::Nesting::Dated => {
            let y = iso.get(0..4).unwrap_or("1970");
            let m = iso.get(5..7).unwrap_or("01");
            let d = iso.get(8..10).unwrap_or("01");
            layout.root.join(y).join(m).join(d).join(filename)
        }
        _ => layout.root.join(filename),
    }
}
