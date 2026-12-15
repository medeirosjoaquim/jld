//! Claude Code sessions (`~/.claude/projects/<cwd-slug>/<session-uuid>.jsonl`).
//!
//! One file is one session. Every entry carries `sessionId`, `uuid`, `parentUuid` (a tree:
//! rewinds and edits create sibling branches), an ISO-8601 `timestamp`, the working directory
//! `cwd` (which can change within a file) and a `type`. Only two types are conversation:
//!
//! | `type` | `message.content` | Kept |
//! | --- | --- | --- |
//! | `user` | string (a plain prompt), or blocks (`text`, `tool_result`, `image`, `document`) | text → `message`; `tool_result` → `tool_result` with the tool resolved from the earlier `tool_use` and the outcome from `is_error` (absent = unknown); output text only when `include_tool_output` |
//! | `assistant` | blocks (`text`, `thinking`, `tool_use`, `image`) | text → `message`; `tool_use` → `tool_call` (name only); `thinking` → hidden |
//!
//! Everything else — `attachment`, `system`, `summary`, `api-request`, `file-history-*`,
//! `ai-title`, `mode`, … — is bookkeeping, as are entries flagged `isMeta`; entries flagged
//! `isSidechain` belong to a sub-agent thread and are excluded on their own.

use serde_json::Value;

use crate::{
    Blocks, CLAUDE_CODE, Exclusion, LineOutcome, Normalizer, Preset, clean_path, join_texts,
    parse_object, time_ms,
};

/// Preset for Claude Code session files.
pub struct ClaudeCode {
    p: Preset,
}

impl ClaudeCode {
    pub fn new(
        source: &str,
        path: &str,
        fallback_session: &str,
        include_tool_output: bool,
    ) -> ClaudeCode {
        ClaudeCode {
            p: Preset::new(
                CLAUDE_CODE,
                source,
                path,
                fallback_session,
                include_tool_output,
            ),
        }
    }

    fn entry(
        &mut self,
        line_no: u64,
        ty: &str,
        obj: &serde_json::Map<String, Value>,
    ) -> LineOutcome {
        if obj.get("isSidechain") == Some(&Value::Bool(true)) {
            return LineOutcome::Excluded(Exclusion::Sidechain);
        }
        if obj.get("isMeta") == Some(&Value::Bool(true)) {
            return LineOutcome::Excluded(Exclusion::Bookkeeping);
        }
        let Some(msg) = obj.get("message").and_then(Value::as_object) else {
            return LineOutcome::Unrecognized;
        };
        let role = msg.get("role").and_then(Value::as_str).unwrap_or(ty);
        let entry = match obj.get("uuid").and_then(Value::as_str) {
            Some(id) => id.to_owned(),
            None => format!("L{line_no}"),
        };
        let parent_id = obj
            .get("parentUuid")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let time = time_ms(obj.get("timestamp"));
        let model = msg.get("model").and_then(Value::as_str).map(str::to_owned);
        let project = obj.get("cwd").and_then(Value::as_str).and_then(clean_path);
        if let Some(session) = obj.get("sessionId").and_then(Value::as_str) {
            self.p.state.session = Some(session.to_owned());
        }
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
                        Some("tool_use") if ty == "assistant" => {
                            let name = b.get("name").and_then(Value::as_str).map(str::to_owned);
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
                        Some("tool_result") if ty == "user" => {
                            let tool = b
                                .get("tool_use_id")
                                .and_then(Value::as_str)
                                .and_then(|id| self.p.state.tool_names.get(id).cloned());
                            let mut ev = base.clone();
                            ev.event_id = format!("{entry}/tr{i}");
                            ev.kind = "tool_result".into();
                            ev.role = "tool".into();
                            ev.speaker = "Tool".into();
                            ev.tool = tool;
                            ev.outcome = match b.get("is_error") {
                                Some(Value::Bool(true)) => Some("error".into()),
                                Some(Value::Bool(false)) => Some("ok".into()),
                                _ => None,
                            };
                            if self.p.include_tool_output {
                                ev.tool_text = content_texts(b.get("content"));
                            } else if content_texts(b.get("content")).is_some() {
                                dropped.tool_payload += 1;
                            }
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
                        Some("document") => {
                            excluded = Some(Exclusion::Attachment);
                            dropped.attachment += 1;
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
        self.p.state.blocks.attachment += dropped.attachment;
        self.p.state.blocks.tool_payload += dropped.tool_payload;
        LineOutcome::Events(events)
    }
}

/// Visible text of a tool result's `content`: a string, or a list of `text` blocks.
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

impl Normalizer for ClaudeCode {
    fn format(&self) -> &'static str {
        CLAUDE_CODE
    }

    fn session(&self) -> Option<&str> {
        self.p.state.session.as_deref()
    }

    fn session_cwd(&self) -> Option<&str> {
        None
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
            Some(ty @ ("user" | "assistant")) => self.entry(line_no, ty, obj),
            Some(_) => LineOutcome::Excluded(Exclusion::Bookkeeping),
            None => LineOutcome::Unrecognized,
        }
    }
}

/// Project directory name Claude Code uses for a working directory: every character outside
/// `[A-Za-z0-9]` becomes `-`.
pub fn project_dir_slug(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}
