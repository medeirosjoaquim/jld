//! pi sessions (`$PI_CODING_AGENT_DIR/sessions/<cwd-slug>/<timestamp>_<id>.jsonl`).
//!
//! One file is one session. A `session` header carries `version` (3), `id`, `timestamp`
//! and `cwd`; entries form an `id`/`parentId` chain. `message` entries carry a `message`
//! object with role `user`, `assistant`, `toolResult` or `system`; assistant content is a
//! block array (`text`, `thinking`, `toolCall`), tool results are separate messages with
//! `toolCallId`, `toolName` and `isError`. `model_change`/`thinking_level_change` entries
//! record model settings.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use jld_core::datetime::{format_rfc3339_millis, parse_rfc3339_millis};
use jld_sessions::{LineOutcome, PI};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::ir::{Built, CheckOutcome, ImageData, Item, ItemKind, SourceStats, Transcript};
use crate::util;
use crate::{ConversionCounts, ConvertError, RoundTrip, SessionInfo};

const DEFAULT_PI_VERSION: u64 = 3;

/// What the target directory tells us about the local pi installation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PiProbe {
    pub version: u64,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub thinking_level: Option<String>,
    pub sampled_sessions: usize,
    pub sampled_entries: usize,
}

fn time_ms(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => {
            let v = n.as_i64()?;
            if v.abs() < 100_000_000_000 {
                Some(v * 1000)
            } else {
                Some(v)
            }
        }
        Some(Value::String(s)) => parse_rfc3339_millis(s),
        _ => None,
    }
}

fn short_id(used: &mut HashSet<String>) -> String {
    for _ in 0..100 {
        let id = Uuid::new_v4().simple().to_string()[..8].to_owned();
        if used.insert(id.clone()) {
            return id;
        }
    }
    let id = Uuid::new_v4().to_string();
    used.insert(id.clone());
    id
}

fn text_of(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => (!s.trim().is_empty()).then(|| s.clone()),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for b in blocks {
                let Some(o) = b.as_object() else { continue };
                if matches!(
                    o.get("type").and_then(Value::as_str),
                    Some("text" | "input_text" | "output_text")
                ) && let Some(t) = o.get("text").and_then(Value::as_str)
                    && !t.trim().is_empty()
                {
                    parts.push(t.to_owned());
                }
            }
            (!parts.is_empty()).then(|| parts.join("\n\n"))
        }
        _ => None,
    }
}

fn images_of(content: &Value, stats: &mut SourceStats, include: bool) -> Vec<ImageData> {
    let mut out = Vec::new();
    let Some(blocks) = content.as_array() else {
        return out;
    };
    for b in blocks {
        let Some(o) = b.as_object() else { continue };
        if o.get("type").and_then(Value::as_str) != Some("image") {
            continue;
        }
        let media = o
            .get("mimeType")
            .or_else(|| o.get("mime_type"))
            .or_else(|| o.get("media_type"))
            .and_then(Value::as_str)
            .unwrap_or("image/png");
        let data = o.get("data").and_then(Value::as_str).unwrap_or("");
        if data.is_empty() {
            stats.dropped_images += 1;
            continue;
        }
        if include {
            out.push(ImageData {
                media_type: media.to_owned(),
                data: data.to_owned(),
            });
        } else {
            out.push(ImageData::default());
        }
    }
    out
}

fn parse_tool_input(arguments: Option<&Value>) -> Value {
    match arguments {
        Some(v @ Value::Object(_)) => v.clone(),
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(v @ Value::Object(_)) => v,
            _ => json!({ "input": s }),
        },
        Some(Value::Null) | None => json!({}),
        Some(v) => json!({ "input": v }),
    }
}

/// Probe representative pi sessions in `dir` for version, active model and thinking level.
pub fn probe(dir: &Path) -> PiProbe {
    let files = util::collect_jsonl(dir).unwrap_or_default();
    let mut sorted = files;
    sorted.sort_by(|a, b| {
        util::mtime_ms(b)
            .cmp(&util::mtime_ms(a))
            .then_with(|| a.cmp(b))
    });
    let mut probe = PiProbe {
        version: 0,
        ..PiProbe::default()
    };
    let mut version_counts: HashMap<u64, usize> = HashMap::new();
    for path in sorted.into_iter().take(32) {
        let head = util::read_head_objects(&path, 512 * 1024);
        if head.is_empty() {
            continue;
        }
        let tail = util::read_tail_objects(&path, 128 * 1024);
        probe.sampled_sessions += 1;
        probe.sampled_entries += head.len();
        for obj in &head {
            if obj.get("type").and_then(Value::as_str) == Some("session")
                && let Some(v) = obj.get("version").and_then(Value::as_u64)
            {
                *version_counts.entry(v).or_insert(0) += 1;
            }
        }
        // The most recently modified session that records model settings defines the
        // destination's active model/provider and thinking level (last change wins).
        if probe.model.is_none() {
            let mut model = None;
            let mut provider = None;
            let mut thinking = None;
            for obj in head.iter().chain(tail.iter()) {
                match obj.get("type").and_then(Value::as_str) {
                    Some("model_change") => {
                        if let Some(p) = obj.get("provider").and_then(Value::as_str) {
                            provider = Some(p.to_owned());
                        }
                        if let Some(m) = obj.get("modelId").and_then(Value::as_str) {
                            model = Some(m.to_owned());
                        }
                    }
                    Some("thinking_level_change") => {
                        if let Some(t) = obj.get("thinkingLevel").and_then(Value::as_str) {
                            thinking = Some(t.to_owned());
                        }
                    }
                    Some("message") => {
                        if let Some(msg) = obj.get("message").and_then(Value::as_object)
                            && msg.get("role").and_then(Value::as_str) == Some("assistant")
                        {
                            if let Some(p) = msg.get("provider").and_then(Value::as_str) {
                                provider = Some(p.to_owned());
                            }
                            if let Some(m) = msg.get("model").and_then(Value::as_str) {
                                model = Some(m.to_owned());
                            }
                        }
                    }
                    _ => {}
                }
            }
            probe.model = model;
            probe.provider = provider;
            probe.thinking_level = thinking;
        }
    }
    probe.version = version_counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
        .map(|(v, _)| v)
        .unwrap_or(DEFAULT_PI_VERSION);
    probe
}

/// Lightweight scan used for listing/searching pi sessions.
pub fn scan_session(path: &Path) -> Result<(SessionInfo, String, String), ConvertError> {
    let mut info = SessionInfo {
        format: PI.to_owned(),
        id: path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.rsplit_once('_').map(|(_, id)| id.to_owned()))
            .unwrap_or_else(|| "session".to_owned()),
        path: path.to_path_buf(),
        updated_ms: util::mtime_ms(path),
        updated_at: util::mtime_ms(path).map(format_rfc3339_millis),
        ..SessionInfo::default()
    };
    let mut user_text = String::new();
    let mut assistant_text = String::new();
    let mut first_user: Option<String> = None;
    let mut model: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut started_ms: Option<i64> = None;
    let mut header_cwd: Option<String> = None;
    let mut session_name: Option<String> = None;
    let mut last_activity_ms: Option<i64> = None;
    let mut malformed = 0u64;
    util::for_each_line(path, |_, obj| {
        let Some(obj) = obj else {
            malformed += 1;
            return;
        };
        match obj.get("type").and_then(Value::as_str) {
            Some("session") => {
                if let Some(id) = obj.get("id").and_then(Value::as_str) {
                    info.id = id.to_owned();
                }
                header_cwd = util::clean_cwd(obj.get("cwd").and_then(Value::as_str));
                started_ms = time_ms(obj.get("timestamp"));
                info.started_at = obj
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| started_ms.map(format_rfc3339_millis));
            }
            Some("model_change") => {
                provider = obj
                    .get("provider")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                model = obj
                    .get("modelId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            Some("session_info") => {
                if let Some(name) = obj.get("name").and_then(Value::as_str)
                    && !name.trim().is_empty()
                {
                    session_name = Some(name.trim().to_owned());
                }
            }
            Some("message") => {
                let Some(msg) = obj.get("message").and_then(Value::as_object) else {
                    return;
                };
                let event_ms =
                    time_ms(msg.get("timestamp")).or_else(|| time_ms(obj.get("timestamp")));
                if let Some(ms) = event_ms {
                    last_activity_ms = Some(last_activity_ms.map_or(ms, |prev| prev.max(ms)));
                }
                let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
                if role == "assistant" {
                    if let Some(m) = msg.get("model").and_then(Value::as_str) {
                        model = Some(m.to_owned());
                    }
                    if let Some(p) = msg.get("provider").and_then(Value::as_str) {
                        provider = Some(p.to_owned());
                    }
                }
                let content = msg.get("content");
                let text = match content {
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(Value::Array(blocks)) => {
                        let mut parts = Vec::new();
                        for b in blocks {
                            let Some(o) = b.as_object() else { continue };
                            if matches!(
                                o.get("type").and_then(Value::as_str),
                                Some("text" | "input_text" | "output_text")
                            ) && let Some(t) = o.get("text").and_then(Value::as_str)
                                && !t.trim().is_empty()
                            {
                                parts.push(t.to_owned());
                            }
                        }
                        (!parts.is_empty()).then(|| parts.join("\n"))
                    }
                    _ => None,
                };
                if let Some(t) = text {
                    match role {
                        "user" => {
                            if first_user.is_none() {
                                first_user = Some(util::truncate_title(&t, 80));
                            }
                            if !user_text.is_empty() {
                                user_text.push('\n');
                            }
                            user_text.push_str(&t);
                        }
                        "assistant" => {
                            if !assistant_text.is_empty() {
                                assistant_text.push('\n');
                            }
                            assistant_text.push_str(&t);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    })?;
    let _ = malformed;
    info.cwd = header_cwd;
    info.model = model;
    info.provider = provider;
    info.title = session_name.or(first_user);
    info.last_activity_at = last_activity_ms.map(format_rfc3339_millis);
    Ok((info, user_text, assistant_text))
}

/// Full-fidelity pi reader.
pub fn read_session(path: &Path, include_images: bool) -> Result<Transcript, ConvertError> {
    let mut stats = SourceStats::default();
    let mut raw: Vec<Map<String, Value>> = Vec::new();
    util::for_each_line(path, |_, obj| match obj {
        Some(o) => raw.push(o),
        None => stats.malformed_lines += 1,
    })?;
    if raw.is_empty() {
        return Err(ConvertError::Format(format!(
            "{} is empty or not a pi session",
            path.display()
        )));
    }
    let header_idx = raw
        .iter()
        .position(|o| o.get("type").and_then(Value::as_str) == Some("session"));
    let Some(header_idx) = header_idx else {
        return Err(ConvertError::Format(format!(
            "{} has no pi session header",
            path.display()
        )));
    };
    let h = raw[header_idx].clone();
    let mut info = SessionInfo {
        format: PI.to_owned(),
        id: h
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.rsplit_once('_').map(|(_, id)| id.to_owned()))
                    .unwrap_or_else(|| "session".to_owned())
            }),
        cwd: util::clean_cwd(h.get("cwd").and_then(Value::as_str)),
        title: None,
        model: None,
        provider: None,
        search_text: None,
        path: path.to_path_buf(),
        started_at: None,
        updated_at: util::mtime_ms(path).map(format_rfc3339_millis),
        last_activity_at: None,
        updated_ms: util::mtime_ms(path),
    };
    let created_ms = time_ms(h.get("timestamp"));
    if let Some(ts) = h.get("timestamp").and_then(Value::as_str) {
        info.started_at = Some(ts.to_owned());
    } else if let Some(ms) = created_ms {
        info.started_at = Some(format_rfc3339_millis(ms));
    }

    // Build the active branch (ancestors of the last entry) when parent links are present.
    let mut selected: Vec<usize> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for (i, obj) in raw.iter().enumerate() {
        if let Some(id) = obj.get("id").and_then(Value::as_str) {
            by_id.insert(id.to_owned(), i);
        }
    }
    let mut leaf = None;
    for i in (0..raw.len()).rev() {
        if raw[i].get("type").and_then(Value::as_str) == Some("message")
            && raw[i].get("id").and_then(Value::as_str).is_some()
        {
            leaf = Some(i);
            break;
        }
    }
    if let Some(mut cur) = leaf {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        while let Some(i) = Some(cur) {
            if !seen.insert(i) {
                break;
            }
            if i == header_idx {
                break;
            }
            chain.push(i);
            match raw[i].get("parentId").and_then(Value::as_str) {
                Some(p) => match by_id.get(p) {
                    Some(&pi) if pi != header_idx => cur = pi,
                    _ => break,
                },
                None => break,
            }
        }
        chain.reverse();
        if chain
            .iter()
            .any(|&i| raw[i].get("type").and_then(Value::as_str) == Some("message"))
        {
            selected = chain;
            stats.bookkeeping += (raw.len() - 1 - selected.len()) as u64;
        }
    }
    if selected.is_empty() {
        selected = (0..raw.len()).filter(|&i| i != header_idx).collect();
    }

    let mut items: Vec<Item> = Vec::new();
    let mut current_model: Option<String> = None;
    let mut current_provider: Option<String> = None;
    let mut first_user: Option<String> = None;
    let mut session_name: Option<String> = None;
    for obj in &raw {
        if obj.get("type").and_then(Value::as_str) == Some("session_info")
            && let Some(name) = obj.get("name").and_then(Value::as_str)
            && !name.trim().is_empty()
        {
            session_name = Some(name.trim().to_owned());
        }
    }

    for i in selected {
        let obj = &raw[i];
        let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let entry_time = time_ms(obj.get("timestamp"));
        match ty {
            "model_change" => {
                if let Some(p) = obj.get("provider").and_then(Value::as_str) {
                    current_provider = Some(p.to_owned());
                }
                if let Some(m) = obj.get("modelId").and_then(Value::as_str) {
                    current_model = Some(m.to_owned());
                }
            }
            "thinking_level_change" => {}
            "message" => {
                let Some(msg) = obj.get("message").and_then(Value::as_object) else {
                    continue;
                };
                let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
                let t = time_ms(msg.get("timestamp")).or(entry_time);
                match role {
                    "user" => {
                        let content = msg.get("content");
                        let text = content.and_then(text_of);
                        let images = content
                            .map(|c| images_of(c, &mut stats, include_images))
                            .unwrap_or_default();
                        if let Some(txt) = text.as_deref()
                            && first_user.is_none()
                        {
                            first_user = Some(util::truncate_title(txt, 80));
                        }
                        if text.is_none() && images.is_empty() {
                            stats.unsupported_content += 1;
                            continue;
                        }
                        items.push(Item {
                            time_ms: t,
                            model: None,
                            provider: None,
                            kind: ItemKind::User { text, images },
                        });
                    }
                    "assistant" => {
                        let model = msg
                            .get("model")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .or_else(|| current_model.clone());
                        let provider = msg
                            .get("provider")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .or_else(|| current_provider.clone());
                        if let Some(m) = msg.get("model").and_then(Value::as_str) {
                            current_model = Some(m.to_owned());
                        }
                        if let Some(p) = msg.get("provider").and_then(Value::as_str) {
                            current_provider = Some(p.to_owned());
                        }
                        match msg.get("content") {
                            Some(Value::String(s)) => {
                                if !s.trim().is_empty() {
                                    items.push(Item {
                                        time_ms: t,
                                        model: model.clone(),
                                        provider: provider.clone(),
                                        kind: ItemKind::Assistant { text: s.clone() },
                                    });
                                }
                            }
                            Some(Value::Array(blocks)) => {
                                let mut texts: Vec<String> = Vec::new();
                                let flush = |texts: &mut Vec<String>, items: &mut Vec<Item>| {
                                    let joined: Vec<String> =
                                        texts.drain(..).filter(|x| !x.trim().is_empty()).collect();
                                    if !joined.is_empty() {
                                        items.push(Item {
                                            time_ms: t,
                                            model: model.clone(),
                                            provider: provider.clone(),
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
                                            if let Some(x) = bo.get("text").and_then(Value::as_str)
                                            {
                                                texts.push(x.to_owned());
                                            }
                                        }
                                        Some("thinking") => stats.reasoning += 1,
                                        Some("toolCall") => {
                                            flush(&mut texts, &mut items);
                                            let call_id = bo
                                                .get("id")
                                                .and_then(Value::as_str)
                                                .map(str::to_owned)
                                                .unwrap_or_else(|| {
                                                    format!("call_{}", Uuid::new_v4().simple())
                                                });
                                            let name = bo
                                                .get("name")
                                                .and_then(Value::as_str)
                                                .unwrap_or("tool")
                                                .to_owned();
                                            let input = parse_tool_input(bo.get("arguments"));
                                            items.push(Item {
                                                time_ms: t,
                                                model: model.clone(),
                                                provider: provider.clone(),
                                                kind: ItemKind::ToolCall {
                                                    call_id,
                                                    name,
                                                    input,
                                                },
                                            });
                                        }
                                        Some("image") => {
                                            stats.unsupported_content += 1;
                                        }
                                        _ => stats.unsupported_content += 1,
                                    }
                                }
                                flush(&mut texts, &mut items);
                            }
                            _ => stats.unsupported_content += 1,
                        }
                    }
                    "toolResult" => {
                        let call_id = msg
                            .get("toolCallId")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .unwrap_or_default();
                        let content = msg.get("content");
                        let output = content.and_then(text_of).unwrap_or_default();
                        let images = content
                            .map(|c| images_of(c, &mut stats, include_images))
                            .unwrap_or_default();
                        let is_error = msg.get("isError").and_then(Value::as_bool);
                        items.push(Item {
                            time_ms: t,
                            model: None,
                            provider: None,
                            kind: ItemKind::ToolResult {
                                call_id,
                                output,
                                images,
                                is_error,
                            },
                        });
                    }
                    "system" => stats.developer_messages += 1,
                    _ => stats.bookkeeping += 1,
                }
            }
            "" => stats.bookkeeping += 1,
            _ => stats.bookkeeping += 1,
        }
    }
    if items.is_empty() {
        return Err(ConvertError::Format(format!(
            "{} contains no convertible pi conversation entries",
            path.display()
        )));
    }
    info.model = current_model.or(info.model);
    info.provider = current_provider.or(info.provider);
    info.title = session_name.or(first_user);
    info.last_activity_at = items
        .iter()
        .filter_map(|i| i.time_ms)
        .max()
        .map(format_rfc3339_millis);
    Ok(Transcript {
        info,
        created_ms,
        items,
        stats,
    })
}

/// Options for rewriting a transcript as pi.
#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub session_id: String,
    pub cwd: String,
    pub version: u64,
    pub now_ms: i64,
    pub target_provider: Option<String>,
    pub target_model: Option<String>,
    pub thinking_level: Option<String>,
}

fn infer_provider(model: &str) -> String {
    let m = model.to_ascii_lowercase();
    if m.starts_with("claude") {
        "anthropic".into()
    } else if m.starts_with("gpt")
        || m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
    {
        "openai".into()
    } else if m.starts_with("glm") {
        "zai".into()
    } else if m.contains("deepseek") {
        "deepseek".into()
    } else if m.starts_with("gemini") {
        "google".into()
    } else {
        "unknown".into()
    }
}

fn infer_api(provider: &str, model: &str) -> &'static str {
    if provider == "anthropic" || model.to_ascii_lowercase().starts_with("claude") {
        "anthropic-messages"
    } else {
        "openai-completions"
    }
}

fn zero_usage() -> Value {
    json!({
        "input": 0,
        "output": 0,
        "cacheRead": 0,
        "cacheWrite": 0,
        "reasoning": 0,
        "totalTokens": 0,
        "cost": {
            "input": 0.0,
            "output": 0.0,
            "cacheRead": 0.0,
            "cacheWrite": 0.0,
            "total": 0.0
        }
    })
}

fn map_tool_to_pi(name: &str, input: &Value) -> (String, Value) {
    let obj = input.as_object();
    match name {
        "Bash" => {
            let mut out = Map::new();
            if let Some(cmd) = obj.and_then(|o| o.get("command")).and_then(Value::as_str) {
                out.insert("command".into(), json!(cmd));
            } else {
                out.insert("command".into(), json!(input.to_string()));
            }
            ("bash".into(), Value::Object(out))
        }
        "Read" => {
            let mut out = Map::new();
            if let Some(p) = obj
                .and_then(|o| o.get("file_path").or_else(|| o.get("path")))
                .and_then(Value::as_str)
            {
                out.insert("path".into(), json!(p));
            }
            for k in ["offset", "limit"] {
                if let Some(v) = obj.and_then(|o| o.get(k)) {
                    out.insert(k.into(), v.clone());
                }
            }
            ("read".into(), Value::Object(out))
        }
        "Edit" => {
            let mut out = Map::new();
            if let Some(p) = obj
                .and_then(|o| o.get("file_path").or_else(|| o.get("path")))
                .and_then(Value::as_str)
            {
                out.insert("path".into(), json!(p));
            }
            if let Some(old) = obj
                .and_then(|o| o.get("old_string"))
                .and_then(Value::as_str)
            {
                let new_t = obj
                    .and_then(|o| o.get("new_string"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                out.insert(
                    "edits".into(),
                    json!([{ "oldText": old, "newText": new_t }]),
                );
                ("edit".into(), Value::Object(out))
            } else if let Some(edits) = obj.and_then(|o| o.get("edits")) {
                out.insert("edits".into(), edits.clone());
                ("edit".into(), Value::Object(out))
            } else {
                (name.to_owned(), input.clone())
            }
        }
        "Write" => {
            let mut out = Map::new();
            if let Some(p) = obj
                .and_then(|o| o.get("file_path").or_else(|| o.get("path")))
                .and_then(Value::as_str)
            {
                out.insert("path".into(), json!(p));
            }
            if let Some(c) = obj.and_then(|o| o.get("content")).and_then(Value::as_str) {
                out.insert("content".into(), json!(c));
            }
            ("write".into(), Value::Object(out))
        }
        _ => (name.to_owned(), input.clone()),
    }
}

struct PendingCall {
    call_id: String,
    tool_name: String,
    resolved: bool,
}

/// Rewrite a normalized transcript as a pi session.
pub fn build(transcript: &Transcript, opts: &BuildOptions) -> Built {
    let mut values: Vec<Value> = Vec::new();
    let mut counts = ConversionCounts::default();
    let mut warnings: Vec<String> = Vec::new();
    let mut unmatched_results = 0u64;
    let mut used_ids: HashSet<String> = HashSet::new();
    let start_ms = transcript.created_ms.unwrap_or(opts.now_ms);
    values.push(json!({
        "type": "session",
        "version": opts.version,
        "id": opts.session_id,
        "timestamp": format_rfc3339_millis(start_ms),
        "cwd": opts.cwd
    }));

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
    let source_provider = transcript
        .info
        .provider
        .clone()
        .or_else(|| transcript.items.iter().find_map(|i| i.provider.clone()));
    let mut active_provider = match &opts.target_provider {
        Some(p) if source_model.is_none() => p.clone(),
        _ => source_provider
            .clone()
            .unwrap_or_else(|| infer_provider(source_model.as_deref().unwrap_or(""))),
    };
    let mut active_model = match &opts.target_model {
        Some(m) if source_model.is_none() => m.clone(),
        _ => source_model.clone().unwrap_or_else(|| {
            opts.target_model
                .clone()
                .unwrap_or_else(|| "unknown".into())
        }),
    };
    if source_model.is_none() && opts.target_model.is_none() {
        warnings.push("source has no model; pi session model is \"unknown\"".into());
    }

    let mc_id = short_id(&mut used_ids);
    values.push(json!({
        "type": "model_change",
        "id": mc_id,
        "parentId": null,
        "timestamp": format_rfc3339_millis(start_ms),
        "provider": active_provider,
        "modelId": active_model
    }));
    let mut prev_id: Option<String> = Some(mc_id);
    if let Some(level) = opts.thinking_level.as_deref() {
        let tl_id = short_id(&mut used_ids);
        values.push(json!({
            "type": "thinking_level_change",
            "id": tl_id,
            "parentId": prev_id,
            "timestamp": format_rfc3339_millis(start_ms),
            "thinkingLevel": level
        }));
        prev_id = Some(tl_id);
    }

    let mut pending: HashMap<String, PendingCall> = HashMap::new();
    let mut pending_order: Vec<String> = Vec::new();
    let mut last_time = start_ms;
    let mut adjusted = 0u64;

    for item in &transcript.items {
        let mut t = item.time_ms.unwrap_or(last_time);
        if t < last_time {
            t = last_time;
            adjusted += 1;
        }
        last_time = t;
        let ts_iso = format_rfc3339_millis(t);
        let id = short_id(&mut used_ids);
        let parent = prev_id.clone();
        let model = item
            .model
            .clone()
            .or_else(|| source_model.clone())
            .unwrap_or_else(|| active_model.clone());
        let provider = item
            .provider
            .clone()
            .or_else(|| source_provider.clone())
            .unwrap_or_else(|| infer_provider(&model));
        match &item.kind {
            ItemKind::User { text, images } => {
                let mut blocks: Vec<Value> = Vec::new();
                if let Some(txt) = text.as_deref()
                    && !txt.trim().is_empty()
                {
                    blocks.push(json!({ "type": "text", "text": txt }));
                }
                for img in images {
                    blocks.push(json!({
                        "type": "image",
                        "data": img.data,
                        "mimeType": img.media_type
                    }));
                    counts.images += 1;
                }
                if blocks.is_empty() {
                    continue;
                }
                if text.as_deref().is_some_and(|x| !x.trim().is_empty()) {
                    counts.user_messages += 1;
                }
                values.push(json!({
                    "type": "message",
                    "id": id,
                    "parentId": parent,
                    "timestamp": ts_iso,
                    "message": {
                        "role": "user",
                        "content": blocks,
                        "timestamp": t
                    }
                }));
                prev_id = Some(id);
            }
            ItemKind::Assistant { text } => {
                values.push(json!({
                    "type": "message",
                    "id": id,
                    "parentId": parent,
                    "timestamp": ts_iso,
                    "message": {
                        "role": "assistant",
                        "content": [{ "type": "text", "text": text }],
                        "api": infer_api(&provider, &model),
                        "provider": provider,
                        "model": model,
                        "usage": zero_usage(),
                        "stopReason": "stop",
                        "timestamp": t
                    }
                }));
                counts.assistant_messages += 1;
                prev_id = Some(id);
            }
            ItemKind::ToolCall {
                call_id,
                name,
                input,
            } => {
                let (mapped_name, mapped_input) = map_tool_to_pi(name, input);
                let call_id = if call_id.trim().is_empty() {
                    format!("call_{}", Uuid::new_v4().simple())
                } else {
                    call_id.clone()
                };
                let pending_entry = PendingCall {
                    call_id: call_id.clone(),
                    tool_name: mapped_name.clone(),
                    resolved: false,
                };
                if pending.contains_key(&call_id) {
                    warnings.push(format!("duplicate tool call id {call_id:?} in source"));
                } else {
                    pending_order.push(call_id.clone());
                }
                pending.insert(call_id.clone(), pending_entry);
                values.push(json!({
                    "type": "message",
                    "id": id,
                    "parentId": parent,
                    "timestamp": ts_iso,
                    "message": {
                        "role": "assistant",
                        "content": [{
                            "type": "toolCall",
                            "id": call_id,
                            "name": mapped_name,
                            "arguments": mapped_input
                        }],
                        "api": infer_api(&provider, &model),
                        "provider": provider,
                        "model": model,
                        "usage": zero_usage(),
                        "stopReason": "toolUse",
                        "timestamp": t
                    }
                }));
                counts.tool_calls += 1;
                prev_id = Some(id);
            }
            ItemKind::ToolResult {
                call_id,
                output,
                images,
                is_error,
            } => {
                let Some(p) = pending.get_mut(call_id) else {
                    unmatched_results += 1;
                    continue;
                };
                if p.resolved {
                    unmatched_results += 1;
                    continue;
                }
                p.resolved = true;
                let tool_name = p.tool_name.clone();
                let mut blocks: Vec<Value> = Vec::new();
                if !output.is_empty() {
                    blocks.push(json!({ "type": "text", "text": output }));
                }
                for img in images {
                    blocks.push(json!({
                        "type": "image",
                        "data": img.data,
                        "mimeType": img.media_type
                    }));
                    counts.images += 1;
                }
                if blocks.is_empty() {
                    blocks.push(json!({ "type": "text", "text": "" }));
                }
                values.push(json!({
                    "type": "message",
                    "id": id,
                    "parentId": parent,
                    "timestamp": ts_iso,
                    "message": {
                        "role": "toolResult",
                        "toolCallId": call_id,
                        "toolName": tool_name,
                        "content": blocks,
                        "isError": is_error.unwrap_or(false),
                        "timestamp": t
                    }
                }));
                counts.tool_results += 1;
                prev_id = Some(id);
            }
        }
    }

    for call_id in &pending_order {
        let Some(p) = pending.get(call_id) else {
            continue;
        };
        if p.resolved {
            continue;
        }
        let id = short_id(&mut used_ids);
        let ts_iso = format_rfc3339_millis(last_time);
        values.push(json!({
            "type": "message",
            "id": id,
            "parentId": prev_id,
            "timestamp": ts_iso,
            "message": {
                "role": "toolResult",
                "toolCallId": p.call_id,
                "toolName": p.tool_name,
                "content": [{ "type": "text", "text": "No tool result was recorded in the source session." }],
                "isError": false,
                "timestamp": last_time
            }
        }));
        prev_id = Some(id);
        counts.tool_results += 1;
        counts.synthesized_results += 1;
    }

    if let (Some(tp), Some(tm)) = (&opts.target_provider, &opts.target_model)
        && (*tp != active_provider || *tm != active_model)
    {
        let id = short_id(&mut used_ids);
        values.push(json!({
            "type": "model_change",
            "id": id,
            "parentId": prev_id,
            "timestamp": format_rfc3339_millis(last_time),
            "provider": tp,
            "modelId": tm
        }));
        active_provider = tp.clone();
        active_model = tm.clone();
        warnings.push(format!(
            "pi resumes with {tp}/{tm} (observed in the destination)"
        ));
    }
    let _ = (&active_provider, &active_model);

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

/// Check generated pi lines structurally and by re-reading through the pi preset.
pub fn check_transcript(
    session_id: &str,
    lines: &[String],
    expected: &ConversionCounts,
) -> CheckOutcome {
    let mut errors: Vec<String> = Vec::new();
    let mut outcome = CheckOutcome::default();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut open_calls: HashMap<String, String> = HashMap::new();
    let mut prev_id: Option<String> = None;
    let mut last_time: Option<i64> = None;
    let mut checked_header = false;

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
        if ty == "session" {
            if idx != 0 {
                errors.push(format!("line {n}: session header must be first"));
            }
            checked_header = true;
            if obj.get("id").and_then(Value::as_str) != Some(session_id) {
                errors.push(format!("line {n}: header id does not match {session_id}"));
            }
            if !obj
                .get("cwd")
                .and_then(Value::as_str)
                .is_some_and(|c| c.starts_with('/'))
            {
                errors.push(format!("line {n}: header cwd must be absolute"));
            }
            if !obj.get("version").is_some_and(Value::is_u64) {
                errors.push(format!("line {n}: header version must be a number"));
            }
            if time_ms(obj.get("timestamp")).is_none() {
                errors.push(format!("line {n}: header timestamp is invalid"));
            }
            continue;
        }
        if !checked_header {
            errors.push(format!("line {n}: missing session header"));
            checked_header = true;
        }
        let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() {
            errors.push(format!("line {n}: entry has no id"));
        } else if !seen_ids.insert(id.to_owned()) {
            errors.push(format!("line {n}: duplicate entry id {id}"));
        }
        match obj.get("parentId") {
            None => errors.push(format!("line {n}: missing parentId")),
            Some(Value::Null) => {
                if prev_id.is_some() {
                    errors.push(format!("line {n}: breaks the parent chain (null)"));
                }
            }
            Some(Value::String(p)) => {
                if prev_id.as_deref() != Some(p.as_str()) {
                    errors.push(format!(
                        "line {n}: parentId does not match the previous entry"
                    ));
                }
            }
            _ => errors.push(format!("line {n}: parentId must be a string or null")),
        }
        if let Some(t) = time_ms(obj.get("timestamp")) {
            if let Some(last) = last_time
                && t < last
            {
                errors.push(format!("line {n}: timestamp goes backwards"));
            }
            last_time = Some(t);
        } else {
            errors.push(format!("line {n}: missing or invalid timestamp"));
        }
        match ty {
            "model_change" => {
                if obj.get("provider").and_then(Value::as_str).is_none()
                    || obj.get("modelId").and_then(Value::as_str).is_none()
                {
                    errors.push(format!("line {n}: model_change needs provider and modelId"));
                }
            }
            "thinking_level_change" => {
                if obj.get("thinkingLevel").and_then(Value::as_str).is_none() {
                    errors.push(format!(
                        "line {n}: thinking_level_change needs thinkingLevel"
                    ));
                }
            }
            "message" => {
                let Some(msg) = obj.get("message").and_then(Value::as_object) else {
                    errors.push(format!("line {n}: message entry has no message object"));
                    if !id.is_empty() {
                        prev_id = Some(id.to_owned());
                    }
                    continue;
                };
                let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
                if time_ms(msg.get("timestamp")).is_none() {
                    errors.push(format!("line {n}: message timestamp is missing"));
                }
                match role {
                    "user" => match msg.get("content") {
                        Some(Value::String(_)) => {}
                        Some(Value::Array(blocks)) => {
                            for b in blocks {
                                let Some(bo) = b.as_object() else {
                                    errors.push(format!("line {n}: block is not an object"));
                                    continue;
                                };
                                match bo.get("type").and_then(Value::as_str) {
                                    Some("text") => {
                                        if bo.get("text").and_then(Value::as_str).is_none() {
                                            errors
                                                .push(format!("line {n}: text block missing text"));
                                        }
                                    }
                                    Some("image") => {
                                        if bo.get("data").and_then(Value::as_str).is_none()
                                            || bo.get("mimeType").and_then(Value::as_str).is_none()
                                        {
                                            errors.push(format!("line {n}: malformed image block"));
                                        }
                                    }
                                    other => errors
                                        .push(format!("line {n}: unexpected user block {other:?}")),
                                }
                            }
                        }
                        _ => errors.push(format!("line {n}: user content must be string or array")),
                    },
                    "assistant" => {
                        if msg
                            .get("model")
                            .and_then(Value::as_str)
                            .is_none_or(|m| m.trim().is_empty())
                        {
                            errors.push(format!("line {n}: assistant message has no model"));
                        }
                        if msg
                            .get("provider")
                            .and_then(Value::as_str)
                            .is_none_or(|p| p.trim().is_empty())
                        {
                            errors.push(format!("line {n}: assistant message has no provider"));
                        }
                        match msg.get("content") {
                            Some(Value::Array(blocks)) => {
                                if blocks.is_empty() {
                                    errors.push(format!("line {n}: empty assistant content"));
                                }
                                for b in blocks {
                                    let Some(bo) = b.as_object() else {
                                        errors.push(format!("line {n}: block is not an object"));
                                        continue;
                                    };
                                    match bo.get("type").and_then(Value::as_str) {
                                        Some("text") => {
                                            if bo.get("text").and_then(Value::as_str).is_none() {
                                                errors.push(format!(
                                                    "line {n}: text block missing text"
                                                ));
                                            }
                                        }
                                        Some("toolCall") => {
                                            let cid =
                                                bo.get("id").and_then(Value::as_str).unwrap_or("");
                                            let name = bo
                                                .get("name")
                                                .and_then(Value::as_str)
                                                .unwrap_or("");
                                            if cid.is_empty() || name.is_empty() {
                                                errors.push(format!(
                                                    "line {n}: toolCall needs id and name"
                                                ));
                                            } else if open_calls
                                                .insert(cid.to_owned(), name.to_owned())
                                                .is_some()
                                            {
                                                errors.push(format!(
                                                    "line {n}: duplicate toolCall id {cid}"
                                                ));
                                            }
                                            if !bo.get("arguments").is_some_and(Value::is_object) {
                                                errors.push(format!(
                                                    "line {n}: toolCall arguments must be an object"
                                                ));
                                            }
                                        }
                                        other => errors.push(format!(
                                            "line {n}: unexpected assistant block {other:?}"
                                        )),
                                    }
                                }
                            }
                            _ => {
                                errors.push(format!("line {n}: assistant content must be an array"))
                            }
                        }
                    }
                    "toolResult" => {
                        let cid = msg.get("toolCallId").and_then(Value::as_str).unwrap_or("");
                        if open_calls.remove(cid).is_none() {
                            errors.push(format!(
                                "line {n}: toolResult references unknown toolCallId {cid:?}"
                            ));
                        }
                        if msg
                            .get("toolName")
                            .and_then(Value::as_str)
                            .is_none_or(|s| s.is_empty())
                        {
                            errors.push(format!("line {n}: toolResult needs toolName"));
                        }
                        if !matches!(msg.get("isError"), Some(Value::Bool(_))) {
                            errors.push(format!("line {n}: toolResult isError must be bool"));
                        }
                        match msg.get("content") {
                            Some(Value::String(_)) | Some(Value::Array(_)) => {}
                            _ => errors.push(format!("line {n}: toolResult content missing")),
                        }
                    }
                    other => errors.push(format!("line {n}: unexpected message role {other:?}")),
                }
            }
            other => errors.push(format!("line {n}: unexpected entry type {other:?}")),
        }
        if !id.is_empty() {
            prev_id = Some(id.to_owned());
        }
    }
    if !checked_header {
        errors.push("transcript has no session header".into());
    }
    if !open_calls.is_empty() {
        let mut ids: Vec<&String> = open_calls.keys().collect();
        ids.sort();
        errors.push(format!(
            "{} tool call(s) have no toolResult: {}",
            ids.len(),
            ids.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let mut roundtrip = RoundTrip::default();
    let mut normalizer = jld_sessions::normalizer(PI, "target", "session.jsonl", session_id, true)
        .expect("pi preset exists");
    for (idx, line) in lines.iter().enumerate() {
        let n = idx + 1;
        match normalizer.feed(n as u64, line.as_bytes()) {
            LineOutcome::Malformed(kind) => {
                errors.push(format!("line {n}: pi preset rejected line: {kind}"));
            }
            LineOutcome::Unrecognized => {
                errors.push(format!("line {n}: unrecognized by the pi preset"));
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
    outcome.errors = errors;
    outcome.roundtrip = roundtrip;
    outcome
}

/// The target path for a generated pi session under an inferred destination layout.
pub fn target_path(
    layout: &crate::schema::LayoutInfo,
    cwd: &str,
    session_id: &str,
    start_ms: i64,
) -> PathBuf {
    let stamp = format_rfc3339_millis(start_ms).replace([':', '.'], "-");
    let filename = format!("{stamp}_{session_id}.jsonl");
    match layout.nesting {
        crate::schema::Nesting::Project => layout
            .root
            .join(jld_sessions::pi::session_dir_slug(cwd))
            .join(filename),
        _ => layout.root.join(filename),
    }
}

/// Header version observed in a target dir, or the default.
pub fn version_for(probe: &PiProbe) -> u64 {
    if probe.version == 0 {
        DEFAULT_PI_VERSION
    } else {
        probe.version
    }
}
