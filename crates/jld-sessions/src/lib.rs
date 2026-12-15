//! # jld-sessions
//!
//! Versioned **format presets** that turn coding-agent transcript lines into one normalized
//! [`Event`] model, keeping only what a person can see in the conversation.
//!
//! JLD's generic engine stores whole source lines. Session transcripts contain things a
//! search index should not keep — hidden reasoning, base64 images, full tool inputs and
//! outputs, bookkeeping entries — so before a transcript reaches the engine every line is
//! passed through a preset here and only the resulting events are written and indexed.
//! An excluded field is therefore absent from search, snippets, context and the stored
//! payload by construction.
//!
//! What a preset keeps: visible user and assistant text, tool names, tool outcomes and the
//! bookkeeping needed to find an event again (session, entry, parent, time, original
//! location). Tool *output* is kept only when the caller asks for it; tool *input* is never
//! kept. Unknown values are preserved as `None` rather than guessed: a missing failure flag
//! means the outcome is unknown, not "ok".
//!
//! Presets: [`pi`] (`~/.pi/agent/sessions`), [`claude`] (`~/.claude/projects`).

pub mod claude;
pub mod pi;

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

pub use claude::ClaudeCode;
pub use pi::Pi;

/// Preset identifier for pi sessions.
pub const PI: &str = "pi";
/// Preset identifier for Claude Code sessions.
pub const CLAUDE_CODE: &str = "claude-code";
/// Version of the normalized [`Event`] layout.
pub const EVENT_VERSION: u32 = 1;

/// Every preset this build knows, in discovery order.
pub const FORMATS: [&str; 2] = [PI, CLAUDE_CODE];

/// Errors of the preset layer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FormatError {
    /// No preset carries this name.
    #[error("unknown session format {0:?} (known: {known})", known = FORMATS.join(", "))]
    Unknown(String),
}

/// Why a line produced no event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Exclusion {
    /// Model reasoning the user does not see (`thinking` blocks).
    Hidden,
    /// Image data (base64 or references).
    Image,
    /// A document the user attached to a message.
    Attachment,
    /// A tool input or output (kept only on request for outputs).
    ToolPayload,
    /// Session bookkeeping: headers, model changes, API plumbing, titles, file history …
    Bookkeeping,
    /// A sub-agent thread (`isSidechain`).
    Sidechain,
    /// A system prompt or injected reminder.
    System,
}

impl Exclusion {
    pub fn as_str(&self) -> &'static str {
        match self {
            Exclusion::Hidden => "hidden",
            Exclusion::Image => "image",
            Exclusion::Attachment => "attachment",
            Exclusion::ToolPayload => "tool_payload",
            Exclusion::Bookkeeping => "bookkeeping",
            Exclusion::Sidechain => "sidechain",
            Exclusion::System => "system",
        }
    }
}

/// One normalized, visible event of a session. Serialized compactly, one per staging line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// [`EVENT_VERSION`].
    pub v: u32,
    /// Preset that produced the event.
    pub format: String,
    /// Source name the file was read under (a label chosen by the user or discovery).
    pub source: String,
    /// Path of the transcript relative to its source directory, `/`-separated.
    pub path: String,
    /// 1-based physical line of the source entry in the transcript.
    pub line: u64,
    /// Session identifier (format-specific; falls back to the file stem).
    pub session: String,
    /// Identifier of the source entry (line) this event belongs to; several events may share it.
    pub entry: String,
    /// Identifier of this event, unique within a session.
    pub event_id: String,
    /// Identifier of the entry's parent entry, when the format records one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// Epoch milliseconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<i64>,
    /// `user`, `assistant` or `tool`.
    pub role: String,
    /// `message`, `tool_call` or `tool_result`.
    pub kind: String,
    /// `You`, `Assistant` or `Tool`.
    pub speaker: String,
    /// Visible message text (`kind = message`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Tool output, only when the source is configured to keep it (`kind = tool_result`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_text: Option<String>,
    /// Tool name (`tool_call`, and `tool_result` when it can be resolved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// `ok` or `error` for a `tool_result`; `None` when the outcome is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// Working directory recorded for the entry, lexically cleaned; `None` when absent or
    /// not absolute. Compared against the project root to decide scope. Never followed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Model name, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl Event {
    /// The text a person reads for this event.
    pub fn visible_text(&self) -> &str {
        self.text
            .as_deref()
            .or(self.tool_text.as_deref())
            .unwrap_or("")
    }
}

/// Per-line outcome of a preset.
#[derive(Debug, Clone, PartialEq)]
pub enum LineOutcome {
    /// Empty or whitespace-only line.
    Blank,
    /// At least one visible event.
    Events(Vec<Event>),
    /// Nothing visible; why.
    Excluded(Exclusion),
    /// Not a valid record (the kind is that of `jld_core::record::RecordErrorKind`).
    Malformed(&'static str),
    /// A valid object the preset does not understand: a sign the format changed.
    Unrecognized,
}

/// Counters over the lines fed to a preset. Every non-blank line counts exactly once.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    /// Lines that produced at least one event.
    pub recognized: u64,
    /// Events emitted.
    pub events: u64,
    pub excluded_hidden: u64,
    pub excluded_image: u64,
    pub excluded_attachment: u64,
    pub excluded_tool_payload: u64,
    pub excluded_bookkeeping: u64,
    pub excluded_sidechain: u64,
    pub excluded_system: u64,
    /// Lines that are not valid JSON objects.
    pub malformed: u64,
    /// Valid objects the preset does not understand.
    pub unrecognized: u64,
}

impl Counts {
    /// Record one outcome.
    pub fn add(&mut self, outcome: &LineOutcome) {
        match outcome {
            LineOutcome::Blank => {}
            LineOutcome::Events(events) => {
                self.recognized += 1;
                self.events += events.len() as u64;
            }
            LineOutcome::Excluded(Exclusion::Hidden) => self.excluded_hidden += 1,
            LineOutcome::Excluded(Exclusion::Image) => self.excluded_image += 1,
            LineOutcome::Excluded(Exclusion::Attachment) => self.excluded_attachment += 1,
            LineOutcome::Excluded(Exclusion::ToolPayload) => self.excluded_tool_payload += 1,
            LineOutcome::Excluded(Exclusion::Bookkeeping) => self.excluded_bookkeeping += 1,
            LineOutcome::Excluded(Exclusion::Sidechain) => self.excluded_sidechain += 1,
            LineOutcome::Excluded(Exclusion::System) => self.excluded_system += 1,
            LineOutcome::Malformed(_) => self.malformed += 1,
            LineOutcome::Unrecognized => self.unrecognized += 1,
        }
    }

    /// Lines that are neither blank nor produced an event.
    pub fn without_events(&self) -> u64 {
        self.excluded_hidden
            + self.excluded_image
            + self.excluded_attachment
            + self.excluded_tool_payload
            + self.excluded_bookkeeping
            + self.excluded_sidechain
            + self.excluded_system
            + self.malformed
            + self.unrecognized
    }

    /// Sum of two counter sets.
    pub fn merge(&mut self, other: &Counts) {
        self.recognized += other.recognized;
        self.events += other.events;
        self.excluded_hidden += other.excluded_hidden;
        self.excluded_image += other.excluded_image;
        self.excluded_attachment += other.excluded_attachment;
        self.excluded_tool_payload += other.excluded_tool_payload;
        self.excluded_bookkeeping += other.excluded_bookkeeping;
        self.excluded_sidechain += other.excluded_sidechain;
        self.excluded_system += other.excluded_system;
        self.malformed += other.malformed;
        self.unrecognized += other.unrecognized;
    }
}

/// What a preset can support.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// Every event has a reliable role.
    pub role: bool,
    /// Tool names are recorded.
    pub tool: bool,
    /// Tool outcomes are recorded (per event; some may be unknown).
    pub failure: bool,
    /// Entries carry parent identifiers.
    pub parent_links: bool,
    /// Tool output can be kept on request.
    pub tool_output_option: bool,
}

/// Which filters a request uses, for [`unsupported_filters`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Requested {
    pub role: bool,
    pub tool: bool,
    pub failure: bool,
}

/// Filters of `req` that `format` cannot support, as CLI flag names.
pub fn unsupported_filters(format: &str, req: Requested) -> Vec<&'static str> {
    let caps = capabilities(format);
    let mut out = Vec::new();
    if req.role && !caps.role {
        out.push("--role");
    }
    if req.tool && !caps.tool {
        out.push("--tool");
    }
    if req.failure && !caps.failure {
        out.push("--failed");
    }
    out
}

/// Capabilities of a preset.
pub fn capabilities(format: &str) -> Caps {
    match format {
        PI => Caps {
            role: true,
            tool: true,
            failure: true,
            parent_links: true,
            tool_output_option: true,
        },
        CLAUDE_CODE => Caps {
            role: true,
            tool: true,
            failure: true,
            parent_links: true,
            tool_output_option: true,
        },
        _ => Caps {
            role: false,
            tool: false,
            failure: false,
            parent_links: false,
            tool_output_option: false,
        },
    }
}

/// What searches over this format will not find, in one sentence per item.
pub fn what_is_missed(format: &str, include_tool_output: bool) -> Vec<String> {
    let mut out = vec![
        "hidden reasoning (thinking blocks) is not indexed".to_owned(),
        "images and attached documents are not indexed".to_owned(),
        "tool inputs (commands, arguments, file contents you sent) are never copied".to_owned(),
    ];
    if !include_tool_output {
        out.push(
            "tool outputs (command output, file contents you read) are not copied; enable \
             `include_tool_output` for the source to index them"
                .to_owned(),
        );
    }
    if format == CLAUDE_CODE {
        out.push("sub-agent (sidechain) threads and system reminders are not indexed".to_owned());
    }
    if format == PI {
        out.push("system prompts are not indexed".to_owned());
    }
    out
}

/// Blocks dropped inside lines that did produce events (a message with a `thinking`
/// block and a text block counts as recognized *and* as one hidden block).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocks {
    pub hidden: u64,
    pub image: u64,
    pub attachment: u64,
    pub tool_payload: u64,
}

/// A preset reading one file sequentially.
pub trait Normalizer: Send {
    /// Preset identifier.
    fn format(&self) -> &'static str;
    /// Normalize one physical line (without its delimiter). `line_no` is 1-based.
    fn feed(&mut self, line_no: u64, bytes: &[u8]) -> LineOutcome;
    /// Session identifier seen so far (header), if the format records one on a header line.
    fn session(&self) -> Option<&str>;
    /// Working directory seen on a session header, if the format records one.
    fn session_cwd(&self) -> Option<&str>;
    /// Blocks dropped so far inside lines that produced events.
    fn excluded_blocks(&self) -> Blocks;
    /// Start counting excluded blocks from zero (after a warm-up replay).
    fn reset_excluded_blocks(&mut self);
}

/// Build the preset named `format` for one file. `fallback_session` is used when the format
/// does not record a session identifier on its lines.
pub fn normalizer(
    format: &str,
    source: &str,
    path: &str,
    fallback_session: &str,
    include_tool_output: bool,
) -> Result<Box<dyn Normalizer>, FormatError> {
    match format {
        PI => Ok(Box::new(Pi::new(
            source,
            path,
            fallback_session,
            include_tool_output,
        ))),
        CLAUDE_CODE => Ok(Box::new(ClaudeCode::new(
            source,
            path,
            fallback_session,
            include_tool_output,
        ))),
        other => Err(FormatError::Unknown(other.to_owned())),
    }
}

/// Guess the preset from the first valid object of a file, from its key names alone.
pub fn detect_format(line: &[u8]) -> Option<&'static str> {
    let value: serde_json::Value = serde_json::from_slice(line).ok()?;
    let obj = value.as_object()?;
    let ty = obj.get("type").and_then(|v| v.as_str());
    if obj.contains_key("parentUuid")
        || obj.contains_key("sessionId")
        || obj.contains_key("isSidechain")
        || matches!(
            ty,
            Some("user" | "assistant" | "attachment" | "api-request" | "ai-title" | "summary")
        )
    {
        return Some(CLAUDE_CODE);
    }
    if obj.contains_key("parentId")
        || obj.contains_key("thinkingLevel")
        || matches!(
            ty,
            Some("session" | "model_change" | "thinking_level_change")
        )
        || (ty == Some("message")
            && obj
                .get("message")
                .and_then(|m| m.as_object())
                .is_some_and(|m| m.contains_key("role") && m.contains_key("content")))
    {
        return Some(PI);
    }
    None
}

/// Validate that `bytes` are a JSON object with unique keys and bounded depth, the same way
/// the engine would, and return the parsed value.
pub(crate) fn parse_object(bytes: &[u8]) -> Result<serde_json::Value, &'static str> {
    jld_core::record::Record::parse(bytes).map_err(|e| match e.kind {
        jld_core::record::RecordErrorKind::NotUtf8 => "not_utf8",
        jld_core::record::RecordErrorKind::InvalidJson => "invalid_json",
        jld_core::record::RecordErrorKind::NotAnObject => "not_an_object",
        jld_core::record::RecordErrorKind::DuplicateKey => "duplicate_key",
        jld_core::record::RecordErrorKind::TooDeep => "too_deep",
    })?;
    // The record validator has run; a second, lenient parse gives a convenient tree.
    serde_json::from_slice(bytes).map_err(|_| "invalid_json")
}

/// Lexically clean an absolute path without touching the filesystem: collapse separators and
/// resolve `.` and `..`. Relative paths are returned as `None` (their meaning is unknown).
pub fn clean_path(p: &str) -> Option<String> {
    if !p.starts_with('/') || p.contains('\0') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

/// Whether `path` (cleaned) is `root` (cleaned) or below it.
pub fn is_within(root: &str, path: &str) -> bool {
    if root.is_empty() || path.is_empty() {
        return false;
    }
    if root == "/" {
        return path.starts_with('/');
    }
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Join text blocks with a blank line between them.
pub(crate) fn join_texts(texts: Vec<String>) -> Option<String> {
    let joined = texts
        .into_iter()
        .filter(|t| !t.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    (!joined.trim().is_empty()).then_some(joined)
}

/// State shared by both presets: the tool-name map and session bookkeeping.
#[derive(Default)]
pub(crate) struct FileState {
    /// Tool call identifier → tool name, for resolving results.
    pub tool_names: HashMap<String, String>,
    pub session: Option<String>,
    pub session_cwd: Option<String>,
    /// Blocks dropped inside lines that produced events.
    pub blocks: Blocks,
}

/// Common constructor arguments of a preset.
pub(crate) struct Preset {
    pub format: &'static str,
    pub source: String,
    pub path: String,
    pub fallback_session: String,
    pub include_tool_output: bool,
    pub state: FileState,
}

impl Preset {
    pub fn new(
        format: &'static str,
        source: &str,
        path: &str,
        fallback_session: &str,
        include_tool_output: bool,
    ) -> Preset {
        Preset {
            format,
            source: source.to_owned(),
            path: path.to_owned(),
            fallback_session: fallback_session.to_owned(),
            include_tool_output,
            state: FileState::default(),
        }
    }

    pub fn session_id(&self) -> String {
        self.state
            .session
            .clone()
            .unwrap_or_else(|| self.fallback_session.clone())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn event(
        &self,
        line_no: u64,
        entry: &str,
        event_id: String,
        parent_id: Option<String>,
        time_ms: Option<i64>,
        role: &str,
        kind: &str,
    ) -> Event {
        Event {
            v: EVENT_VERSION,
            format: self.format.to_owned(),
            source: self.source.clone(),
            path: self.path.clone(),
            line: line_no,
            session: self.session_id(),
            entry: entry.to_owned(),
            event_id,
            parent_id,
            time_ms,
            role: role.to_owned(),
            kind: kind.to_owned(),
            speaker: match role {
                "user" => "You",
                "assistant" => "Assistant",
                _ => "Tool",
            }
            .to_owned(),
            text: None,
            tool_text: None,
            tool: None,
            outcome: None,
            project: None,
            model: None,
        }
    }
}

/// Timestamp as milliseconds: integers are epoch milliseconds, strings are RFC 3339.
pub(crate) fn time_ms(value: Option<&serde_json::Value>) -> Option<i64> {
    match value {
        Some(serde_json::Value::Number(n)) => n.as_i64(),
        Some(serde_json::Value::String(s)) => jld_core::datetime::parse_rfc3339_millis(s),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_cleaned_lexically() {
        assert_eq!(clean_path("/a/b/../c//d/./"), Some("/a/c/d".to_owned()));
        assert_eq!(clean_path("/.."), Some("/".to_owned()));
        assert!(is_within("/", "/a"));
        assert_eq!(clean_path("relative/x"), None);
        assert!(is_within("/a/b", "/a/b"));
        assert!(is_within("/a/b", "/a/b/c/d"));
        assert!(!is_within("/a/b", "/a/bc"));
        assert!(!is_within("/a/b", "/a"));
    }

    #[test]
    fn counts_add_up_per_line() {
        let mut c = Counts::default();
        c.add(&LineOutcome::Blank);
        c.add(&LineOutcome::Events(Vec::new()));
        c.add(&LineOutcome::Excluded(Exclusion::Hidden));
        c.add(&LineOutcome::Malformed("invalid_json"));
        c.add(&LineOutcome::Unrecognized);
        assert_eq!(c.recognized, 1);
        assert_eq!(c.without_events(), 3);
    }

    #[test]
    fn detection_uses_key_names() {
        assert_eq!(
            detect_format(br#"{"type":"message","id":"a","parentId":null}"#),
            Some(PI)
        );
        assert_eq!(
            detect_format(br#"{"type":"user","parentUuid":null,"sessionId":"s","cwd":"/x"}"#),
            Some(CLAUDE_CODE)
        );
        assert_eq!(detect_format(br#"{"type":"system","subtype":"x"}"#), None);
        assert_eq!(detect_format(b"[1]"), None);
    }

    #[test]
    fn unknown_format_is_an_error() {
        assert!(normalizer("codex", "s", "p", "f", false).is_err());
        assert_eq!(
            unsupported_filters(
                PI,
                Requested {
                    role: true,
                    tool: true,
                    failure: true
                }
            ),
            Vec::<&str>::new()
        );
    }
}
