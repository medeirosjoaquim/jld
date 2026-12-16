//! One normalized conversation model used by every source reader, target writer and check.

use serde_json::Value;

use crate::{ConversionCounts, RoundTrip, SessionInfo};

/// Image data carried by a message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageData {
    pub media_type: String,
    pub data: String,
}

/// One convertible conversation item.
#[derive(Debug, Clone)]
pub enum ItemKind {
    User {
        text: Option<String>,
        images: Vec<ImageData>,
    },
    Assistant {
        text: String,
    },
    ToolCall {
        call_id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        call_id: String,
        output: String,
        images: Vec<ImageData>,
        is_error: Option<bool>,
    },
}

/// A conversation item with its timestamp and model context.
#[derive(Debug, Clone)]
pub struct Item {
    pub time_ms: Option<i64>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub kind: ItemKind,
}

/// Source records that do not convert, counted by category.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceStats {
    pub reasoning: u64,
    pub developer_messages: u64,
    pub injected_context: u64,
    pub duplicate_events: u64,
    pub bookkeeping: u64,
    pub unsupported_content: u64,
    pub dropped_images: u64,
    pub malformed_lines: u64,
}

/// A full-fidelity source session parsed into the normalized model.
#[derive(Debug, Clone)]
pub struct Transcript {
    pub info: SessionInfo,
    pub created_ms: Option<i64>,
    pub items: Vec<Item>,
    pub stats: SourceStats,
}

/// Result of re-reading and structurally checking a generated transcript.
#[derive(Debug, Clone, Default)]
pub struct CheckOutcome {
    pub errors: Vec<String>,
    pub roundtrip: RoundTrip,
}

/// Generated transcript before/after writing.
#[derive(Debug, Clone, Default)]
pub struct Built {
    pub lines: Vec<String>,
    pub counts: ConversionCounts,
    pub warnings: Vec<String>,
    pub unmatched_results: u64,
    pub unsupported_tools: u64,
}
