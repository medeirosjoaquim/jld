//! # jld-core
//!
//! Pure, dependency-light building blocks for JLD. Nothing in this crate touches
//! the filesystem, Tantivy, or the clock: every function is deterministic and
//! unit-testable. The engine (`jld-engine`) and the CLI (`jld-cli`) are built on
//! top of the types defined here.
//!
//! Modules:
//! - [`schema`]   — collection schema (TOML): text / keyword / integer / boolean fields, mode, include globs.
//! - [`analyzer`] — the versioned Unicode tokenizer shared by indexing and query time.
//! - [`record`]   — JSONL record validation and JSON Pointer extraction (duplicate keys, depth, UTF-8).
//! - [`datetime`] — RFC 3339 parsing for `datetime` fields (ISO-8601 strings or epoch ms).
//! - [`id`]       — reversible, URL-safe record IDs.
//! - [`filter`]   — `--where` expression parsing and schema validation.
//! - [`query`]    — free-text query parsing (terms and quoted phrases) into analyzed clauses.
//! - [`error`]    — shared error kinds and the process exit-code mapping.
//!
//! ## Analyzer invariants (shared by every module)
//! - Tokens are maximal runs of Unicode alphanumeric characters (`char::is_alphanumeric`),
//!   lowercased with Unicode simple lowercase mapping. No stemming, no stop words.
//! - Positions are sequential per value; a gap of [`analyzer::POSITION_GAP`] is inserted
//!   between consecutive values of the same field so a phrase can never bridge two values.
//! - Terms longer than [`analyzer::MAX_TERM_BYTES`] are rejected explicitly, never dropped silently.

pub mod analyzer;
pub mod datetime;
pub mod error;
pub mod filter;
pub mod id;
pub mod query;
pub mod record;
pub mod schema;

/// Format version of the on-disk index. Bump when the Tantivy schema or the
/// payload/manifest layout changes in an incompatible way.
pub const INDEX_FORMAT_VERSION: u32 = 1;

/// Default maximum length of one physical line in bytes (8 MiB).
pub const DEFAULT_MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Maximum JSON nesting depth accepted by the record validator.
pub const MAX_DEPTH: usize = 128;

/// Maximum number of error reports printed per update before only totals are kept.
pub const MAX_ERROR_REPORTS: usize = 20;

/// Default number of results returned by `search`.
pub const DEFAULT_K: usize = 10;

/// Maximum number of results `search` may return.
pub const MAX_K: usize = 1_000;

/// Maximum number of Unicode characters in a search result preview.
pub const PREVIEW_CHARS: usize = 240;
