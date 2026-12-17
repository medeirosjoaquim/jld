//! Schema inference and adaptation for unrecognized JSONL session directories.
//!
//! The inference is heuristic and conservative: it learns role/kind paths, content shape,
//! tool call/result block or record shapes, identity/parent chain fields, timestamps, cwd,
//! model/provider and header fields from sampled records. Writing clones the observed record
//! templates, replaces semantic fields, then re-reads the generated lines with the same
//! inferred schema to verify the round-trip before anything is written.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use jld_core::datetime::{format_rfc3339_millis, parse_rfc3339_millis};
use serde::Serialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::ir::{Built, CheckOutcome, ImageData, Item, ItemKind, SourceStats, Transcript};
use crate::schema::{LayoutInfo, Nesting, SlugTransform};
use crate::util;
use crate::{ConversionCounts, ConvertError, RoundTrip, SessionInfo};

type PathP = Vec<String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum TimeStyle {
    Iso,
    EpochMs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub enum IdStyle {
    Short8,
    #[default]
    Uuid,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockSpec {
    pub type_key: Option<String>,
    pub type_value: Option<String>,
    pub id_key: Option<String>,
    pub name_key: Option<String>,
    pub text_key: Option<String>,
    pub args_key: Option<String>,
    pub output_key: Option<String>,
    pub error_key: Option<String>,
    pub data_key: Option<String>,
    pub mime_key: Option<String>,
    #[serde(skip)]
    pub template: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordSpec {
    pub kind_value: Option<String>,
    pub id_path: Option<PathP>,
    pub name_path: Option<PathP>,
    pub args_path: Option<PathP>,
    pub output_path: Option<PathP>,
    pub error_path: Option<PathP>,
    #[serde(skip)]
    pub template: Value,
}

#[derive(Debug, Clone, Default)]
pub struct GenericTemplates {
    pub header: Option<Value>,
    pub user: Option<Value>,
    pub assistant: Option<Value>,
    pub assistant_tool_call: Option<Value>,
    pub tool_result_block_record: Option<Value>,
    pub tool_result_record: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct GenericSchema {
    pub markers: Vec<String>,
    pub kind_path: PathP,
    pub user_value: String,
    pub assistant_value: String,
    pub result_role_values: Vec<String>,
    pub content_path: PathP,
    pub id_path: Option<PathP>,
    pub extra_id_paths: Vec<PathP>,
    pub parent_path: Option<PathP>,
    pub session_id_path: Option<PathP>,
    pub timestamp_path: Option<PathP>,
    pub timestamp_style: Option<TimeStyle>,
    pub message_timestamp_path: Option<PathP>,
    pub message_timestamp_style: Option<TimeStyle>,
    pub cwd_path: Option<PathP>,
    pub model_path: Option<PathP>,
    pub provider_path: Option<PathP>,
    pub id_style: IdStyle,
    pub header_id_paths: Vec<PathP>,
    pub header_cwd_path: Option<PathP>,
    pub header_timestamp_path: Option<PathP>,
    pub header_timestamp_style: Option<TimeStyle>,
    pub header_title_path: Option<PathP>,
    pub text_block: Option<BlockSpec>,
    pub image_block: Option<BlockSpec>,
    pub tool_call_block: Option<BlockSpec>,
    pub tool_result_block: Option<BlockSpec>,
    pub record_tool_call: Option<RecordSpec>,
    pub record_tool_result: Option<RecordSpec>,
    pub reasoning_block_types: Vec<String>,
    #[serde(skip)]
    pub templates: GenericTemplates,
}

#[derive(Debug, Clone, Default)]
pub struct BuildOptions {
    pub session_id: String,
    pub cwd: String,
    pub title: Option<String>,
    pub now_ms: i64,
}

fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

fn get_path<'a>(v: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut cur = v;
    for seg in path {
        cur = cur.as_object()?.get(seg)?;
    }
    Some(cur)
}

fn set_path(v: &mut Value, path: &[String], val: Value) -> bool {
    if path.is_empty() {
        *v = val;
        return true;
    }
    let mut cur = v;
    for seg in &path[..path.len() - 1] {
        let Some(next) = cur.as_object_mut().and_then(|o| o.get_mut(seg)) else {
            return false;
        };
        cur = next;
    }
    if let Some(o) = cur.as_object_mut() {
        o.insert(path.last().expect("non-empty").clone(), val);
        true
    } else {
        false
    }
}

fn get_path_str(v: &Value, path: &[String]) -> Option<String> {
    get_path(v, path)?.as_str().map(str::to_owned)
}

fn path_key(path: &[String]) -> Option<&str> {
    path.last().map(String::as_str)
}

fn leaf_strings(v: &Value, prefix: &mut PathP, out: &mut Vec<(PathP, String)>, depth: usize) {
    if depth > 4 {
        return;
    }
    if let Some(o) = v.as_object() {
        for (k, val) in o {
            prefix.push(k.clone());
            match val {
                Value::Object(_) => leaf_strings(val, prefix, out, depth + 1),
                Value::String(s) => out.push((prefix.clone(), s.clone())),
                _ => {}
            }
            prefix.pop();
        }
    }
}

fn leaf_values(v: &Value, prefix: &mut PathP, out: &mut Vec<(PathP, Value)>, depth: usize) {
    if depth > 4 {
        return;
    }
    if let Some(o) = v.as_object() {
        for (k, val) in o {
            prefix.push(k.clone());
            match val {
                Value::Object(_) => leaf_values(val, prefix, out, depth + 1),
                _ => out.push((prefix.clone(), val.clone())),
            }
            prefix.pop();
        }
    }
}

fn contains_any_key(obj: &Map<String, Value>, keys: &[&str]) -> bool {
    keys.iter().any(|k| obj.contains_key(*k))
}

fn find_first_key(obj: &Value, keys: &[&str]) -> Option<PathP> {
    let mut vals = Vec::new();
    let mut prefix = Vec::new();
    leaf_values(obj, &mut prefix, &mut vals, 0);
    vals.into_iter()
        .filter(|(p, _)| path_key(p).is_some_and(|k| keys.contains(&k)))
        .min_by_key(|(p, _)| p.len())
        .map(|(p, _)| p)
}

fn find_key_value<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<(&'a str, &'a Value)> {
    for k in keys {
        if let Some((key, v)) = obj.get_key_value(*k) {
            return Some((key.as_str(), v));
        }
    }
    None
}

fn time_value(ms: i64, style: Option<TimeStyle>) -> Value {
    match style.unwrap_or(TimeStyle::Iso) {
        TimeStyle::Iso => json!(format_rfc3339_millis(ms)),
        TimeStyle::EpochMs => json!(ms),
    }
}

fn value_time_ms(v: &Value) -> Option<i64> {
    match v {
        Value::String(s) => parse_rfc3339_millis(s),
        Value::Number(n) => {
            let x = n.as_i64()?;
            if x.abs() < 100_000_000_000 {
                Some(x * 1000)
            } else {
                Some(x)
            }
        }
        _ => None,
    }
}

fn classify_time(v: &Value) -> Option<TimeStyle> {
    match v {
        Value::String(s) if parse_rfc3339_millis(s).is_some() => Some(TimeStyle::Iso),
        Value::Number(n) if n.as_i64().is_some_and(|x| x.abs() > 100_000_000_000) => {
            Some(TimeStyle::EpochMs)
        }
        _ => None,
    }
}

fn classify_block(b: &Value) -> BlockKind {
    let Some(o) = b.as_object() else {
        return BlockKind::Unknown;
    };
    let ty = o
        .get("type")
        .or_else(|| o.get("kind"))
        .and_then(Value::as_str)
        .map(lower)
        .unwrap_or_default();
    if ty.contains("think") || ty == "reasoning" {
        return BlockKind::Reasoning;
    }
    if ty == "text" || ty == "input_text" || ty == "output_text" || ty == "textcontent" {
        return BlockKind::Text;
    }
    if ty == "image" || ty == "input_image" || ty == "imagecontent" {
        return BlockKind::Image;
    }
    if matches!(
        ty.as_str(),
        "tool_use"
            | "toolcall"
            | "tool_call"
            | "function_call"
            | "custom_tool_call"
            | "functioncall"
    ) {
        return BlockKind::ToolCall;
    }
    if matches!(
        ty.as_str(),
        "tool_result"
            | "toolresult"
            | "tool_call_output"
            | "function_call_output"
            | "function_result"
    ) {
        return BlockKind::ToolResult;
    }
    let has_name = contains_any_key(o, &["name", "toolName", "tool"]);
    let has_args = contains_any_key(o, &["arguments", "input", "args", "parameters"]);
    let has_tool_id = contains_any_key(
        o,
        &[
            "callId",
            "call_id",
            "toolCallId",
            "tool_use_id",
            "tool_use",
            "id",
        ],
    );
    let has_output = contains_any_key(o, &["content", "output", "result", "text"]);
    if has_name && has_args {
        return BlockKind::ToolCall;
    }
    if has_tool_id && has_output {
        return BlockKind::ToolResult;
    }
    if contains_any_key(o, &["text", "content"]) && !has_tool_id {
        return BlockKind::Text;
    }
    if contains_any_key(o, &["data", "image_url", "url"]) {
        return BlockKind::Image;
    }
    if has_name && !has_output {
        return BlockKind::ToolCall;
    }
    BlockKind::Unknown
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Text,
    Image,
    ToolCall,
    ToolResult,
    Reasoning,
    Unknown,
}

fn make_block_spec(kind: BlockKind, block: &Value) -> Option<BlockSpec> {
    let o = block.as_object()?;
    let type_key = if o.contains_key("type") {
        Some("type".to_owned())
    } else if o.contains_key("kind") {
        Some("kind".to_owned())
    } else {
        None
    };
    let type_value = type_key
        .as_deref()
        .and_then(|k| o.get(k))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut spec = BlockSpec {
        type_key,
        type_value,
        id_key: None,
        name_key: None,
        text_key: None,
        args_key: None,
        output_key: None,
        error_key: None,
        data_key: None,
        mime_key: None,
        template: block.clone(),
    };
    match kind {
        BlockKind::Text => {
            spec.text_key =
                find_key_value(o, &["text", "content", "value"]).map(|(k, _)| k.to_owned());
        }
        BlockKind::ToolCall => {
            spec.id_key =
                find_key_value(o, &["id", "callId", "call_id", "tool_use_id", "toolCallId"])
                    .map(|(k, _)| k.to_owned());
            spec.name_key =
                find_key_value(o, &["name", "toolName", "tool"]).map(|(k, _)| k.to_owned());
            spec.args_key = find_key_value(o, &["arguments", "input", "args", "parameters"])
                .map(|(k, _)| k.to_owned());
        }
        BlockKind::ToolResult => {
            spec.id_key = find_key_value(
                o,
                &[
                    "tool_use_id",
                    "toolCallId",
                    "tool_call_id",
                    "callId",
                    "call_id",
                    "id",
                ],
            )
            .map(|(k, _)| k.to_owned());
            spec.output_key = find_key_value(o, &["content", "output", "result", "text", "body"])
                .map(|(k, _)| k.to_owned());
            spec.error_key =
                find_key_value(o, &["is_error", "isError", "error"]).map(|(k, _)| k.to_owned());
        }
        BlockKind::Image => {
            spec.data_key =
                find_key_value(o, &["data", "image", "base64"]).map(|(k, _)| k.to_owned());
            spec.mime_key =
                find_key_value(o, &["mimeType", "mime_type", "media_type", "mediaType"])
                    .map(|(k, _)| k.to_owned());
        }
        _ => {}
    }
    Some(spec)
}

fn make_record_spec(obj: &Map<String, Value>, kind_value: Option<String>) -> Option<RecordSpec> {
    let v = Value::Object(obj.clone());
    let id_path = find_first_key(
        &v,
        &[
            "toolCallId",
            "tool_call_id",
            "tool_use_id",
            "call_id",
            "callId",
            "id",
        ],
    );
    let name_path = find_first_key(&v, &["toolName", "tool_name", "name", "tool"]);
    let args_path = find_first_key(&v, &["arguments", "input", "args", "parameters"]);
    let output_path = find_first_key(&v, &["content", "output", "result", "text", "body"]);
    let error_path = find_first_key(&v, &["isError", "is_error", "error"]);
    Some(RecordSpec {
        kind_value,
        id_path,
        name_path,
        args_path,
        output_path,
        error_path,
        template: Value::Object(obj.clone()),
    })
}

fn key_priority(field: &str, key: &str) -> i64 {
    match field {
        "id" => match key {
            "id" | "uuid" | "uid" => 10,
            "entry_id" | "entryId" | "entry" | "key" => 8,
            "message_id" | "messageId" | "msgId" | "msg_id" => 6,
            _ => 1,
        },
        "parent" => match key {
            "parentId" | "parent_id" | "parentUuid" | "parent" | "inReplyTo" | "in_reply_to"
            | "replyTo" | "reply_to" | "prev" | "previous" | "previousId" | "previous_id" => 10,
            _ => 1,
        },
        "session" => match key {
            "sessionId" | "session_id" | "conversation_id" | "conversationId" | "threadId"
            | "thread_id" | "chatId" | "chat_id" => 10,
            "session" | "conversation" | "thread" => 5,
            _ => 1,
        },
        "timestamp" => match key {
            "timestamp" | "ts" | "time" | "created_at" | "createdAt" | "created" | "date"
            | "datetime" | "occurred_at" | "occurredAt" => 10,
            _ => 1,
        },
        "cwd" => match key {
            "cwd" | "workingDirectory" | "working_directory" | "projectPath" | "directory"
            | "dir" | "root" => 10,
            "project" | "workspace" => 5,
            _ => 1,
        },
        "model" => match key {
            "model" | "modelId" | "model_id" | "modelName" | "model_name" => 10,
            _ => 1,
        },
        "provider" => match key {
            "provider" | "providerId" | "provider_id" | "vendor" | "backend" => 10,
            _ => 1,
        },
        _ => 1,
    }
}

fn select_field_path(
    records: &[&Map<String, Value>],
    field: &str,
    candidate_keys: &[&str],
    require_unique: bool,
    kind_path: &[String],
) -> Option<PathP> {
    let mut stats: HashMap<PathP, (usize, usize, usize, HashSet<String>)> = HashMap::new();
    for rec in records {
        let v = Value::Object((*rec).clone());
        let mut vals = Vec::new();
        let mut prefix = Vec::new();
        leaf_values(&v, &mut prefix, &mut vals, 0);
        let mut seen_paths: HashSet<PathP> = HashSet::new();
        for (p, val) in vals {
            if p == kind_path {
                continue;
            }
            let Some(key) = path_key(&p) else { continue };
            if !candidate_keys.contains(&key) {
                continue;
            }
            let entry = stats.entry(p.clone()).or_default();
            if seen_paths.insert(p.clone()) {
                entry.0 += 1;
            }
            if let Some(s) = val.as_str() {
                entry.1 += 1;
                entry.3.insert(s.to_owned());
            } else if val.is_null() {
                entry.2 += 1;
            }
        }
    }
    let mut best: Option<(i64, PathP)> = None;
    for (path, (present, strings, nulls, uniq)) in stats {
        let key = path_key(&path).unwrap_or("");
        let valid_coverage = strings + nulls;
        if valid_coverage == 0 {
            continue;
        }
        if require_unique {
            if strings == 0 {
                continue;
            }
            let ratio = uniq.len() as f64 / strings as f64;
            if ratio < 0.5 {
                continue;
            }
        }
        let mut score = (present as i64) * 10 + key_priority(field, key) * 20 - path.len() as i64;
        if field == "id" && path.len() == 1 {
            score += 15;
        }
        if field == "parent" && key == "parentUuid" && present == 0 {
            score -= 10;
        }
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, path));
        }
    }
    best.map(|(_, p)| p)
}

fn role_category(v: &str) -> Option<&'static str> {
    match lower(v).as_str() {
        "user" | "human" | "me" | "prompt" | "client" => Some("user"),
        "assistant" | "bot" | "ai" | "model" | "response" | "agent" => Some("assistant"),
        "toolresult" | "tool_result" | "function_result" | "tool" | "tool_response"
        | "tooloutput" | "tool_output" => Some("result"),
        "system" | "developer" | "instructions" | "context" => Some("system"),
        _ => None,
    }
}

fn detect_kind_path(
    records: &[&Map<String, Value>],
) -> Option<(PathP, String, String, Vec<String>)> {
    // path -> category -> (count, actual lowercase value -> count)
    let mut counts: HashMap<PathP, HashMap<&'static str, HashMap<String, usize>>> = HashMap::new();
    for rec in records {
        let v = Value::Object((*rec).clone());
        let mut vals = Vec::new();
        let mut prefix = Vec::new();
        leaf_strings(&v, &mut prefix, &mut vals, 0);
        for (p, s) in vals {
            if let Some(cat) = role_category(&s) {
                *counts
                    .entry(p)
                    .or_default()
                    .entry(cat)
                    .or_default()
                    .entry(lower(&s))
                    .or_insert(0) += 1;
            }
        }
    }
    let mut best: Option<(i64, PathP)> = None;
    for (path, cats) in &counts {
        let u: usize = cats.get("user").map(|m| m.values().sum()).unwrap_or(0);
        let a: usize = cats.get("assistant").map(|m| m.values().sum()).unwrap_or(0);
        if u == 0 || a == 0 {
            continue;
        }
        let mut score = ((u + a) as i64) * 10;
        if path_key(path) == Some("role") || path_key(path) == Some("speaker") {
            score += 30;
        }
        if path.last().is_some_and(|k| k == "type") {
            score += 5;
        }
        score -= path.len() as i64;
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, path.clone()));
        }
    }
    let (_, kind_path) = best?;
    let cats = counts.get(&kind_path)?;
    let pick = |cat: &str| -> Option<String> {
        cats.get(cat)?
            .iter()
            .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
            .map(|(v, _)| v.clone())
    };
    let user_value = pick("user")?;
    let assistant_value = pick("assistant")?;
    let mut result_roles: Vec<String> = cats
        .get("result")
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    result_roles.sort();
    Some((kind_path, user_value, assistant_value, result_roles))
}

fn candidate_content_paths(rec: &Map<String, Value>, kind_path: &[String]) -> Vec<(PathP, i32)> {
    fn walk(
        v: &Value,
        prefix: &mut PathP,
        kind_path: &[String],
        out: &mut Vec<(PathP, i32)>,
        depth: usize,
    ) {
        if depth > 4 {
            return;
        }
        if let Some(o) = v.as_object() {
            for (k, val) in o {
                prefix.push(k.clone());
                if prefix == kind_path {
                    prefix.pop();
                    continue;
                }
                match val {
                    Value::Object(_) => walk(val, prefix, kind_path, out, depth + 1),
                    Value::String(_) | Value::Array(_) => {
                        let key = k.as_str();
                        let kl = lower(key);
                        if !matches!(
                            kl.as_str(),
                            "role"
                                | "type"
                                | "id"
                                | "uuid"
                                | "timestamp"
                                | "ts"
                                | "time"
                                | "parentid"
                                | "parentuuid"
                                | "sessionid"
                                | "session_id"
                                | "cwd"
                                | "model"
                                | "provider"
                                | "name"
                                | "arguments"
                                | "input"
                                | "error"
                                | "iserror"
                        ) {
                            let mut score = 1;
                            match kl.as_str() {
                                "content" => score = 100,
                                "text" => score = 70,
                                "parts" | "body" | "payload" | "blocks" => score = 60,
                                _ => {
                                    if let Value::Array(items) = val
                                        && items.iter().any(|x| {
                                            x.as_object().is_some_and(|o| o.contains_key("type"))
                                        })
                                    {
                                        score = 45;
                                    }
                                }
                            }
                            if kind_path.len() >= 2
                                && prefix[..prefix.len() - 1] == kind_path[..kind_path.len() - 1]
                            {
                                score += 25;
                            }
                            if val.is_array() {
                                score += 5;
                            }
                            out.push((prefix.clone(), score));
                        }
                    }
                    _ => {}
                }
                prefix.pop();
            }
        }
    }
    let mut out = Vec::new();
    let mut prefix = Vec::new();
    walk(
        &Value::Object(rec.clone()),
        &mut prefix,
        kind_path,
        &mut out,
        0,
    );
    out
}

fn detect_content_path(
    records: &[&Map<String, Value>],
    kind_path: &[String],
    user_value: &str,
    assistant_value: &str,
) -> Option<PathP> {
    let mut scores: HashMap<PathP, i64> = HashMap::new();
    let mut counts: HashMap<PathP, usize> = HashMap::new();
    for rec in records {
        let kind = get_path_str(&Value::Object((*rec).clone()), kind_path).map(|s| lower(&s));
        if !matches!(kind.as_deref(), Some(k) if k == user_value || k == assistant_value) {
            continue;
        }
        let spans = candidate_content_paths(rec, kind_path);
        let best_for_rec = spans
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.len().cmp(&a.0.len())));
        if let Some((path, score)) = best_for_rec {
            *scores.entry(path.clone()).or_insert(0) += score as i64;
            *counts.entry(path).or_insert(0) += 1;
        }
    }
    scores
        .into_iter()
        .max_by(|a, b| {
            a.1.cmp(&b.1)
                .then_with(|| counts[&a.0].cmp(&counts[&b.0]))
                .then_with(|| b.0.len().cmp(&a.0.len()))
        })
        .map(|(p, _)| p)
}

type HeaderFields = (
    Vec<PathP>,
    Option<PathP>,
    Option<PathP>,
    Option<TimeStyle>,
    Option<PathP>,
);

fn header_field_paths(header: &Map<String, Value>) -> HeaderFields {
    let v = Value::Object(header.clone());
    let id_paths: Vec<PathP> = {
        let mut vals = Vec::new();
        let mut prefix = Vec::new();
        leaf_values(&v, &mut prefix, &mut vals, 0);
        vals.into_iter()
            .filter(|(p, val)| {
                p.len() <= 2
                    && path_key(p).is_some_and(|k| {
                        matches!(
                            k,
                            "id" | "uid"
                                | "session_id"
                                | "sessionId"
                                | "uuid"
                                | "thread_id"
                                | "conversation_id"
                                | "conversationId"
                        )
                    })
                    && val.is_string()
            })
            .map(|(p, _)| p)
            .collect()
    };
    let cwd_path = find_first_key(
        &v,
        &[
            "cwd",
            "workingDirectory",
            "working_directory",
            "projectPath",
            "project",
            "directory",
            "dir",
        ],
    );
    let ts_path = find_first_key(
        &v,
        &[
            "timestamp",
            "ts",
            "time",
            "created_at",
            "createdAt",
            "created",
            "date",
            "datetime",
        ],
    );
    let ts_style = ts_path
        .as_deref()
        .and_then(|p| get_path(&v, p))
        .and_then(classify_time);
    let title_path = find_first_key(&v, &["title", "name", "thread_name", "threadName"]);
    (id_paths, cwd_path, ts_path, ts_style, title_path)
}

/// Infer a generic schema from sampled records.
pub fn infer_schema(records: &[Map<String, Value>]) -> Result<GenericSchema, ConvertError> {
    if records.is_empty() {
        return Err(ConvertError::Usage(
            "cannot infer a session schema: no JSONL records found".into(),
        ));
    }
    let refs: Vec<&Map<String, Value>> = records.iter().collect();
    let (kind_path, user_value, assistant_value, result_role_values) = detect_kind_path(&refs)
        .ok_or_else(|| {
            ConvertError::Usage(
                "cannot infer a session schema: no user/assistant role or type field found".into(),
            )
        })?;
    let content_path = detect_content_path(&refs, &kind_path, &user_value, &assistant_value)
        .ok_or_else(|| {
            ConvertError::Usage(
                "cannot infer a session schema: no message content/text field found".into(),
            )
        })?;

    let message_records: Vec<&Map<String, Value>> = refs
        .iter()
        .copied()
        .filter(|r| {
            get_path_str(&Value::Object((*r).clone()), &kind_path)
                .map(|s| lower(&s))
                .is_some_and(|k| k == user_value || k == assistant_value)
        })
        .collect();

    // Header record: a non-message record with a known session/header shape.
    let mut header: Option<Map<String, Value>> = None;
    for rec in &refs {
        let kind = get_path_str(&Value::Object((*rec).clone()), &kind_path).map(|s| lower(&s));
        if matches!(kind.as_deref(), Some(k) if k == user_value || k == assistant_value) {
            continue;
        }
        let ty = rec
            .get("type")
            .and_then(Value::as_str)
            .map(lower)
            .unwrap_or_default();
        let has_cwd = contains_any_key(
            rec,
            &[
                "cwd",
                "workingDirectory",
                "working_directory",
                "projectPath",
                "directory",
                "dir",
            ],
        );
        let has_session_keys = contains_any_key(rec, &["session_id", "sessionId", "uuid", "uid"]);
        let type_header = (ty.contains("session") || ty.contains("header") || ty.contains("meta"))
            && contains_any_key(rec, &["id", "uid", "session_id", "sessionId", "cwd"]);
        if has_cwd || type_header || (has_session_keys && rec.contains_key("cwd")) {
            header = Some((*rec).clone());
            break;
        }
    }
    let (
        header_id_paths,
        header_cwd_path,
        header_timestamp_path,
        header_timestamp_style,
        header_title_path,
    ) = match &header {
        Some(h) => header_field_paths(h),
        None => (Vec::new(), None, None, None, None),
    };
    let header_value = header.map(Value::Object);

    // Identity and metadata fields on message records.
    let id_path = select_field_path(
        &message_records,
        "id",
        &[
            "id",
            "uuid",
            "uid",
            "key",
            "entry_id",
            "entryId",
            "entry",
            "message_id",
            "messageId",
            "msgId",
            "msg_id",
        ],
        true,
        &kind_path,
    );
    let parent_path = select_field_path(
        &message_records,
        "parent",
        &[
            "parentId",
            "parent_id",
            "parentUuid",
            "parent",
            "inReplyTo",
            "in_reply_to",
            "replyTo",
            "reply_to",
            "prev",
            "previous",
            "previousId",
            "previous_id",
        ],
        false,
        &kind_path,
    );
    let session_id_path = select_field_path(
        &message_records,
        "session",
        &[
            "sessionId",
            "session_id",
            "conversation_id",
            "conversationId",
            "threadId",
            "thread_id",
            "chatId",
            "chat_id",
            "session",
            "conversation",
            "thread",
        ],
        false,
        &kind_path,
    );
    let timestamp_path = select_field_path(
        &message_records,
        "timestamp",
        &[
            "timestamp",
            "ts",
            "time",
            "created_at",
            "createdAt",
            "created",
            "date",
            "datetime",
            "occurred_at",
            "occurredAt",
        ],
        false,
        &kind_path,
    )
    .filter(|p| {
        message_records.iter().any(|r| {
            get_path(&Value::Object((*r).clone()), p)
                .and_then(classify_time)
                .is_some()
        })
    });
    let timestamp_style = timestamp_path.as_deref().and_then(|p| {
        message_records
            .iter()
            .find_map(|r| get_path(&Value::Object((*r).clone()), p).and_then(classify_time))
    });
    // Secondary nested timestamp (e.g. message.timestamp in ms next to an ISO entry timestamp).
    let mut all_ts_paths: Vec<PathP> = Vec::new();
    {
        let mut vals = Vec::new();
        let mut prefix = Vec::new();
        for rec in &message_records {
            leaf_values(&Value::Object((*rec).clone()), &mut prefix, &mut vals, 0);
        }
        for (p, val) in &vals {
            if path_key(p).is_some_and(|k| {
                matches!(
                    k,
                    "timestamp" | "ts" | "time" | "created" | "created_at" | "createdAt" | "date"
                )
            }) && classify_time(val).is_some()
                && Some(p) != timestamp_path.as_ref()
                && !all_ts_paths.contains(p)
            {
                all_ts_paths.push(p.clone());
            }
        }
    }
    let message_timestamp_path = all_ts_paths.into_iter().next();
    let message_timestamp_style = message_timestamp_path.as_deref().and_then(|p| {
        message_records
            .iter()
            .find_map(|r| get_path(&Value::Object((*r).clone()), p).and_then(classify_time))
    });
    let cwd_path = select_field_path(
        &message_records,
        "cwd",
        &[
            "cwd",
            "workingDirectory",
            "working_directory",
            "projectPath",
            "project",
            "workspace",
            "directory",
            "dir",
            "root",
        ],
        false,
        &kind_path,
    );
    let model_path = select_field_path(
        &message_records,
        "model",
        &["model", "modelId", "model_id", "modelName", "model_name"],
        false,
        &kind_path,
    );
    let provider_path = select_field_path(
        &message_records,
        "provider",
        &["provider", "providerId", "provider_id", "vendor", "backend"],
        false,
        &kind_path,
    );

    // Extra id-like nested paths for template sanitization (e.g. message.id).
    let mut extra_id_paths: Vec<PathP> = Vec::new();
    {
        let mut vals = Vec::new();
        let mut prefix = Vec::new();
        for rec in &message_records {
            leaf_values(&Value::Object((*rec).clone()), &mut prefix, &mut vals, 0);
        }
        for (p, val) in vals {
            if val.is_string()
                && p.len() > 1
                && path_key(&p).is_some_and(|k| {
                    matches!(k, "id" | "uuid" | "uid" | "messageId" | "message_id")
                })
                && Some(&p) != id_path.as_ref()
                && Some(&p) != session_id_path.as_ref()
                && Some(&p) != parent_path.as_ref()
                && !extra_id_paths.contains(&p)
            {
                extra_id_paths.push(p);
            }
        }
    }

    // Inspect content blocks and classify tool/text/image templates.
    let mut text_block: Option<BlockSpec> = None;
    let mut image_block: Option<BlockSpec> = None;
    let mut tool_call_block: Option<BlockSpec> = None;
    let mut tool_result_block: Option<BlockSpec> = None;
    let mut reasoning_block_types: Vec<String> = Vec::new();
    let mut templates = GenericTemplates {
        header: header_value.clone(),
        ..GenericTemplates::default()
    };
    let mut record_tool_call: Option<RecordSpec> = None;
    let mut record_tool_result: Option<RecordSpec> = None;

    for rec in records {
        let v = Value::Object(rec.clone());
        let kind = get_path_str(&v, &kind_path).map(|s| lower(&s));
        let is_user = kind.as_deref() == Some(user_value.as_str());
        let is_assistant = kind.as_deref() == Some(assistant_value.as_str());
        let is_result_role = kind
            .as_deref()
            .is_some_and(|k| result_role_values.iter().any(|r| r == k));
        let content = get_path(&v, &content_path);
        if is_user || is_assistant {
            if let Some(c) = content {
                match c {
                    Value::Array(blocks) => {
                        for b in blocks {
                            let Some(bo) = b.as_object() else { continue };
                            match classify_block(b) {
                                BlockKind::Text => {
                                    if text_block.is_none()
                                        && let Some(spec) = make_block_spec(BlockKind::Text, b)
                                    {
                                        text_block = Some(spec);
                                    }
                                }
                                BlockKind::Image => {
                                    if image_block.is_none()
                                        && let Some(spec) = make_block_spec(BlockKind::Image, b)
                                    {
                                        image_block = Some(spec);
                                    }
                                }
                                BlockKind::ToolCall => {
                                    if tool_call_block.is_none()
                                        && let Some(spec) = make_block_spec(BlockKind::ToolCall, b)
                                    {
                                        tool_call_block = Some(spec);
                                    }
                                    if is_assistant && templates.assistant_tool_call.is_none() {
                                        templates.assistant_tool_call =
                                            Some(Value::Object(rec.clone()));
                                    }
                                }
                                BlockKind::ToolResult => {
                                    if tool_result_block.is_none()
                                        && let Some(spec) =
                                            make_block_spec(BlockKind::ToolResult, b)
                                    {
                                        tool_result_block = Some(spec);
                                    }
                                    if templates.tool_result_block_record.is_none() {
                                        templates.tool_result_block_record =
                                            Some(Value::Object(rec.clone()));
                                    }
                                }
                                BlockKind::Reasoning => {
                                    if let Some(ty) = bo
                                        .get("type")
                                        .or_else(|| bo.get("kind"))
                                        .and_then(Value::as_str)
                                        .map(lower)
                                        && !reasoning_block_types.contains(&ty)
                                    {
                                        reasoning_block_types.push(ty);
                                    }
                                }
                                BlockKind::Unknown => {}
                            }
                        }
                        // Record templates for user/assistant messages.
                        let has_text = blocks.iter().any(|b| classify_block(b) == BlockKind::Text)
                            || matches!(c, Value::String(s) if !s.trim().is_empty());
                        if is_user && templates.user.is_none() && has_text {
                            templates.user = Some(Value::Object(rec.clone()));
                        }
                        if is_assistant && templates.assistant.is_none() && has_text {
                            templates.assistant = Some(Value::Object(rec.clone()));
                        }
                    }
                    Value::String(s) if !s.trim().is_empty() => {
                        if is_user && templates.user.is_none() {
                            templates.user = Some(Value::Object(rec.clone()));
                        }
                        if is_assistant && templates.assistant.is_none() {
                            templates.assistant = Some(Value::Object(rec.clone()));
                        }
                    }
                    _ => {}
                }
            }
        } else if is_result_role {
            if templates.tool_result_record.is_none() {
                let spec = make_record_spec(rec, kind.clone());
                record_tool_result = spec;
                templates.tool_result_record = Some(Value::Object(rec.clone()));
            }
        } else {
            // Record-level tool call / result in non-message records.
            let ty = kind.clone().unwrap_or_default();
            let name_key_found = contains_any_key(rec, &["name", "toolName", "tool"]);
            let args_found = contains_any_key(rec, &["arguments", "input", "args", "parameters"]);
            let output_found =
                contains_any_key(rec, &["output", "result", "content", "text", "body"]);
            let id_found = contains_any_key(
                rec,
                &[
                    "call_id",
                    "callId",
                    "tool_call_id",
                    "tool_use_id",
                    "toolCallId",
                    "id",
                ],
            );
            if name_key_found && args_found && !output_found && record_tool_call.is_none() {
                record_tool_call = make_record_spec(rec, Some(ty));
            } else if id_found
                && output_found
                && (ty.contains("result") || ty.contains("output") || ty.contains("tool"))
                && record_tool_result.is_none()
            {
                record_tool_result = make_record_spec(rec, Some(ty));
                templates.tool_result_record = Some(Value::Object(rec.clone()));
            }
        }
    }

    // If role-based results exist but content was only text blocks, make sure the template
    // and spec point at the result fields.
    if templates.tool_result_record.is_none() && record_tool_result.is_some() {
        templates.tool_result_record = record_tool_result.as_ref().map(|s| s.template.clone());
    }
    if let Some(spec) = &record_tool_result
        && templates.tool_result_block_record.is_none()
        && let Some(content) = get_path(&spec.template, &content_path)
        && content
            .as_array()
            .is_some_and(|b| b.iter().any(|x| classify_block(x) == BlockKind::ToolResult))
    {
        templates.tool_result_block_record = Some(spec.template.clone());
    }

    if templates.user.is_none() {
        return Err(ConvertError::Usage(
            "cannot infer a session schema: no user message record sample found in the target directory"
                .into(),
        ));
    }
    if templates.assistant.is_none() {
        // Allow an assistant tool-call-only sample as the record shape when no text sample exists.
        templates.assistant = templates.assistant_tool_call.clone();
    }
    if templates.assistant.is_none() {
        return Err(ConvertError::Usage(
            "cannot infer a session schema: no assistant message record sample found in the target directory"
                .into(),
        ));
    }

    let id_style = id_path
        .as_deref()
        .map(|p| {
            let mut shorts = 0usize;
            let mut uuids = 0usize;
            let mut total = 0usize;
            for rec in &message_records {
                if let Some(s) = get_path(&Value::Object((*rec).clone()), p).and_then(Value::as_str)
                {
                    total += 1;
                    if s.len() == 8 && s.chars().all(|c| c.is_ascii_hexdigit()) {
                        shorts += 1;
                    }
                    if Uuid::parse_str(s).is_ok() {
                        uuids += 1;
                    }
                }
            }
            let _ = (uuids, total);
            if total > 0 && shorts == total {
                IdStyle::Short8
            } else {
                IdStyle::Uuid
            }
        })
        .unwrap_or(IdStyle::Uuid);

    let mut markers = Vec::new();
    markers.push(format!(
        "kind@{} = {}|{}",
        if kind_path.is_empty() {
            "/".to_owned()
        } else {
            format!("/{}", kind_path.join("/"))
        },
        user_value,
        assistant_value
    ));
    markers.push(format!("content@/{}", content_path.join("/")));
    if text_block.is_some() {
        markers.push("text blocks".into());
    }
    if tool_call_block.is_some() || record_tool_call.is_some() {
        markers.push("tool calls".into());
    }
    if tool_result_block.is_some() || record_tool_result.is_some() {
        markers.push("tool results".into());
    }
    if image_block.is_some() {
        markers.push("image blocks".into());
    }
    if header_value.is_some() {
        markers.push("session header".into());
    }
    if parent_path.is_some() {
        markers.push("parent chain".into());
    }
    if id_path.is_some() {
        markers.push("record ids".into());
    }
    markers.push(format!(
        "timestamps {}",
        match timestamp_style {
            Some(TimeStyle::Iso) => "iso",
            Some(TimeStyle::EpochMs) => "epoch_ms",
            None => "absent",
        }
    ));

    Ok(GenericSchema {
        markers,
        kind_path,
        user_value,
        assistant_value,
        result_role_values,
        content_path,
        id_path,
        extra_id_paths,
        parent_path,
        session_id_path,
        timestamp_path,
        timestamp_style,
        message_timestamp_path,
        message_timestamp_style,
        cwd_path,
        model_path,
        provider_path,
        id_style,
        header_id_paths,
        header_cwd_path,
        header_timestamp_path,
        header_timestamp_style,
        header_title_path,
        text_block,
        image_block,
        tool_call_block,
        tool_result_block,
        record_tool_call,
        record_tool_result,
        reasoning_block_types,
        templates,
    })
}

/// Infer target file naming / nesting from sampled files and the inferred schema.
pub fn infer_layout(
    schema: &GenericSchema,
    root: &Path,
    samples: &[(PathBuf, Vec<Map<String, Value>>)],
) -> Result<LayoutInfo, ConvertError> {
    let mut ext = "jsonl".to_owned();
    let mut parents: Vec<String> = Vec::new();
    let mut file_names: Vec<String> = Vec::new();
    let mut observations: Vec<(Option<String>, String)> = Vec::new();
    for (path, recs) in samples {
        let rel = path.strip_prefix(root).unwrap_or(path);
        let comps: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if let Some(name) = comps.last() {
            file_names.push(name.clone());
            if let Some((_, e)) = name.rsplit_once('.') {
                ext = e.to_owned();
            }
        }
        let parent = if comps.len() <= 1 {
            String::new()
        } else {
            comps[..comps.len() - 1].join("/")
        };
        if !parents.contains(&parent) {
            parents.push(parent.clone());
        }
        // Extract sample cwd/id with the generic schema's paths.
        let mut cwd = None;
        let mut id = None;
        for rec in recs {
            let v = Value::Object(rec.clone());
            if cwd.is_none() {
                if let Some(p) = schema.header_cwd_path.as_deref() {
                    cwd = get_path_str(&v, p).and_then(|s| jld_sessions::clean_path(&s));
                }
                if cwd.is_none()
                    && let Some(p) = schema.cwd_path.as_deref()
                {
                    cwd = get_path_str(&v, p).and_then(|s| jld_sessions::clean_path(&s));
                }
            }
            if id.is_none() {
                if let Some(p) = schema.id_path.as_deref() {
                    id = get_path_str(&v, p);
                }
                if id.is_none()
                    && let Some(hp) = schema.header_id_paths.first()
                {
                    id = get_path_str(&v, hp);
                }
            }
        }
        observations.push((cwd, parent));
    }
    let nested = parents.iter().any(|p| !p.is_empty());
    let naming = observations
        .iter()
        .zip(file_names.iter())
        .find_map(|((_, _), name)| {
            let obs = observations.iter().find(|(c, _)| c.is_some())?;
            let _ = obs;
            Some(name.clone())
        });
    let _ = naming;
    // Filename pattern: replace observed session id with {id} when present.
    let mut filename_pattern = format!("{{id}}.{ext}");
    for (idx, (_, _)) in observations.iter().enumerate() {
        let name = file_names.get(idx);
        let seq_id = samples.get(idx).and_then(|(_, recs)| {
            recs.iter().find_map(|rec| {
                let v = Value::Object(rec.clone());
                if let Some(hp) = schema.header_id_paths.first() {
                    get_path_str(&v, hp)
                } else {
                    None
                }
                .or_else(|| schema.id_path.as_deref().and_then(|p| get_path_str(&v, p)))
            })
        });
        if let (Some(name), Some(id)) = (name, seq_id.clone())
            && !id.is_empty()
            && let Some(replaced) = name.strip_prefix(&id).map(|rest| format!("{{id}}{rest}"))
        {
            filename_pattern = replaced;
            break;
        }
        if let (Some(name), Some(id)) = (name, seq_id.clone())
            && !id.is_empty()
            && name.contains(&id)
        {
            filename_pattern = name.replace(&id, "{id}");
            break;
        }
    }

    // Learn a cwd -> project directory slug transform from samples, if any.
    let mut slug_transform = None;
    let observations_cwd: Vec<(String, String)> = observations
        .iter()
        .filter_map(|(cwd, parent)| cwd.clone().map(|c| (c, parent.clone())))
        .collect();
    if !observations_cwd.is_empty() && nested {
        for candidate in [
            SlugTransform::Claude,
            SlugTransform::Pi,
            SlugTransform::SlashToDash,
            SlugTransform::SlashToUnderscore,
            SlugTransform::RawCwd,
        ] {
            if observations_cwd
                .iter()
                .all(|(cwd, parent)| transform_slug(&candidate, cwd) == *parent)
            {
                slug_transform = Some(candidate);
                break;
            }
        }
    }
    let project_dirs = observations_cwd;
    let description = if nested {
        "<project-dir>/<filename>".to_owned()
    } else {
        "<filename>".to_owned()
    };
    Ok(LayoutInfo {
        root: root.to_path_buf(),
        nesting: if nested {
            Nesting::Generic
        } else {
            Nesting::Direct
        },
        extension: ext,
        project_dirs,
        slug_transform,
        filename_pattern,
        description,
    })
}

fn transform_slug(transform: &SlugTransform, cwd: &str) -> String {
    match transform {
        SlugTransform::Claude => jld_sessions::claude::project_dir_slug(cwd),
        SlugTransform::Pi => jld_sessions::pi::session_dir_slug(cwd),
        SlugTransform::SlashToDash => cwd.trim_start_matches('/').replace('/', "-"),
        SlugTransform::SlashToUnderscore => cwd.trim_start_matches('/').replace('/', "_"),
        SlugTransform::RawCwd => cwd.trim_start_matches('/').to_owned(),
    }
}

/// Target path for a generic layout.
pub fn target_path(
    layout: &LayoutInfo,
    cwd: &str,
    session_id: &str,
    _start_ms: i64,
    _title: Option<&str>,
) -> PathBuf {
    let filename = layout.filename_pattern.replace("{id}", session_id);
    let dir = match layout.nesting {
        Nesting::Generic => {
            if let Some((_, rel)) = layout.project_dirs.iter().find(|(c, _)| c == cwd) {
                Some(layout.root.join(rel))
            } else {
                layout
                    .slug_transform
                    .as_ref()
                    .map(|t| layout.root.join(transform_slug(t, cwd)))
            }
        }
        _ => None,
    };
    dir.unwrap_or_else(|| layout.root.clone()).join(filename)
}

fn extract_images_from_blocks(
    schema: &GenericSchema,
    blocks: &[Value],
    include: bool,
    stats: &mut SourceStats,
) -> Vec<ImageData> {
    let mut out = Vec::new();
    for b in blocks {
        if classify_block(b) != BlockKind::Image {
            continue;
        }
        let Some(bo) = b.as_object() else { continue };
        let data = schema
            .image_block
            .as_ref()
            .and_then(|s| s.data_key.as_deref())
            .and_then(|k| bo.get(k))
            .and_then(Value::as_str)
            .unwrap_or("");
        let mime = schema
            .image_block
            .as_ref()
            .and_then(|s| s.mime_key.as_deref())
            .and_then(|k| bo.get(k))
            .and_then(Value::as_str)
            .unwrap_or("image/png");
        if data.is_empty() {
            stats.dropped_images += 1;
            continue;
        }
        if include {
            out.push(ImageData {
                media_type: mime.to_owned(),
                data: data.to_owned(),
            });
        } else {
            out.push(ImageData {
                media_type: mime.to_owned(),
                data: String::new(),
            });
        }
    }
    out
}

/// Read a generic session file using an inferred schema.
pub fn read_session(
    schema: &GenericSchema,
    path: &Path,
    include_images: bool,
) -> Result<Transcript, ConvertError> {
    let mut stats = SourceStats::default();
    let mut raw: Vec<Map<String, Value>> = Vec::new();
    util::for_each_line(path, |_, obj| match obj {
        Some(o) => raw.push(o),
        None => stats.malformed_lines += 1,
    })?;
    read_records(schema, &raw, path, include_images, &mut stats)
}

fn read_records(
    schema: &GenericSchema,
    records: &[Map<String, Value>],
    path: &Path,
    include_images: bool,
    stats: &mut SourceStats,
) -> Result<Transcript, ConvertError> {
    let mut info = SessionInfo {
        format: "inferred".to_owned(),
        id: path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("session")
            .to_owned(),
        path: path.to_path_buf(),
        updated_at: util::mtime_ms(path).map(format_rfc3339_millis),
        updated_ms: util::mtime_ms(path),
        ..SessionInfo::default()
    };
    let mut items: Vec<Item> = Vec::new();
    let mut first_user: Option<String> = None;
    let mut created_ms: Option<i64> = None;
    let mut model: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut title: Option<String> = None;
    let mut started_at: Option<String> = None;

    for rec in records {
        let v = Value::Object(rec.clone());
        // Header/metadata record (no message role).
        let kind = get_path_str(&v, &schema.kind_path).map(|s| lower(&s));
        let is_user = kind.as_deref() == Some(schema.user_value.as_str());
        let is_assistant = kind.as_deref() == Some(schema.assistant_value.as_str());
        let is_result_role = kind
            .as_deref()
            .is_some_and(|k| schema.result_role_values.iter().any(|r| r == k));
        if !is_user && !is_assistant && !is_result_role {
            let mut is_tool_result = false;
            if let Some(spec) = &schema.record_tool_result
                && (spec.kind_value.as_deref() == kind.as_deref()
                    || (spec.id_path.is_some() && spec.output_path.is_some()))
                && spec
                    .id_path
                    .as_deref()
                    .and_then(|p| get_path(&v, p))
                    .is_some()
            {
                is_tool_result = true;
                emit_record_result(schema, spec, rec, &v, include_images, stats, &mut items);
            }
            if is_tool_result {
                continue;
            }
            if let Some(spec) = &schema.record_tool_call
                && (spec.kind_value.as_deref() == kind.as_deref()
                    || (spec.name_path.is_some() && spec.args_path.is_some()))
                && spec
                    .name_path
                    .as_deref()
                    .and_then(|p| get_path(&v, p))
                    .is_some()
            {
                let call_id = spec
                    .id_path
                    .as_deref()
                    .and_then(|p| get_path(&v, p))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("call_{}", Uuid::new_v4().simple()));
                let name = spec
                    .name_path
                    .as_deref()
                    .and_then(|p| get_path(&v, p))
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_owned();
                let input = spec
                    .args_path
                    .as_deref()
                    .and_then(|p| get_path(&v, p))
                    .map(parse_input_value)
                    .unwrap_or_else(|| json!({}));
                items.push(Item {
                    time_ms: schema
                        .timestamp_path
                        .as_deref()
                        .and_then(|p| get_path(&v, p))
                        .and_then(value_time_ms),
                    model: None,
                    provider: None,
                    kind: ItemKind::ToolCall {
                        call_id,
                        name,
                        input,
                    },
                });
                continue;
            }
            // Header fields.
            if let Some(p) = schema.header_cwd_path.as_deref()
                && info.cwd.is_none()
            {
                info.cwd = get_path_str(&v, p).and_then(|s| jld_sessions::clean_path(&s));
            }
            if info.cwd.is_none()
                && let Some(p) = schema.cwd_path.as_deref()
            {
                info.cwd = get_path_str(&v, p).and_then(|s| jld_sessions::clean_path(&s));
            }
            for p in &schema.header_id_paths {
                if let Some(id) = get_path_str(&v, p) {
                    info.id = id;
                    break;
                }
            }
            if schema.header_id_paths.is_empty()
                && let Some(p) = schema.session_id_path.as_deref()
                && let Some(id) = get_path_str(&v, p)
            {
                info.id = id;
            }
            if started_at.is_none() {
                started_at = schema
                    .header_timestamp_path
                    .as_deref()
                    .and_then(|p| get_path(&v, p))
                    .and_then(|val| {
                        created_ms = value_time_ms(val);
                        val.as_str().map(str::to_owned)
                    });
            }
            if title.is_none()
                && let Some(p) = schema.header_title_path.as_deref()
                && let Some(t) = get_path_str(&v, p)
                && !t.trim().is_empty()
            {
                title = Some(t);
            }
            stats.bookkeeping += 1;
            continue;
        }
        if let Some(p) = schema.session_id_path.as_deref()
            && let Some(id) = get_path_str(&v, p)
        {
            info.id = id;
        }
        if let Some(p) = schema.cwd_path.as_deref()
            && let Some(s) = get_path_str(&v, p).and_then(|s| jld_sessions::clean_path(&s))
        {
            info.cwd = Some(s);
        }
        let t = schema
            .timestamp_path
            .as_deref()
            .and_then(|p| get_path(&v, p))
            .and_then(value_time_ms)
            .or_else(|| {
                schema
                    .message_timestamp_path
                    .as_deref()
                    .and_then(|p| get_path(&v, p))
                    .and_then(value_time_ms)
            });
        if created_ms.is_none() {
            created_ms = t;
        }
        let item_model = schema
            .model_path
            .as_deref()
            .and_then(|p| get_path_str(&v, p));
        let item_provider = schema
            .provider_path
            .as_deref()
            .and_then(|p| get_path_str(&v, p));
        if item_model.is_some() {
            model = item_model.clone();
        }
        if item_provider.is_some() {
            provider = item_provider.clone();
        }
        if is_result_role {
            if let Some(spec) = &schema.record_tool_result {
                emit_record_result(schema, spec, rec, &v, include_images, stats, &mut items);
            } else {
                stats.unsupported_content += 1;
            }
            continue;
        }
        let content = get_path(&v, &schema.content_path);
        if is_user {
            if let Some(c) = content {
                match c {
                    Value::String(s) => {
                        if !s.trim().is_empty() {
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
                        }
                    }
                    Value::Array(blocks) => {
                        let mut texts: Vec<String> = Vec::new();
                        let mut images: Vec<ImageData> = Vec::new();
                        for b in blocks {
                            let Some(bo) = b.as_object() else {
                                stats.unsupported_content += 1;
                                continue;
                            };
                            match classify_block(b) {
                                BlockKind::Text => {
                                    if let Some((_, val)) =
                                        find_key_value(bo, &["text", "content", "value"])
                                        && let Some(s) = val.as_str()
                                    {
                                        texts.push(s.to_owned());
                                    }
                                }
                                BlockKind::Image => {
                                    let img = extract_images_from_blocks(
                                        schema,
                                        std::slice::from_ref(b),
                                        include_images,
                                        stats,
                                    );
                                    images.extend(img);
                                }
                                BlockKind::ToolResult => {
                                    if let Some(spec) = &schema.tool_result_block {
                                        emit_block_result(
                                            spec,
                                            b,
                                            &mut items,
                                            t,
                                            stats,
                                            include_images,
                                            &mut Vec::new(),
                                            &mut Vec::new(),
                                        );
                                    }
                                }
                                BlockKind::Reasoning => stats.reasoning += 1,
                                _ => stats.unsupported_content += 1,
                            }
                        }
                        let joined: Vec<String> =
                            texts.into_iter().filter(|x| !x.trim().is_empty()).collect();
                        let text = (!joined.is_empty()).then(|| joined.join("\n\n"));
                        if text.is_some() || !images.is_empty() {
                            if let Some(txt) = text.as_deref()
                                && first_user.is_none()
                            {
                                first_user = Some(util::truncate_title(txt, 80));
                            }
                            items.push(Item {
                                time_ms: t,
                                model: None,
                                provider: None,
                                kind: ItemKind::User { text, images },
                            });
                        }
                    }
                    _ => {}
                }
            } else {
                stats.unsupported_content += 1;
            }
        } else {
            // Assistant message.
            let mut texts: Vec<String> = Vec::new();
            let flush = |texts: &mut Vec<String>, items: &mut Vec<Item>| {
                let joined: Vec<String> =
                    texts.drain(..).filter(|x| !x.trim().is_empty()).collect();
                if !joined.is_empty() {
                    items.push(Item {
                        time_ms: t,
                        model: item_model.clone(),
                        provider: item_provider.clone(),
                        kind: ItemKind::Assistant {
                            text: joined.join("\n\n"),
                        },
                    });
                }
            };
            match content {
                Some(Value::String(s)) => {
                    if !s.trim().is_empty() {
                        items.push(Item {
                            time_ms: t,
                            model: item_model.clone(),
                            provider: item_provider.clone(),
                            kind: ItemKind::Assistant { text: s.clone() },
                        });
                    }
                }
                Some(Value::Array(blocks)) => {
                    for b in blocks {
                        let Some(bo) = b.as_object() else {
                            stats.unsupported_content += 1;
                            continue;
                        };
                        match classify_block(b) {
                            BlockKind::Text => {
                                if let Some((_, val)) =
                                    find_key_value(bo, &["text", "content", "value"])
                                    && let Some(s) = val.as_str()
                                {
                                    texts.push(s.to_owned());
                                }
                            }
                            BlockKind::ToolCall => {
                                flush(&mut texts, &mut items);
                                let call_id = schema
                                    .tool_call_block
                                    .as_ref()
                                    .and_then(|s| s.id_key.as_deref())
                                    .and_then(|k| bo.get(k))
                                    .and_then(Value::as_str)
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| format!("call_{}", Uuid::new_v4().simple()));
                                let name = schema
                                    .tool_call_block
                                    .as_ref()
                                    .and_then(|s| s.name_key.as_deref())
                                    .and_then(|k| bo.get(k))
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool")
                                    .to_owned();
                                let input = schema
                                    .tool_call_block
                                    .as_ref()
                                    .and_then(|s| s.args_key.as_deref())
                                    .and_then(|k| bo.get(k))
                                    .map(parse_input_value)
                                    .unwrap_or_else(|| json!({}));
                                items.push(Item {
                                    time_ms: t,
                                    model: item_model.clone(),
                                    provider: item_provider.clone(),
                                    kind: ItemKind::ToolCall {
                                        call_id,
                                        name,
                                        input,
                                    },
                                });
                            }
                            BlockKind::ToolResult => {
                                flush(&mut texts, &mut items);
                                if let Some(spec) = &schema.tool_result_block {
                                    emit_block_result(
                                        spec,
                                        b,
                                        &mut items,
                                        t,
                                        stats,
                                        include_images,
                                        &mut Vec::new(),
                                        &mut Vec::new(),
                                    );
                                }
                            }
                            BlockKind::Image => stats.dropped_images += 1,
                            BlockKind::Reasoning => stats.reasoning += 1,
                            BlockKind::Unknown => stats.unsupported_content += 1,
                        }
                    }
                    flush(&mut texts, &mut items);
                }
                _ => {}
            }
        }
    }
    if items.is_empty() {
        return Err(ConvertError::Format(format!(
            "{} contains no convertible conversation entries under the inferred schema",
            path.display()
        )));
    }
    info.model = model;
    info.provider = provider;
    info.title = title.or(first_user);
    info.started_at = started_at.or_else(|| created_ms.map(format_rfc3339_millis));
    info.last_activity_at = items
        .iter()
        .filter_map(|i| i.time_ms)
        .max()
        .map(format_rfc3339_millis);
    Ok(Transcript {
        info,
        created_ms,
        items,
        stats: stats.clone(),
    })
}

fn parse_input_value(v: &Value) -> Value {
    match v {
        Value::Object(_) => v.clone(),
        Value::String(s) => match serde_json::from_str::<Value>(s) {
            Ok(x @ Value::Object(_)) => x,
            _ => json!({ "input": s }),
        },
        Value::Null => json!({}),
        other => json!({ "input": other }),
    }
}

fn result_output_text(spec: &RecordSpec, v: &Value) -> (String, Vec<Value>) {
    let content = spec
        .output_path
        .as_deref()
        .and_then(|p| get_path(v, p))
        .cloned()
        .unwrap_or(Value::Null);
    match &content {
        Value::String(s) => (s.clone(), Vec::new()),
        Value::Array(blocks) => {
            let mut texts = Vec::new();
            for b in blocks {
                let Some(o) = b.as_object() else { continue };
                if classify_block(&Value::Object(o.clone())) == BlockKind::Text
                    && let Some((_, val)) = find_key_value(o, &["text", "content", "value"])
                    && let Some(s) = val.as_str()
                {
                    texts.push(s.to_owned());
                }
            }
            (texts.join("\n\n"), blocks.clone())
        }
        _ => (String::new(), Vec::new()),
    }
}

fn result_images(
    schema: &GenericSchema,
    blocks: &[Value],
    include: bool,
    stats: &mut SourceStats,
) -> Vec<ImageData> {
    extract_images_from_blocks(schema, blocks, include, stats)
}

fn emit_record_result(
    schema: &GenericSchema,
    spec: &RecordSpec,
    _rec: &Map<String, Value>,
    v: &Value,
    include_images: bool,
    stats: &mut SourceStats,
    items: &mut Vec<Item>,
) {
    let call_id = spec
        .id_path
        .as_deref()
        .and_then(|p| get_path(v, p))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let (output, blocks) = result_output_text(spec, v);
    let images = result_images(schema, &blocks, include_images, stats);
    let is_error = spec
        .error_path
        .as_deref()
        .and_then(|p| get_path(v, p))
        .and_then(Value::as_bool);
    let t = schema
        .timestamp_path
        .as_deref()
        .and_then(|p| get_path(v, p))
        .and_then(value_time_ms)
        .or_else(|| {
            schema
                .message_timestamp_path
                .as_deref()
                .and_then(|p| get_path(v, p))
                .and_then(value_time_ms)
        });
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

#[allow(clippy::too_many_arguments)]
fn emit_block_result(
    spec: &BlockSpec,
    block: &Value,
    items: &mut Vec<Item>,
    t: Option<i64>,
    stats: &mut SourceStats,
    include_images: bool,
    _pending: &mut Vec<String>,
    _unused: &mut Vec<String>,
) {
    let Some(bo) = block.as_object() else { return };
    let call_id = spec
        .id_key
        .as_deref()
        .and_then(|k| bo.get(k))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let output_val = spec
        .output_key
        .as_deref()
        .and_then(|k| bo.get(k))
        .cloned()
        .unwrap_or(Value::Null);
    let mut output = String::new();
    let mut images = Vec::new();
    match &output_val {
        Value::String(s) => output = s.clone(),
        Value::Array(blocks) => {
            let mut texts = Vec::new();
            for b in blocks {
                if let Some(o) = b.as_object()
                    && classify_block(&Value::Object(o.clone())) == BlockKind::Text
                    && let Some((_, val)) = find_key_value(o, &["text", "content", "value"])
                    && let Some(s) = val.as_str()
                {
                    texts.push(s.to_owned());
                } else if classify_block(b) == BlockKind::Image
                    && include_images
                    && let Some(o) = b.as_object()
                {
                    let data = o.get("data").and_then(Value::as_str).unwrap_or("");
                    let mime = o
                        .get("mimeType")
                        .or_else(|| o.get("mime_type"))
                        .or_else(|| o.get("media_type"))
                        .and_then(Value::as_str)
                        .unwrap_or("image/png");
                    if !data.is_empty() {
                        images.push(ImageData {
                            media_type: mime.to_owned(),
                            data: data.to_owned(),
                        });
                    } else {
                        stats.dropped_images += 1;
                    }
                }
            }
            output = texts.join("\n\n");
        }
        _ => {}
    }
    let is_error = spec
        .error_key
        .as_deref()
        .and_then(|k| bo.get(k))
        .and_then(Value::as_bool);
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

/// Lightweight scan for listing/searching a generic source directory.
pub fn scan_session(
    schema: &GenericSchema,
    path: &Path,
) -> Result<(SessionInfo, String, String), ConvertError> {
    let transcript = read_session(schema, path, false)?;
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

fn new_id(style: IdStyle, used: &mut HashSet<String>) -> String {
    match style {
        IdStyle::Short8 => {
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
        IdStyle::Uuid => {
            let id = Uuid::new_v4().to_string();
            used.insert(id.clone());
            id
        }
    }
}

fn block_with(block: &BlockSpec, key: Option<&str>, val: Value) -> Option<Value> {
    let mut v = block.template.clone();
    if let Some(k) = key {
        let path = vec![k.to_owned()];
        if set_path(&mut v, &path, val) {
            return Some(v);
        }
    }
    None
}

fn empty_text_block_fallback(schema: &GenericSchema) -> Option<BlockSpec> {
    schema.text_block.clone()
}

/// Rewrite a normalized transcript using observed target templates.
pub fn build(
    schema: &GenericSchema,
    transcript: &Transcript,
    opts: &BuildOptions,
) -> Result<Built, ConvertError> {
    let mut values: Vec<Value> = Vec::new();
    let mut counts = ConversionCounts::default();
    let mut warnings: Vec<String> = Vec::new();
    let mut unmatched_results = 0u64;
    let mut unsupported_tools = 0u64;
    let mut dropped_images = 0u64;
    let mut used_ids: HashSet<String> = HashSet::new();
    let start_ms = transcript.created_ms.unwrap_or(opts.now_ms);
    let mut last_time = start_ms;
    let mut adjusted = 0u64;

    // Header line.
    if let Some(header_tpl) = schema.templates.header.clone() {
        let mut header = header_tpl.clone();
        for p in &schema.header_id_paths {
            set_path(&mut header, p, json!(opts.session_id));
        }
        if let Some(p) = schema.header_cwd_path.as_deref() {
            set_path(&mut header, p, json!(opts.cwd));
        }
        if let Some(p) = schema.header_timestamp_path.as_deref() {
            set_path(
                &mut header,
                p,
                time_value(start_ms, schema.header_timestamp_style),
            );
        }
        if let Some(title) = opts.title.as_deref()
            && !title.trim().is_empty()
            && let Some(p) = schema.header_title_path.as_deref()
        {
            set_path(&mut header, p, json!(title));
        }
        values.push(header);
    }

    let mut prev_id: Option<String> = None;
    struct Pending {
        used_id: String,
        resolved: bool,
    }
    let mut pending: HashMap<String, Pending> = HashMap::new();
    let mut pending_order: Vec<String> = Vec::new();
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

    #[allow(clippy::too_many_arguments)]
    fn apply_identity(
        schema: &GenericSchema,
        record: &mut Value,
        id: &str,
        parent: Option<&str>,
        ts_ms: i64,
        session_id: &str,
        cwd: &str,
        model: Option<&str>,
        provider: Option<&str>,
        used: &mut HashSet<String>,
    ) {
        if let Some(p) = schema.id_path.as_deref() {
            set_path(record, p, json!(id));
        }
        for p in &schema.extra_id_paths {
            let extra = new_id(schema.id_style, used);
            set_path(record, p, json!(extra));
        }
        if let Some(p) = schema.parent_path.as_deref() {
            set_path(record, p, parent.map(|x| json!(x)).unwrap_or(Value::Null));
        }
        if let Some(p) = schema.session_id_path.as_deref() {
            set_path(record, p, json!(session_id));
        }
        if let Some(p) = schema.timestamp_path.as_deref() {
            set_path(record, p, time_value(ts_ms, schema.timestamp_style));
        }
        if let Some(p) = schema.message_timestamp_path.as_deref() {
            set_path(record, p, time_value(ts_ms, schema.message_timestamp_style));
        }
        if let Some(p) = schema.cwd_path.as_deref() {
            set_path(record, p, json!(cwd));
        }
        if let Some(m) = model
            && let Some(p) = schema.model_path.as_deref()
        {
            set_path(record, p, json!(m));
        }
        if let Some(pr) = provider
            && let Some(p) = schema.provider_path.as_deref()
        {
            set_path(record, p, json!(pr));
        }
    }

    // Build text blocks helper.
    fn text_blocks(schema: &GenericSchema, texts: &[String]) -> Result<Vec<Value>, ConvertError> {
        let spec = empty_text_block_fallback(schema).ok_or_else(|| {
            ConvertError::Format(
                "target schema uses block content but no text block sample was found".into(),
            )
        })?;
        let mut blocks = Vec::new();
        for t in texts {
            if t.trim().is_empty() {
                continue;
            }
            blocks.push(
                block_with(&spec, spec.text_key.as_deref(), json!(t)).ok_or_else(|| {
                    ConvertError::Format("cannot set text in the inferred text block".into())
                })?,
            );
        }
        Ok(blocks)
    }

    fn image_blocks(
        schema: &GenericSchema,
        images: &[ImageData],
        counts: &mut ConversionCounts,
        dropped: &mut u64,
    ) -> Vec<Value> {
        let mut blocks = Vec::new();
        for img in images {
            if let Some(spec) = &schema.image_block {
                let mut b = spec.template.clone();
                let mut ok = true;
                if let Some(k) = spec.data_key.as_deref() {
                    ok &= set_path(&mut b, &[k.to_owned()], json!(img.data));
                }
                if let Some(k) = spec.mime_key.as_deref() {
                    ok &= set_path(&mut b, &[k.to_owned()], json!(img.media_type));
                }
                if ok {
                    blocks.push(b);
                    counts.images += 1;
                } else {
                    *dropped += 1;
                }
            } else {
                *dropped += 1;
            }
        }
        blocks
    }

    #[allow(clippy::too_many_arguments)]
    fn make_tool_result_record(
        schema: &GenericSchema,
        source_call_id: &str,
        used_call_id: &str,
        tool_name: &str,
        output: &str,
        images: &[ImageData],
        is_error: bool,
        id: &str,
        parent: Option<&str>,
        ts_ms: i64,
        opts: &BuildOptions,
        used: &mut HashSet<String>,
        counts: &mut ConversionCounts,
        dropped: &mut u64,
    ) -> Option<Value> {
        if let Some(spec) = &schema.record_tool_result {
            let mut rec = spec.template.clone();
            if let Some(p) = &spec.id_path {
                set_path(&mut rec, p, json!(used_call_id));
            }
            if let Some(p) = &spec.name_path {
                set_path(&mut rec, p, json!(tool_name));
            }
            if let Some(p) = &spec.output_path {
                let current = get_path(&rec, p).cloned();
                match current {
                    Some(Value::Array(_)) => {
                        let mut blocks =
                            text_blocks(schema, &[output.to_owned()]).unwrap_or_default();
                        blocks.extend(image_blocks(schema, images, counts, dropped));
                        set_path(&mut rec, p, Value::Array(blocks));
                    }
                    _ => {
                        set_path(&mut rec, p, json!(output));
                    }
                }
            }
            if let Some(p) = &spec.error_path {
                set_path(&mut rec, p, json!(is_error));
            }
            apply_identity(
                schema,
                &mut rec,
                id,
                parent,
                ts_ms,
                &opts.session_id,
                &opts.cwd,
                transcript_model_placeholder(),
                None,
                used,
            );
            return Some(rec);
        }
        if let (Some(block), Some(record_tpl)) = (
            &schema.tool_result_block,
            &schema.templates.tool_result_block_record,
        ) {
            let mut rec = record_tpl.clone();
            let mut b = block.template.clone();
            if let Some(k) = block.id_key.as_deref() {
                set_path(&mut b, &[k.to_owned()], json!(used_call_id));
            }
            if let Some(k) = block.error_key.as_deref() {
                set_path(&mut b, &[k.to_owned()], json!(is_error));
            }
            if let Some(k) = block.output_key.as_deref() {
                let current = b.get(k).cloned();
                match current {
                    Some(Value::Array(_)) => {
                        let mut blocks =
                            text_blocks(schema, &[output.to_owned()]).unwrap_or_default();
                        blocks.extend(image_blocks(schema, images, counts, dropped));
                        set_path(&mut b, &[k.to_owned()], Value::Array(blocks));
                    }
                    _ => {
                        set_path(&mut b, &[k.to_owned()], json!(output));
                    }
                }
            }
            set_path(&mut rec, &schema.content_path, Value::Array(vec![b]));
            apply_identity(
                schema,
                &mut rec,
                id,
                parent,
                ts_ms,
                &opts.session_id,
                &opts.cwd,
                transcript_model_placeholder(),
                None,
                used,
            );
            let _ = source_call_id;
            return Some(rec);
        }
        None
    }

    fn transcript_model_placeholder() -> Option<&'static str> {
        None
    }

    for item in &transcript.items {
        let mut t = item.time_ms.unwrap_or(last_time);
        if t < last_time {
            t = last_time;
            adjusted += 1;
        }
        last_time = t;
        let item_model = item.model.clone().or_else(|| source_model.clone());
        let item_provider = item.provider.clone().or_else(|| source_provider.clone());
        match &item.kind {
            ItemKind::User { text, images } => {
                let Some(tpl) = schema.templates.user.clone() else {
                    continue;
                };
                let mut rec = tpl;
                let id = new_id(schema.id_style, &mut used_ids);
                let content_is_blocks =
                    matches!(get_path(&rec, &schema.content_path), Some(Value::Array(_)));
                let mut blocks: Vec<Value> = Vec::new();
                if content_is_blocks {
                    if let Some(txt) = text.as_deref() {
                        blocks.extend(text_blocks(schema, &[txt.to_owned()])?);
                    }
                    blocks.extend(image_blocks(
                        schema,
                        images,
                        &mut counts,
                        &mut dropped_images,
                    ));
                    if blocks.is_empty() {
                        continue;
                    }
                    set_path(&mut rec, &schema.content_path, Value::Array(blocks));
                } else {
                    let txt = text.clone().unwrap_or_default();
                    if !images.is_empty() {
                        dropped_images += images.len() as u64;
                    }
                    if txt.trim().is_empty() {
                        continue;
                    }
                    set_path(&mut rec, &schema.content_path, json!(txt));
                }
                apply_identity(
                    schema,
                    &mut rec,
                    &id,
                    prev_id.as_deref(),
                    t,
                    &opts.session_id,
                    &opts.cwd,
                    item_model.as_deref(),
                    item_provider.as_deref(),
                    &mut used_ids,
                );
                values.push(rec);
                if text.as_deref().is_some_and(|x| !x.trim().is_empty()) {
                    counts.user_messages += 1;
                }
                prev_id = Some(id);
            }
            ItemKind::Assistant { text } => {
                let Some(tpl) = schema.templates.assistant.clone() else {
                    continue;
                };
                let mut rec = tpl;
                let id = new_id(schema.id_style, &mut used_ids);
                let content_is_blocks =
                    matches!(get_path(&rec, &schema.content_path), Some(Value::Array(_)));
                if content_is_blocks {
                    let blocks = text_blocks(schema, std::slice::from_ref(text))?;
                    if blocks.is_empty() {
                        continue;
                    }
                    set_path(&mut rec, &schema.content_path, Value::Array(blocks));
                } else {
                    set_path(&mut rec, &schema.content_path, json!(text));
                }
                apply_identity(
                    schema,
                    &mut rec,
                    &id,
                    prev_id.as_deref(),
                    t,
                    &opts.session_id,
                    &opts.cwd,
                    item_model.as_deref(),
                    item_provider.as_deref(),
                    &mut used_ids,
                );
                values.push(rec);
                counts.assistant_messages += 1;
                prev_id = Some(id);
            }
            ItemKind::ToolCall {
                call_id,
                name,
                input,
            } => {
                let used_call = if call_id.trim().is_empty() {
                    format!("call_{}", Uuid::new_v4().simple())
                } else {
                    call_id.clone()
                };
                if pending.contains_key(&used_call) {
                    warnings.push(format!("duplicate tool call id {used_call:?} in source"));
                } else {
                    pending_order.push(used_call.clone());
                }
                pending.insert(
                    used_call.clone(),
                    Pending {
                        used_id: used_call.clone(),
                        resolved: false,
                    },
                );
                let id = new_id(schema.id_style, &mut used_ids);
                let built = if let Some(spec) = &schema.record_tool_call {
                    let mut rec = spec.template.clone();
                    if let Some(p) = &spec.id_path {
                        set_path(&mut rec, p, json!(used_call));
                    }
                    if let Some(p) = &spec.name_path {
                        set_path(&mut rec, p, json!(name));
                    }
                    if let Some(p) = &spec.args_path {
                        set_path(&mut rec, p, input.clone());
                    }
                    Some(rec)
                } else if let (Some(block), Some(tpl)) = (
                    &schema.tool_call_block,
                    &schema.templates.assistant_tool_call,
                ) {
                    let mut rec = tpl.clone();
                    let mut b = block.template.clone();
                    if let Some(k) = block.id_key.as_deref() {
                        set_path(&mut b, &[k.to_owned()], json!(used_call));
                    }
                    if let Some(k) = block.name_key.as_deref() {
                        set_path(&mut b, &[k.to_owned()], json!(name));
                    }
                    if let Some(k) = block.args_key.as_deref() {
                        set_path(&mut b, &[k.to_owned()], input.clone());
                    }
                    set_path(&mut rec, &schema.content_path, Value::Array(vec![b]));
                    Some(rec)
                } else {
                    None
                };
                if let Some(mut rec) = built {
                    apply_identity(
                        schema,
                        &mut rec,
                        &id,
                        prev_id.as_deref(),
                        t,
                        &opts.session_id,
                        &opts.cwd,
                        item_model.as_deref(),
                        item_provider.as_deref(),
                        &mut used_ids,
                    );
                    values.push(rec);
                    counts.tool_calls += 1;
                    prev_id = Some(id);
                } else {
                    unsupported_tools += 1;
                    pending.remove(&used_call);
                    pending_order.pop();
                }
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
                let used_call = p.used_id.clone();
                let id = new_id(schema.id_style, &mut used_ids);
                let tool_name = "tool";
                let rec = make_tool_result_record(
                    schema,
                    call_id,
                    &used_call,
                    tool_name,
                    output,
                    images,
                    is_error.unwrap_or(false),
                    &id,
                    prev_id.as_deref(),
                    t,
                    opts,
                    &mut used_ids,
                    &mut counts,
                    &mut dropped_images,
                );
                if let Some(mut rec) = rec {
                    if item_model.is_some() || item_provider.is_some() {
                        // Tool results usually have no model fields; ignore.
                    }
                    let _ = &mut rec;
                    values.push(rec);
                    counts.tool_results += 1;
                    prev_id = Some(id);
                } else {
                    unsupported_tools += 1;
                }
            }
        }
    }

    // Placeholder results for unresolved calls.
    for call_id in &pending_order {
        let Some(p) = pending.get(call_id) else {
            continue;
        };
        if p.resolved {
            continue;
        }
        let id = new_id(schema.id_style, &mut used_ids);
        let rec = make_tool_result_record(
            schema,
            call_id,
            &p.used_id,
            "tool",
            "No tool result was recorded in the source session.",
            &[],
            false,
            &id,
            prev_id.as_deref(),
            last_time,
            opts,
            &mut used_ids,
            &mut counts,
            &mut dropped_images,
        );
        if let Some(rec) = rec {
            values.push(rec);
            prev_id = Some(id);
            counts.tool_results += 1;
            counts.synthesized_results += 1;
        }
    }

    if dropped_images > 0 {
        warnings.push(format!(
            "dropped {dropped_images} image(s) the inferred target schema could not represent"
        ));
    }
    if unsupported_tools > 0 {
        warnings.push(format!(
            "skipped {unsupported_tools} item(s) the inferred target schema could not represent"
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
    Ok(Built {
        lines,
        counts,
        warnings,
        unmatched_results,
        unsupported_tools,
    })
}

/// Re-read generated lines with the inferred schema and check the round-trip counts.
pub fn check_transcript(
    schema: &GenericSchema,
    lines: &[String],
    expected: &ConversionCounts,
) -> CheckOutcome {
    let mut errors = Vec::new();
    let mut records = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        match serde_json::from_str::<Value>(line) {
            Ok(Value::Object(o)) => records.push(o),
            Ok(_) => errors.push(format!("line {}: not a JSON object", i + 1)),
            Err(e) => errors.push(format!("line {}: invalid JSON: {e}", i + 1)),
        }
    }
    let mut stats = SourceStats::default();
    let mut roundtrip = RoundTrip::default();
    match read_records(
        schema,
        &records,
        Path::new("session.jsonl"),
        true,
        &mut stats,
    ) {
        Ok(t) => {
            for item in &t.items {
                roundtrip.parsed_events += 1;
                match &item.kind {
                    ItemKind::User { text, .. } => {
                        if text.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                            roundtrip.user_messages += 1;
                        }
                    }
                    ItemKind::Assistant { .. } => roundtrip.assistant_messages += 1,
                    ItemKind::ToolCall { .. } => roundtrip.tool_calls += 1,
                    ItemKind::ToolResult { .. } => roundtrip.tool_results += 1,
                }
            }
            // Chain and unique-id checks for the generated records.
            let mut prev_id: Option<String> = None;
            let mut seen_ids: HashSet<String> = HashSet::new();
            for (i, rec) in records.iter().enumerate() {
                let v = Value::Object(rec.clone());
                let kind = get_path_str(&v, &schema.kind_path).map(|s| lower(&s));
                let is_message = matches!(
                    kind.as_deref(),
                    Some(k) if k == schema.user_value || k == schema.assistant_value
                );
                let is_result_role = kind
                    .as_deref()
                    .is_some_and(|k| schema.result_role_values.iter().any(|r| r == k));
                let is_record_call = schema.record_tool_call.as_ref().is_some_and(|spec| {
                    spec.kind_value.as_deref() == kind.as_deref()
                        || (spec.name_path.is_some()
                            && spec
                                .name_path
                                .as_deref()
                                .and_then(|p| get_path(&v, p))
                                .is_some())
                });
                let is_record_result = schema.record_tool_result.as_ref().is_some_and(|spec| {
                    spec.kind_value.as_deref() == kind.as_deref()
                        || (spec.id_path.is_some()
                            && spec
                                .id_path
                                .as_deref()
                                .and_then(|p| get_path(&v, p))
                                .is_some())
                });
                if !(is_message || is_result_role || is_record_call || is_record_result) {
                    continue;
                }
                let id = schema
                    .id_path
                    .as_deref()
                    .and_then(|p| get_path(&v, p))
                    .and_then(Value::as_str);
                if schema.id_path.is_some() {
                    match id {
                        Some(id) => {
                            if !seen_ids.insert(id.to_owned()) {
                                errors.push(format!("line {}: duplicate record id {id:?}", i + 1));
                            }
                        }
                        None => errors.push(format!(
                            "line {}: generated record has no id at inferred id path",
                            i + 1
                        )),
                    }
                }
                if let Some(parent_path) = schema.parent_path.as_deref() {
                    let parent = get_path(&v, parent_path);
                    if let Some(parent) = parent {
                        match (&prev_id, parent) {
                            (None, Value::Null) => {}
                            (Some(prev), Value::String(x)) if x == prev => {}
                            _ => errors.push(format!(
                                "line {}: parent link does not match the previous entry",
                                i + 1
                            )),
                        }
                    }
                }
                if let Some(id) = id {
                    prev_id = Some(id.to_owned());
                }
            }
        }
        Err(e) => errors.push(e.to_string()),
    }
    if roundtrip.user_messages != expected.user_messages {
        roundtrip.mismatches.push(format!(
            "user messages: generated {} but inferred-schema round-trip saw {}",
            expected.user_messages, roundtrip.user_messages
        ));
    }
    if roundtrip.assistant_messages != expected.assistant_messages {
        roundtrip.mismatches.push(format!(
            "assistant messages: generated {} but inferred-schema round-trip saw {}",
            expected.assistant_messages, roundtrip.assistant_messages
        ));
    }
    if roundtrip.tool_calls != expected.tool_calls {
        roundtrip.mismatches.push(format!(
            "tool calls: generated {} but inferred-schema round-trip saw {}",
            expected.tool_calls, roundtrip.tool_calls
        ));
    }
    if roundtrip.tool_results != expected.tool_results {
        roundtrip.mismatches.push(format!(
            "tool results: generated {} but inferred-schema round-trip saw {}",
            expected.tool_results, roundtrip.tool_results
        ));
    }
    CheckOutcome { errors, roundtrip }
}
