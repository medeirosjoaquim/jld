//! pi sessions (`~/.pi/agent/sessions/<cwd-slug>/<timestamp>_<id>.jsonl`).
//!
//! One file is one session. The first line is usually a `session` header carrying the
//! session `id` and the working directory `cwd`; message lines carry `id`, `parentId` (a
//! linked list, possibly a tree), a millisecond `timestamp` and a `message` object with a
//! `role`:
//!
//! | `message.role` | `content` | Kept |
//! | --- | --- | --- |
//! | `user`, `assistant` | string, or blocks (`text`, `toolCall`, `thinking`, `image`) | text → `message`; `toolCall` → `tool_call` (name only); `thinking` → hidden; `image` → image |
//! | `toolResult` | text blocks; `toolName`, `isError`, `toolCallId` | `tool_result` with tool and outcome; the output text only when `include_tool_output` |
//! | `system` | string | system prompt, excluded |
//!
//! Other entry types (`model_change`, `thinking_level_change`, …) are bookkeeping.

use serde_json::Value;

use crate::{
    Blocks, Exclusion, LineOutcome, Normalizer, PI, Preset, clean_path, join_texts, parse_object,
    time_ms,
};

/// Preset for pi session files.
pub struct Pi {
    p: Preset,
}

impl Pi {
    pub fn new(source: &str, path: &str, fallback_session: &str, include_tool_output: bool) -> Pi {
        Pi {
            p: Preset::new(PI, source, path, fallback_session, include_tool_output),
        }
    }

    fn message(&mut self, line_no: u64, obj: &serde_json::Map<String, Value>) -> LineOutcome {
        let Some(msg) = obj.get("message").and_then(Value::as_object) else {
            return LineOutcome::Unrecognized;
        };
        let Some(role) = msg.get("role").and_then(Value::as_str) else {
            return LineOutcome::Unrecognized;
        };
        let entry = match obj.get("id").and_then(Value::as_str) {
            Some(id) => id.to_owned(),
            None => format!("L{line_no}"),
        };
        let parent_id = obj
            .get("parentId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let time = time_ms(msg.get("timestamp")).or_else(|| time_ms(obj.get("timestamp")));
        let model = msg.get("model").and_then(Value::as_str).map(str::to_owned);
        let project = self.p.state.session_cwd.as_deref().and_then(clean_path);
        let mut base = self.p.event(
            line_no,
            &entry,
            entry.clone(),
            parent_id,
            time,
            role,
            "message",
        );
        base.project = project;
        base.model = model;

        match role {
            "toolResult" => {
                let mut ev = base;
                ev.kind = "tool_result".into();
                ev.role = "tool".into();
                ev.speaker = "Tool".into();
                ev.tool = msg
                    .get("toolName")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                ev.outcome = match msg.get("isError") {
                    Some(Value::Bool(true)) => Some("error".into()),
                    Some(Value::Bool(false)) => Some("ok".into()),
                    _ => None,
                };
                let output = content_texts(msg.get("content"));
                if self.p.include_tool_output {
                    ev.tool_text = output;
                } else if output.is_some() {
                    self.p.state.blocks.tool_payload += 1;
                }
                LineOutcome::Events(vec![ev])
            }
            "user" | "assistant" => {
                let mut texts = Vec::new();
                let mut events = Vec::new();
                let mut excluded = None;
                let mut dropped = Blocks::default();
                match msg.get("content") {
                    Some(Value::String(s)) => texts.push(s.clone()),
                    Some(Value::Array(blocks)) => {
                        for (i, block) in blocks.iter().enumerate() {
                            let Some(b) = block.as_object() else { continue };
                            match b.get("type").and_then(Value::as_str) {
                                Some("text") => {
                                    if let Some(t) = b.get("text").and_then(Value::as_str) {
                                        texts.push(t.to_owned());
                                    }
                                }
                                Some("toolCall") if role == "assistant" => {
                                    let name =
                                        b.get("name").and_then(Value::as_str).map(str::to_owned);
                                    if let (Some(id), Some(name)) =
                                        (b.get("id").and_then(Value::as_str), name.as_deref())
                                    {
                                        self.p
                                            .state
                                            .tool_names
                                            .insert(id.to_owned(), name.to_owned());
                                    }
                                    let mut ev = base.clone();
                                    ev.event_id = format!("{entry}/tc{i}");
                                    ev.kind = "tool_call".into();
                                    ev.role = "tool".into();
                                    ev.speaker = "Tool".into();
                                    ev.tool = name;
                                    events.push(ev);
                                }
                                Some("thinking") => {
                                    excluded = Some(Exclusion::Hidden);
                                    dropped.hidden += 1;
                                }
                                Some("image") => {
                                    excluded = Some(Exclusion::Image);
                                    dropped.image += 1;
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => return LineOutcome::Unrecognized,
                }
                if let Some(text) = join_texts(texts) {
                    let mut ev = base;
                    ev.text = Some(text);
                    events.insert(0, ev);
                }
                if events.is_empty() {
                    return excluded.map_or(LineOutcome::Unrecognized, LineOutcome::Excluded);
                }
                self.p.state.blocks.hidden += dropped.hidden;
                self.p.state.blocks.image += dropped.image;
                LineOutcome::Events(events)
            }
            "system" => LineOutcome::Excluded(Exclusion::System),
            _ => LineOutcome::Unrecognized,
        }
    }
}

/// Visible text of a `content` that is a string or a list of `text` blocks.
fn content_texts(content: Option<&Value>) -> Option<String> {
    match content {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(blocks)) => join_texts(
            blocks
                .iter()
                .filter_map(|b| b.as_object())
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .map(str::to_owned)
                .collect(),
        ),
        _ => None,
    }
}

impl Normalizer for Pi {
    fn format(&self) -> &'static str {
        PI
    }

    fn session(&self) -> Option<&str> {
        self.p.state.session.as_deref()
    }

    fn session_cwd(&self) -> Option<&str> {
        self.p.state.session_cwd.as_deref()
    }

    fn excluded_blocks(&self) -> Blocks {
        self.p.state.blocks
    }

    fn reset_excluded_blocks(&mut self) {
        self.p.state.blocks = Blocks::default();
    }

    fn feed(&mut self, line_no: u64, bytes: &[u8]) -> LineOutcome {
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return LineOutcome::Blank;
        }
        let value = match parse_object(bytes) {
            Ok(v) => v,
            Err(kind) => return LineOutcome::Malformed(kind),
        };
        let obj = value.as_object().expect("parse_object returns an object");
        match obj.get("type").and_then(Value::as_str) {
            Some("session") => {
                if let Some(id) = obj.get("id").and_then(Value::as_str) {
                    self.p.state.session = Some(id.to_owned());
                }
                if let Some(cwd) = obj.get("cwd").and_then(Value::as_str) {
                    self.p.state.session_cwd = Some(cwd.to_owned());
                }
                LineOutcome::Excluded(Exclusion::Bookkeeping)
            }
            Some("message") => self.message(line_no, obj),
            Some(_) => LineOutcome::Excluded(Exclusion::Bookkeeping),
            None => LineOutcome::Unrecognized,
        }
    }
}

/// Session directory name pi uses for a working directory:
/// `--` + path without its leading separator, with `/`, `\` and `:` replaced by `-` + `--`.
pub fn session_dir_slug(cwd: &str) -> String {
    format!(
        "--{}--",
        cwd.strip_prefix(['/', '\\'])
            .unwrap_or(cwd)
            .replace(['/', '\\', ':'], "-")
    )
}
