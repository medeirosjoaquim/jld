//! Claude Code target format (`$CLAUDE_CONFIG_DIR/projects/<cwd-slug>/<session-uuid>.jsonl`).
//!
//! The format is checked before writing, in two ways:
//!
//! 1. **Profile probe** — recent local Claude Code transcripts are sampled for the
//!    `version` string and entry shapes, so the rewritten session uses the same version as
//!    the Claude Code install on this machine (falling back to a built-in schema when there
//!    are no local sessions).
//! 2. **Transcript check** — every generated line is validated against the Claude Code
//!    entry schema (UUID chain via `parentUuid`, `sessionId`, RFC 3339 timestamps, `cwd`,
//!    user/assistant message blocks, matched `tool_use`/`tool_result` pairs) and re-read
//!    through the `jld-sessions` Claude Code preset to confirm the visible conversation and
//!    tool calls round-trip.
//!
//! Generated entries follow the shape of real Claude Code transcripts: a linear parent
//! chain, string content for plain user prompts, block arrays for images/tool results,
//! assistant messages with `message.id`/`model`/`usage`, and an `ai-title` bookkeeping line
//! carrying the source session title when one is known.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use jld_core::datetime::{format_rfc3339_millis, parse_rfc3339_millis};
use jld_sessions::{CLAUDE_CODE, LineOutcome};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::ir::{Built, CheckOutcome, ImageData, Item, ItemKind, SourceStats, Transcript};
use crate::util;
use crate::{ConversionCounts, ConvertError, RoundTrip, SessionInfo};

/// Version used when no local Claude Code transcript can be sampled.
pub const DEFAULT_CLAUDE_VERSION: &str = "2.1.0";

/// What the target-format probe learned from local Claude Code sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub version: String,
    /// `local-sessions` or `builtin`.
    pub source: String,
    pub sampled_sessions: usize,
    pub sampled_entries: usize,
}

/// Options for rewriting one transcript as a Claude Code session.
#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub session_id: String,
    pub cwd: String,
    pub version: String,
    pub title: Option<String>,
    pub now_ms: i64,
}

fn collect_session_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let Ok(ty) = entry.file_type() else { continue };
        if ty.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ty.is_dir() {
            collect_session_files(&p, out);
        } else if ty.is_file() && p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
            out.push(p);
        }
    }
}

fn mtime_ms(path: &Path) -> i64 {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Sample recent local Claude Code sessions in `dir` (recursively) for the installed
/// transcript version and entry shapes.
pub fn probe_dir(dir: &Path) -> Profile {
    let mut versions: HashMap<String, usize> = HashMap::new();
    let mut sampled_sessions = 0usize;
    let mut sampled_entries = 0usize;
    let mut files = Vec::new();
    collect_session_files(dir, &mut files);
    files.sort_by(|a, b| mtime_ms(b).cmp(&mtime_ms(a)).then_with(|| a.cmp(b)));
    files.truncate(30);
    for path in files {
        let Ok(mut f) = fs::File::open(&path) else {
            continue;
        };
        const LIMIT: usize = 512 * 1024;
        let mut bytes = Vec::new();
        if f.by_ref()
            .take(LIMIT as u64)
            .read_to_end(&mut bytes)
            .is_err()
        {
            continue;
        }
        let truncated = bytes.len() == LIMIT;
        let mut chunks: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
        if truncated {
            chunks.pop();
        }
        let mut any = false;
        for line in chunks {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            let Some(obj) = v.as_object() else { continue };
            any = true;
            sampled_entries += 1;
            if let Some(ver) = obj.get("version").and_then(Value::as_str)
                && !ver.is_empty()
            {
                *versions.entry(ver.to_owned()).or_insert(0) += 1;
            }
        }
        if any {
            sampled_sessions += 1;
        }
    }
    let detected = versions
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
        .map(|(v, _)| v);
    match detected {
        Some(version) => Profile {
            version,
            source: "local-sessions".to_owned(),
            sampled_sessions,
            sampled_entries,
        },
        None => Profile {
            version: DEFAULT_CLAUDE_VERSION.to_owned(),
            source: "builtin".to_owned(),
            sampled_sessions,
            sampled_entries,
        },
    }
}

/// Compatibility wrapper: sample `<base>/projects`.
pub fn probe_profile(claude_dir: Option<&Path>) -> Profile {
    match claude_dir {
        Some(base) => probe_dir(&base.join("projects")),
        None => Profile {
            version: DEFAULT_CLAUDE_VERSION.to_owned(),
            source: "builtin".to_owned(),
            sampled_sessions: 0,
            sampled_entries: 0,
        },
    }
}

fn new_uuid() -> String {
    Uuid::new_v4().to_string()
}

fn new_message_id() -> String {
    format!("msg_{}", Uuid::new_v4().simple())
}

fn new_tool_use_id() -> String {
    format!("toolu_{}", Uuid::new_v4().simple())
}

fn user_entry(
    parent: Option<&str>,
    content: Value,
    prompt_id: Option<&str>,
    source_tool: Option<&str>,
    uuid: &str,
    timestamp: &str,
    opts: &BuildOptions,
) -> Value {
    let mut map = Map::new();
    map.insert(
        "parentUuid".into(),
        parent.map(|p| json!(p)).unwrap_or(Value::Null),
    );
    map.insert("isSidechain".into(), json!(false));
    if let Some(p) = prompt_id {
        map.insert("promptId".into(), json!(p));
    }
    map.insert("type".into(), json!("user"));
    map.insert(
        "message".into(),
        json!({ "role": "user", "content": content }),
    );
    map.insert("uuid".into(), json!(uuid));
    map.insert("timestamp".into(), json!(timestamp));
    map.insert("cwd".into(), json!(opts.cwd));
    map.insert("sessionId".into(), json!(opts.session_id));
    map.insert("version".into(), json!(opts.version));
    map.insert("gitBranch".into(), json!("HEAD"));
    map.insert("userType".into(), json!("external"));
    map.insert("entrypoint".into(), json!("cli"));
    if let Some(s) = source_tool {
        map.insert("sourceToolAssistantUUID".into(), json!(s));
    }
    Value::Object(map)
}

#[allow(clippy::too_many_arguments)]
fn assistant_entry(
    parent: Option<&str>,
    content: Vec<Value>,
    stop_reason: &str,
    message_id: &str,
    model: &str,
    uuid: &str,
    timestamp: &str,
    opts: &BuildOptions,
) -> Value {
    let mut msg = Map::new();
    msg.insert("model".into(), json!(model));
    msg.insert("id".into(), json!(message_id));
    msg.insert("type".into(), json!("message"));
    msg.insert("role".into(), json!("assistant"));
    msg.insert("content".into(), Value::Array(content));
    msg.insert("stop_reason".into(), json!(stop_reason));
    msg.insert("stop_sequence".into(), Value::Null);
    msg.insert(
        "usage".into(),
        json!({
            "input_tokens": 0,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "output_tokens": 0,
            "service_tier": "standard",
            "cache_creation": {
                "ephemeral_1h_input_tokens": 0,
                "ephemeral_5m_input_tokens": 0
            }
        }),
    );
    let mut map = Map::new();
    map.insert(
        "parentUuid".into(),
        parent.map(|p| json!(p)).unwrap_or(Value::Null),
    );
    map.insert("isSidechain".into(), json!(false));
    map.insert("type".into(), json!("assistant"));
    map.insert("message".into(), Value::Object(msg));
    map.insert("uuid".into(), json!(uuid));
    map.insert("timestamp".into(), json!(timestamp));
    map.insert("cwd".into(), json!(opts.cwd));
    map.insert("sessionId".into(), json!(opts.session_id));
    map.insert("version".into(), json!(opts.version));
    map.insert("gitBranch".into(), json!("HEAD"));
    map.insert("userType".into(), json!("external"));
    map.insert("entrypoint".into(), json!("cli"));
    Value::Object(map)
}

fn map_tool_to_claude(name: &str, input: &Value) -> (String, Value) {
    let obj = input.as_object();
    match name {
        "bash" => {
            let mut out = Map::new();
            if let Some(cmd) = obj.and_then(|o| o.get("command")).and_then(Value::as_str) {
                out.insert("command".into(), json!(cmd));
            } else {
                out.insert("command".into(), json!(input.to_string()));
            }
            ("Bash".into(), Value::Object(out))
        }
        "read" => {
            let mut out = Map::new();
            if let Some(p) = obj.and_then(|o| o.get("path")).and_then(Value::as_str) {
                out.insert("file_path".into(), json!(p));
            }
            for k in ["offset", "limit"] {
                if let Some(v) = obj.and_then(|o| o.get(k)) {
                    out.insert(k.into(), v.clone());
                }
            }
            ("Read".into(), Value::Object(out))
        }
        "edit" => {
            let mut out = Map::new();
            if let Some(p) = obj.and_then(|o| o.get("path")).and_then(Value::as_str) {
                out.insert("file_path".into(), json!(p));
            }
            let edits = obj.and_then(|o| o.get("edits")).and_then(Value::as_array);
            if let Some(edits) = edits
                && edits.len() == 1
                && let Some(e) = edits[0].as_object()
                && let (Some(old), Some(new)) = (
                    e.get("oldText").and_then(Value::as_str),
                    e.get("newText").and_then(Value::as_str),
                )
            {
                out.insert("old_string".into(), json!(old));
                out.insert("new_string".into(), json!(new));
                ("Edit".into(), Value::Object(out))
            } else {
                (name.to_owned(), input.clone())
            }
        }
        "write" => {
            let mut out = Map::new();
            if let Some(p) = obj.and_then(|o| o.get("path")).and_then(Value::as_str) {
                out.insert("file_path".into(), json!(p));
            }
            if let Some(c) = obj.and_then(|o| o.get("content")) {
                out.insert("content".into(), c.clone());
            }
            ("Write".into(), Value::Object(out))
        }
        _ => (name.to_owned(), input.clone()),
    }
}

struct PendingCall {
    tool_use_id: String,
    assistant_uuid: String,
    resolved: bool,
}

/// Rewrite a parsed Codex session as Claude Code transcript entries.
pub fn build(session: &Transcript, opts: &BuildOptions) -> Built {
    let mut values: Vec<Value> = Vec::new();
    let mut counts = ConversionCounts::default();
    let mut warnings: Vec<String> = Vec::new();
    let mut unmatched_results = 0u64;

    if let Some(title) = opts.title.as_deref()
        && !title.trim().is_empty()
    {
        values.push(json!({
            "type": "ai-title",
            "aiTitle": title,
            "sessionId": opts.session_id
        }));
    }

    let mut prev_uuid: Option<String> = None;
    let mut last_time = session.created_ms.unwrap_or(opts.now_ms);
    let mut adjusted_times = 0u64;
    let mut pending: HashMap<String, PendingCall> = HashMap::new();
    let mut pending_order: Vec<String> = Vec::new();

    let fallback_model = session
        .info
        .model
        .clone()
        .unwrap_or_else(|| "claude-code-import".to_owned());
    let default_model = "claude-code-import";

    for item in &session.items {
        let mut t = item.time_ms.unwrap_or(last_time);
        if t < last_time {
            t = last_time;
            adjusted_times += 1;
        }
        last_time = t;
        let ts = format_rfc3339_millis(t);
        let uuid = new_uuid();
        let parent = prev_uuid.clone();
        let model = item
            .model
            .clone()
            .or_else(|| session.info.model.clone())
            .unwrap_or_else(|| fallback_model.clone());
        let model = if model.trim().is_empty() {
            default_model.to_owned()
        } else {
            model
        };
        match &item.kind {
            ItemKind::User { text, images } => {
                let content = if images.is_empty() {
                    Value::String(text.clone().unwrap_or_default())
                } else {
                    let mut blocks = Vec::new();
                    if let Some(t) = text.as_deref()
                        && !t.trim().is_empty()
                    {
                        blocks.push(json!({ "type": "text", "text": t }));
                    }
                    for img in images {
                        blocks.push(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": img.media_type,
                                "data": img.data
                            }
                        }));
                    }
                    counts.images += images.len() as u64;
                    Value::Array(blocks)
                };
                if text.as_deref().is_some_and(|t| !t.trim().is_empty()) {
                    counts.user_messages += 1;
                }
                let prompt_id = new_uuid();
                let entry = user_entry(
                    parent.as_deref(),
                    content,
                    Some(&prompt_id),
                    None,
                    &uuid,
                    &ts,
                    opts,
                );
                values.push(entry);
            }
            ItemKind::Assistant { text } => {
                let entry = assistant_entry(
                    parent.as_deref(),
                    vec![json!({ "type": "text", "text": text })],
                    "end_turn",
                    &new_message_id(),
                    &model,
                    &uuid,
                    &ts,
                    opts,
                );
                values.push(entry);
                counts.assistant_messages += 1;
            }
            ItemKind::ToolCall {
                call_id,
                name,
                input,
            } => {
                let tool_use_id = new_tool_use_id();
                let (name, input) = map_tool_to_claude(name, input);
                let entry = assistant_entry(
                    parent.as_deref(),
                    vec![json!({
                        "type": "tool_use",
                        "id": tool_use_id,
                        "name": name,
                        "input": input
                    })],
                    "tool_use",
                    &new_message_id(),
                    &model,
                    &uuid,
                    &ts,
                    opts,
                );
                values.push(entry);
                counts.tool_calls += 1;
                if pending.contains_key(call_id) {
                    warnings.push(format!("duplicate tool call id {call_id:?} in source"));
                } else {
                    pending_order.push(call_id.clone());
                }
                pending.insert(
                    call_id.clone(),
                    PendingCall {
                        tool_use_id,
                        assistant_uuid: uuid.clone(),
                        resolved: false,
                    },
                );
            }
            ItemKind::ToolResult {
                call_id,
                output,
                images,
                is_error,
            } => {
                let emit = if let Some(p) = pending.get_mut(call_id)
                    && !p.resolved
                {
                    Some((p.tool_use_id.clone(), p.assistant_uuid.clone()))
                } else {
                    None
                };
                if let Some((tool_use_id, assistant_uuid)) = emit {
                    if let Some(p) = pending.get_mut(call_id) {
                        p.resolved = true;
                    }
                    let result_content = if images.is_empty() {
                        json!(output)
                    } else {
                        let mut blocks = Vec::new();
                        if !output.trim().is_empty() {
                            blocks.push(json!({ "type": "text", "text": output }));
                        }
                        for img in images {
                            blocks.push(json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": img.media_type,
                                    "data": img.data
                                }
                            }));
                            counts.images += 1;
                        }
                        Value::Array(blocks)
                    };
                    let content = json!([{
                        "type": "tool_result",
                        "tool_use_id": tool_use_id,
                        "content": result_content,
                        "is_error": is_error.unwrap_or(false)
                    }]);
                    let result_uuid = new_uuid();
                    let entry = user_entry(
                        parent.as_deref(),
                        content,
                        None,
                        Some(&assistant_uuid),
                        &result_uuid,
                        &ts,
                        opts,
                    );
                    values.push(entry);
                    prev_uuid = Some(result_uuid);
                    counts.tool_results += 1;
                    continue;
                } else {
                    unmatched_results += 1;
                    continue;
                }
            }
        }
        prev_uuid = Some(uuid);
    }

    // Every tool_use must be followed by a tool_result for a resumable Claude Code transcript.
    for call_id in &pending_order {
        let Some(p) = pending.get(call_id) else {
            continue;
        };
        if p.resolved {
            continue;
        }
        let t = last_time;
        let ts = format_rfc3339_millis(t);
        let uuid = new_uuid();
        let content = json!([{
            "type": "tool_result",
            "tool_use_id": p.tool_use_id,
            "content": "No tool result was recorded in the source session.",
            "is_error": false
        }]);
        let entry = user_entry(
            prev_uuid.as_deref(),
            content,
            None,
            Some(&p.assistant_uuid),
            &uuid,
            &ts,
            opts,
        );
        values.push(entry);
        prev_uuid = Some(uuid);
        counts.tool_results += 1;
        counts.synthesized_results += 1;
    }

    if adjusted_times > 0 {
        warnings.push(format!(
            "adjusted {adjusted_times} out-of-order or missing timestamp(s) to keep the transcript monotonic"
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

fn image_from_claude_block(
    source: Option<&Value>,
    stats: &mut SourceStats,
    include: bool,
) -> Option<ImageData> {
    let s = source?.as_object()?;
    if s.get("type").and_then(Value::as_str) != Some("base64") {
        stats.dropped_images += 1;
        return None;
    }
    let media = s
        .get("media_type")
        .and_then(Value::as_str)
        .unwrap_or("image/png");
    let data = s.get("data").and_then(Value::as_str).unwrap_or("");
    if data.is_empty() {
        stats.dropped_images += 1;
        return None;
    }
    if include {
        Some(ImageData {
            media_type: media.to_owned(),
            data: data.to_owned(),
        })
    } else {
        Some(ImageData {
            media_type: media.to_owned(),
            data: String::new(),
        })
    }
}

fn extract_result_content(
    content: Option<&Value>,
    stats: &mut SourceStats,
    include: bool,
) -> (String, Vec<ImageData>) {
    match content {
        Some(Value::String(s)) => (s.clone(), Vec::new()),
        Some(Value::Array(blocks)) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for b in blocks {
                let Some(o) = b.as_object() else { continue };
                match o.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(t) = o.get("text").and_then(Value::as_str) {
                            texts.push(t.to_owned());
                        }
                    }
                    Some("image") => {
                        if let Some(img) = image_from_claude_block(o.get("source"), stats, include)
                        {
                            images.push(img);
                        }
                    }
                    _ => stats.unsupported_content += 1,
                }
            }
            (texts.join("\n\n"), images)
        }
        _ => (String::new(), Vec::new()),
    }
}

/// Lightweight scan used for listing/searching Claude Code sessions.
pub fn scan_session(path: &Path) -> Result<(SessionInfo, String, String), ConvertError> {
    let transcript = read_session(path, false)?;
    let mut user_text = String::new();
    let mut assistant_text = String::new();
    for item in &transcript.items {
        match &item.kind {
            ItemKind::User { text, .. } => {
                if let Some(t) = text {
                    if !user_text.is_empty() {
                        user_text.push('\n');
                    }
                    user_text.push_str(t);
                }
            }
            ItemKind::Assistant { text } => {
                if !assistant_text.is_empty() {
                    assistant_text.push('\n');
                }
                assistant_text.push_str(text);
            }
            ItemKind::ToolCall { name, .. } => {
                if !assistant_text.is_empty() {
                    assistant_text.push('\n');
                }
                assistant_text.push_str(name);
            }
            ItemKind::ToolResult { .. } => {}
        }
    }
    Ok((transcript.info, user_text, assistant_text))
}

/// Full-fidelity Claude Code reader. Follows the active branch through `parentUuid`.
pub fn read_session(path: &Path, include_images: bool) -> Result<Transcript, ConvertError> {
    let mut stats = SourceStats::default();
    let mut raw: Vec<Map<String, Value>> = Vec::new();
    util::for_each_line(path, |_, obj| match obj {
        Some(o) => raw.push(o),
        None => stats.malformed_lines += 1,
    })?;
    if raw.is_empty() {
        return Err(ConvertError::Format(format!(
            "{} is empty or not a Claude Code session",
            path.display()
        )));
    }

    // Metadata recorded in bookkeeping lines and entries.
    let mut title: Option<String> = None;
    let mut session_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut model: Option<String> = None;
    let mut started_at: Option<String> = None;
    let mut created_ms: Option<i64> = None;

    let is_conv = |o: &Map<String, Value>| {
        let ty = o.get("type").and_then(Value::as_str).unwrap_or("");
        matches!(ty, "user" | "assistant")
            && o.get("message").and_then(Value::as_object).is_some()
            && o.get("isSidechain") != Some(&Value::Bool(true))
            && o.get("isMeta") != Some(&Value::Bool(true))
    };

    for obj in &raw {
        let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if ty == "ai-title" && title.is_none() {
            title = obj
                .get("aiTitle")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned);
        }
        if let Some(sid) = obj.get("sessionId").and_then(Value::as_str) {
            session_id.get_or_insert_with(|| sid.to_owned());
        }
        if let Some(c) = obj.get("cwd").and_then(Value::as_str)
            && let Some(clean) = jld_sessions::clean_path(c)
        {
            cwd = Some(clean);
        }
        if let Some(m) = obj
            .get("message")
            .and_then(Value::as_object)
            .and_then(|m| m.get("model"))
            .and_then(Value::as_str)
        {
            model = Some(m.to_owned());
        }
        if is_conv(obj)
            && started_at.is_none()
            && let Some(ts) = obj.get("timestamp").and_then(Value::as_str)
        {
            started_at = Some(ts.to_owned());
            created_ms = parse_rfc3339_millis(ts);
        }
    }
    if !raw.iter().any(&is_conv) {
        return Err(ConvertError::Format(format!(
            "{} contains no convertible Claude Code conversation entries",
            path.display()
        )));
    }

    // Follow parentUuid links through every entry (including attachment/system bookkeeping
    // entries that sit on the chain), then keep only the conversation entries on that branch.
    let all_have_uuid = raw
        .iter()
        .all(|o| o.get("uuid").and_then(Value::as_str).is_some());
    let mut selected: Vec<usize> = Vec::new();
    if all_have_uuid {
        let mut by_id: HashMap<String, usize> = HashMap::new();
        for (i, obj) in raw.iter().enumerate() {
            if let Some(u) = obj.get("uuid").and_then(Value::as_str) {
                by_id.insert(u.to_owned(), i);
            }
        }
        if let Some(leaf) = raw.iter().rposition(&is_conv) {
            let mut chain = Vec::new();
            let mut cur = Some(leaf);
            let mut seen = HashSet::new();
            while let Some(i) = cur {
                if !seen.insert(i) {
                    break;
                }
                chain.push(i);
                cur = raw[i]
                    .get("parentUuid")
                    .and_then(Value::as_str)
                    .and_then(|p| by_id.get(p).copied());
            }
            chain.reverse();
            selected = chain.into_iter().filter(|&i| is_conv(&raw[i])).collect();
        }
    }
    if selected.is_empty() {
        selected = raw
            .iter()
            .enumerate()
            .filter(|(_, o)| is_conv(o))
            .map(|(i, _)| i)
            .collect();
    }
    stats.bookkeeping = (raw.len().saturating_sub(selected.len())) as u64;

    let mut items: Vec<Item> = Vec::new();
    let mut first_user: Option<String> = None;
    for i in selected {
        let obj = &raw[i];
        let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(msg) = obj.get("message").and_then(Value::as_object) else {
            continue;
        };
        let t = obj
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_millis);
        let item_model = msg.get("model").and_then(Value::as_str).map(str::to_owned);
        match msg.get("content") {
            Some(Value::String(s)) => {
                if !s.trim().is_empty() {
                    if ty == "user" {
                        if first_user.is_none() {
                            first_user = Some(util::truncate_title(s, 80));
                        }
                        items.push(Item {
                            time_ms: t,
                            model: None,
                            provider: None,
                            kind: ItemKind::User {
                                text: Some(s.clone()),
                                images: Vec::new(),
                            },
                        });
                    } else {
                        items.push(Item {
                            time_ms: t,
                            model: item_model,
                            provider: None,
                            kind: ItemKind::Assistant { text: s.clone() },
                        });
                    }
                }
            }
            Some(Value::Array(blocks)) => {
                if ty == "user" {
                    let mut texts: Vec<String> = Vec::new();
                    let mut images: Vec<ImageData> = Vec::new();
                    let flush = |texts: &mut Vec<String>,
                                 images: &mut Vec<ImageData>,
                                 items: &mut Vec<Item>,
                                 first_user: &mut Option<String>| {
                        let joined: Vec<String> =
                            texts.drain(..).filter(|x| !x.trim().is_empty()).collect();
                        let text = (!joined.is_empty()).then(|| joined.join("\n\n"));
                        let imgs = std::mem::take(images);
                        if text.is_none() && imgs.is_empty() {
                            return;
                        }
                        if let Some(x) = text.as_deref()
                            && first_user.is_none()
                        {
                            *first_user = Some(util::truncate_title(x, 80));
                        }
                        items.push(Item {
                            time_ms: t,
                            model: None,
                            provider: None,
                            kind: ItemKind::User { text, images: imgs },
                        });
                    };
                    for b in blocks {
                        let Some(bo) = b.as_object() else {
                            stats.unsupported_content += 1;
                            continue;
                        };
                        match bo.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(x) = bo.get("text").and_then(Value::as_str) {
                                    texts.push(x.to_owned());
                                }
                            }
                            Some("image") => {
                                if let Some(img) = image_from_claude_block(
                                    bo.get("source"),
                                    &mut stats,
                                    include_images,
                                ) {
                                    images.push(img);
                                }
                            }
                            Some("tool_result") => {
                                flush(&mut texts, &mut images, &mut items, &mut first_user);
                                let call_id = bo
                                    .get("tool_use_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned();
                                let (output, imgs) = extract_result_content(
                                    bo.get("content"),
                                    &mut stats,
                                    include_images,
                                );
                                let is_error = bo.get("is_error").and_then(Value::as_bool);
                                items.push(Item {
                                    time_ms: t,
                                    model: None,
                                    provider: None,
                                    kind: ItemKind::ToolResult {
                                        call_id,
                                        output,
                                        images: imgs,
                                        is_error,
                                    },
                                });
                            }
                            Some("thinking") => stats.reasoning += 1,
                            Some("document") => stats.unsupported_content += 1,
                            _ => stats.unsupported_content += 1,
                        }
                    }
                    flush(&mut texts, &mut images, &mut items, &mut first_user);
                } else {
                    let mut texts: Vec<String> = Vec::new();
                    let flush = |texts: &mut Vec<String>,
                                 items: &mut Vec<Item>,
                                 item_model: &Option<String>| {
                        let joined: Vec<String> =
                            texts.drain(..).filter(|x| !x.trim().is_empty()).collect();
                        if !joined.is_empty() {
                            items.push(Item {
                                time_ms: t,
                                model: item_model.clone(),
                                provider: None,
                                kind: ItemKind::Assistant {
                                    text: joined.join("\n\n"),
                                },
                            });
                        }
                    };
                    for b in blocks {
                        let Some(bo) = b.as_object() else {
                            stats.unsupported_content += 1;
                            continue;
                        };
                        match bo.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(x) = bo.get("text").and_then(Value::as_str) {
                                    texts.push(x.to_owned());
                                }
                            }
                            Some("thinking") | Some("redacted_thinking") => {
                                stats.reasoning += 1;
                            }
                            Some("tool_use") => {
                                flush(&mut texts, &mut items, &item_model);
                                let call_id = bo
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| format!("call_{}", Uuid::new_v4().simple()));
                                let name = bo
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool")
                                    .to_owned();
                                let input = match bo.get("input") {
                                    Some(v @ Value::Object(_)) => v.clone(),
                                    Some(Value::Null) | None => json!({}),
                                    Some(v) => json!({ "input": v }),
                                };
                                items.push(Item {
                                    time_ms: t,
                                    model: item_model.clone(),
                                    provider: None,
                                    kind: ItemKind::ToolCall {
                                        call_id,
                                        name,
                                        input,
                                    },
                                });
                            }
                            Some("image") => stats.dropped_images += 1,
                            _ => stats.unsupported_content += 1,
                        }
                    }
                    flush(&mut texts, &mut items, &item_model);
                }
            }
            _ => stats.unsupported_content += 1,
        }
    }
    if items.is_empty() {
        return Err(ConvertError::Format(format!(
            "{} contains no convertible Claude Code conversation entries",
            path.display()
        )));
    }
    let last_activity_at = items
        .iter()
        .filter_map(|i| i.time_ms)
        .max()
        .map(format_rfc3339_millis);
    let info = SessionInfo {
        format: CLAUDE_CODE.to_owned(),
        id: session_id.unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("session")
                .to_owned()
        }),
        title: title.or_else(|| first_user.clone()),
        cwd,
        model,
        provider: None,
        search_text: None,
        path: path.to_path_buf(),
        started_at: started_at.or_else(|| created_ms.map(format_rfc3339_millis)),
        updated_at: util::mtime_ms(path).map(format_rfc3339_millis),
        last_activity_at,
        updated_ms: util::mtime_ms(path),
    };
    Ok(Transcript {
        info,
        created_ms: created_ms.or_else(|| items.first().and_then(|i| i.time_ms)),
        items,
        stats,
    })
}

/// Validate generated lines against the Claude Code schema and re-read them with the
/// Claude Code preset to confirm a clean round-trip.
pub fn check_transcript(
    session_id: &str,
    lines: &[String],
    profile: &Profile,
    expected: &ConversionCounts,
) -> CheckOutcome {
    let mut errors: Vec<String> = Vec::new();
    let mut seen_uuids: HashSet<String> = HashSet::new();
    let mut seen_tool_ids: HashSet<String> = HashSet::new();
    let mut open_tool_uses: HashMap<String, String> = HashMap::new();
    let mut prev_uuid: Option<String> = None;
    let mut last_time: Option<i64> = None;
    let mut conversational = 0usize;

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
        let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if ty == "ai-title" {
            if obj.get("sessionId").and_then(Value::as_str) != Some(session_id) {
                errors.push(format!("line {n}: ai-title has wrong sessionId"));
            }
            if !obj
                .get("aiTitle")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            {
                errors.push(format!("line {n}: ai-title is empty"));
            }
            continue;
        }
        if !matches!(ty, "user" | "assistant") {
            errors.push(format!("line {n}: unexpected entry type {ty:?}"));
            continue;
        }
        conversational += 1;

        let uuid = obj.get("uuid").and_then(Value::as_str).unwrap_or("");
        let uuid_ok = Uuid::parse_str(uuid).is_ok();
        if !uuid_ok {
            errors.push(format!("line {n}: uuid is missing or not a UUID"));
        } else if !seen_uuids.insert(uuid.to_owned()) {
            errors.push(format!("line {n}: duplicate uuid {uuid}"));
        }

        if !obj.contains_key("parentUuid") {
            errors.push(format!("line {n}: missing parentUuid"));
        } else {
            let parent = obj.get("parentUuid").and_then(Value::as_str);
            match (prev_uuid.as_deref(), parent) {
                (None, None) => {}
                (None, Some(p)) => {
                    errors.push(format!(
                        "line {n}: first entry has parentUuid {p}, expected null"
                    ));
                }
                (Some(prev), Some(p)) if prev == p => {}
                (Some(_), None) => {
                    errors.push(format!("line {n}: entry breaks the parent chain (null)"));
                }
                (Some(_), Some(p)) => {
                    errors.push(format!(
                        "line {n}: parentUuid {p} is not the previous entry"
                    ));
                }
            }
        }

        if obj.get("isSidechain") != Some(&Value::Bool(false)) {
            errors.push(format!("line {n}: isSidechain must be false"));
        }

        match obj.get("timestamp").and_then(Value::as_str) {
            Some(ts) => match parse_rfc3339_millis(ts) {
                Some(ms) => {
                    if let Some(last) = last_time
                        && ms < last
                    {
                        errors.push(format!("line {n}: timestamp goes backwards"));
                    }
                    last_time = Some(ms);
                }
                None => errors.push(format!("line {n}: timestamp {ts:?} is not RFC 3339")),
            },
            None => errors.push(format!("line {n}: missing timestamp")),
        }

        if !obj
            .get("cwd")
            .and_then(Value::as_str)
            .is_some_and(|c| c.starts_with('/'))
        {
            errors.push(format!("line {n}: cwd must be an absolute path"));
        }
        if obj.get("sessionId").and_then(Value::as_str) != Some(session_id) {
            errors.push(format!("line {n}: sessionId does not match {session_id}"));
        }
        match obj.get("version").and_then(Value::as_str) {
            Some(ver) if ver == profile.version => {}
            Some(ver) => errors.push(format!(
                "line {n}: version {ver:?} does not match checked profile {:?}",
                profile.version
            )),
            None => errors.push(format!("line {n}: missing version")),
        }

        let Some(msg) = obj.get("message").and_then(Value::as_object) else {
            errors.push(format!("line {n}: missing message object"));
            if uuid_ok {
                prev_uuid = Some(uuid.to_owned());
            }
            continue;
        };
        if msg.get("role").and_then(Value::as_str) != Some(ty) {
            errors.push(format!("line {n}: message.role does not match type {ty}"));
        }

        if ty == "user" {
            match msg.get("content") {
                Some(Value::String(_)) => {}
                Some(Value::Array(blocks)) => {
                    if blocks.is_empty() {
                        errors.push(format!("line {n}: empty content array"));
                    }
                    for block in blocks {
                        let Some(b) = block.as_object() else {
                            errors.push(format!("line {n}: content block is not an object"));
                            continue;
                        };
                        match b.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if !b.get("text").and_then(Value::as_str).is_some() {
                                    errors.push(format!("line {n}: text block without text"));
                                }
                            }
                            Some("tool_result") => {
                                let id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
                                match open_tool_uses.remove(id) {
                                    Some(assistant_uuid) => {
                                        if let Some(st) = obj
                                            .get("sourceToolAssistantUUID")
                                            .and_then(Value::as_str)
                                            && st != assistant_uuid
                                        {
                                            errors.push(format!(
                                                "line {n}: sourceToolAssistantUUID does not match the tool_use entry"
                                            ));
                                        }
                                    }
                                    None => errors.push(format!(
                                        "line {n}: tool_result references unknown or already resolved tool_use_id {id:?}"
                                    )),
                                }
                                if !matches!(
                                    b.get("content"),
                                    Some(Value::String(_)) | Some(Value::Array(_))
                                ) {
                                    errors
                                        .push(format!("line {n}: tool_result content is missing"));
                                }
                                if !matches!(b.get("is_error"), Some(Value::Bool(_))) {
                                    errors.push(format!(
                                        "line {n}: tool_result is_error must be boolean"
                                    ));
                                }
                            }
                            Some("image") => {
                                let ok =
                                    b.get("source").and_then(Value::as_object).is_some_and(|s| {
                                        s.get("type").and_then(Value::as_str) == Some("base64")
                                            && s.get("media_type")
                                                .and_then(Value::as_str)
                                                .is_some_and(|m| m.starts_with("image/"))
                                            && s.get("data")
                                                .and_then(Value::as_str)
                                                .is_some_and(|d| !d.is_empty())
                                    });
                                if !ok {
                                    errors.push(format!("line {n}: malformed image block"));
                                }
                            }
                            other => errors
                                .push(format!("line {n}: unexpected user content block {other:?}")),
                        }
                    }
                }
                _ => errors.push(format!("line {n}: user content must be a string or array")),
            }
        } else {
            let model_ok = msg
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|m| !m.trim().is_empty());
            if !model_ok {
                errors.push(format!("line {n}: assistant message has no model"));
            }
            if !msg
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|m| !m.trim().is_empty())
            {
                errors.push(format!("line {n}: assistant message has no id"));
            }
            match msg.get("content") {
                Some(Value::Array(blocks)) => {
                    if blocks.is_empty() {
                        errors.push(format!("line {n}: empty assistant content"));
                    }
                    for block in blocks {
                        let Some(b) = block.as_object() else {
                            errors.push(format!("line {n}: assistant block is not an object"));
                            continue;
                        };
                        match b.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if b.get("text").and_then(Value::as_str).is_none() {
                                    errors.push(format!("line {n}: text block without text"));
                                }
                            }
                            Some("tool_use") => {
                                let id = b.get("id").and_then(Value::as_str).unwrap_or("");
                                let name = b.get("name").and_then(Value::as_str).unwrap_or("");
                                if id.is_empty() || name.is_empty() {
                                    errors.push(format!("line {n}: tool_use needs id and name"));
                                } else {
                                    let new_id = seen_tool_ids.insert(id.to_owned());
                                    let previous =
                                        open_tool_uses.insert(id.to_owned(), uuid.to_owned());
                                    if !new_id || previous.is_some() {
                                        errors
                                            .push(format!("line {n}: duplicate tool_use id {id}"));
                                    }
                                }
                                if !b.get("input").is_some_and(Value::is_object) {
                                    errors.push(format!(
                                        "line {n}: tool_use input must be an object"
                                    ));
                                }
                            }
                            other => errors.push(format!(
                                "line {n}: unexpected assistant content block {other:?}"
                            )),
                        }
                    }
                }
                _ => errors.push(format!("line {n}: assistant content must be an array")),
            }
        }

        if uuid_ok {
            prev_uuid = Some(uuid.to_owned());
        }
    }

    if conversational == 0 {
        errors.push("transcript has no user or assistant entries".into());
    }
    if !open_tool_uses.is_empty() {
        let mut ids: Vec<&String> = open_tool_uses.keys().collect();
        ids.sort();
        errors.push(format!(
            "{} tool call(s) have no tool_result: {}",
            ids.len(),
            ids.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let mut roundtrip = RoundTrip::default();
    let mut normalizer =
        jld_sessions::normalizer(CLAUDE_CODE, "target", "session.jsonl", session_id, true)
            .expect("Claude Code preset exists");
    for (idx, line) in lines.iter().enumerate() {
        let n = idx + 1;
        match normalizer.feed(n as u64, line.as_bytes()) {
            LineOutcome::Malformed(kind) => {
                errors.push(format!(
                    "line {n}: Claude Code preset rejected line: {kind}"
                ));
            }
            LineOutcome::Unrecognized => {
                errors.push(format!("line {n}: unrecognized by the Claude Code preset"));
            }
            LineOutcome::Events(events) => {
                roundtrip.parsed_events += events.len() as u64;
                for ev in events {
                    match ev.kind.as_str() {
                        "message" if ev.role == "user" => roundtrip.user_messages += 1,
                        "message" if ev.role == "assistant" => roundtrip.assistant_messages += 1,
                        "tool_call" => roundtrip.tool_calls += 1,
                        "tool_result" => roundtrip.tool_results += 1,
                        _ => {}
                    }
                }
            }
            LineOutcome::Blank | LineOutcome::Excluded(_) => {}
        }
    }
    if roundtrip.user_messages != expected.user_messages {
        roundtrip.mismatches.push(format!(
            "user messages: generated {} but preset round-trip saw {}",
            expected.user_messages, roundtrip.user_messages
        ));
    }
    if roundtrip.assistant_messages != expected.assistant_messages {
        roundtrip.mismatches.push(format!(
            "assistant messages: generated {} but preset round-trip saw {}",
            expected.assistant_messages, roundtrip.assistant_messages
        ));
    }
    if roundtrip.tool_calls != expected.tool_calls {
        roundtrip.mismatches.push(format!(
            "tool calls: generated {} but preset round-trip saw {}",
            expected.tool_calls, roundtrip.tool_calls
        ));
    }
    if roundtrip.tool_results != expected.tool_results {
        roundtrip.mismatches.push(format!(
            "tool results: generated {} but preset round-trip saw {}",
            expected.tool_results, roundtrip.tool_results
        ));
    }

    CheckOutcome { errors, roundtrip }
}
