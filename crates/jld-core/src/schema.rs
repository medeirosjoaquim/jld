//! Collection schema.
//!
//! A schema is a TOML document:
//!
//! ```toml
//! include = ["**/*.jsonl", "**/*.ndjson"]
//! mode = "mutable"            # or "append-only"
//! text = [{ path = "/message", boost = 2.0 }]
//! keyword = ["/service", "/trace"]
//! integer = ["/ts", "/status"]
//! boolean = []
//! ```
//!
//! Rules (see JLD.SPEC.MD §2–§3):
//! - Every `path` is a JSON Pointer (`/a/b`, `~1` for `/`, `~0` for `~`).
//! - A pointer may appear in **both** `text` and `keyword` (indexed both ways).
//! - The same pointer may not appear twice in the same list; a duplicate is a schema error.
//! - Typed filters (`--where`) are only allowed on pointers declared in `keyword`,
//!   `integer` or `boolean`. Text-only pointers cannot be filtered.
//! - With no schema file, [`Schema::default_schema`] is used: every string leaf of every
//!   record is indexed into one shared text field, separated by position gaps, and no
//!   typed filters are available.
//! - `include` defaults to `["**/*.jsonl", "**/*.ndjson"]`. Patterns are gitignore-style
//!   globs matched against the path relative to the collection root.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fmt::Write as _;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::analyzer::ANALYZER_VERSION;
use crate::record::parse_pointer;

static DEFAULT_INCLUDE: LazyLock<[String; 2]> =
    LazyLock::new(|| ["**/*.jsonl".into(), "**/*.ndjson".into()]);

/// Indexing mode for files of the collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Re-index a whole file when its content changes (default).
    #[default]
    Mutable,
    /// The producer only appends; resume from the last committed checkpoint.
    AppendOnly,
}

/// A text-searchable field: a JSON Pointer and a positive BM25 boost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextField {
    /// JSON Pointer of the value(s) to index.
    pub path: String,
    /// BM25 boost applied to this field. Must be finite and `> 0`. Defaults to `1.0`.
    #[serde(default = "default_boost")]
    pub boost: f32,
}

fn default_boost() -> f32 {
    1.0
}

/// The kind(s) of indexing declared for a pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FieldKind {
    /// Full-text with the given boost.
    Text(f32),
    /// Exact, case- and punctuation-preserving keyword term.
    Keyword,
    /// Signed 64-bit integer (also usable for ranges).
    Integer,
    /// Boolean term.
    Boolean,
    /// Timestamp stored as epoch milliseconds (from an integer or an RFC 3339 string).
    Datetime,
}

/// Payload compression codec. A storage knob only: it does not change what is indexed
/// or how queries run, is not part of the schema fingerprint, and payload files written
/// with different codecs mix freely (the manifest records which codec each file uses).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PayloadCodec {
    /// LZ4 blocks: fastest random lookup (~10 µs per 64 KiB block), ~2× compression.
    #[default]
    Lz4,
    /// zstd level 3 blocks: ~3–4× compression at ~0.1–0.3 ms per block.
    Zstd,
}

/// Default target uncompressed size of a payload block (see `Schema::payload_block_bytes`).
pub const DEFAULT_PAYLOAD_BLOCK_BYTES: usize = 64 * 1024;
/// Smallest allowed payload block.
pub const MIN_PAYLOAD_BLOCK_BYTES: usize = 16 * 1024;
/// Largest allowed payload block.
pub const MAX_PAYLOAD_BLOCK_BYTES: usize = 64 * 1024 * 1024;

fn default_payload_block_bytes() -> usize {
    DEFAULT_PAYLOAD_BLOCK_BYTES
}

/// A validated collection schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    /// Glob patterns for files to index, relative to the root. Empty means the default.
    #[serde(default)]
    pub include: Vec<String>,
    /// Indexing mode.
    #[serde(default)]
    pub mode: Mode,
    /// Text fields with boosts.
    #[serde(default)]
    pub text: Vec<TextField>,
    /// Exact keyword pointers.
    #[serde(default)]
    pub keyword: Vec<String>,
    /// Signed 64-bit integer pointers.
    #[serde(default)]
    pub integer: Vec<String>,
    /// Boolean pointers.
    #[serde(default)]
    pub boolean: Vec<String>,
    /// Datetime pointers: values are integers (epoch milliseconds) or RFC 3339 strings,
    /// indexed as epoch milliseconds so range filters work on either spelling.
    #[serde(default)]
    pub datetime: Vec<String>,
    /// Payload compression codec (storage only).
    #[serde(default)]
    pub payload_codec: PayloadCodec,
    /// Target uncompressed size of a payload block. Smaller blocks mean cheaper random
    /// lookups (one block is decompressed per hit) at a slightly larger index.
    #[serde(default = "default_payload_block_bytes")]
    pub payload_block_bytes: usize,
}

/// Errors produced while loading or validating a schema.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    /// The TOML could not be parsed.
    #[error("schema is not valid TOML: {0}")]
    Toml(String),
    /// A structural/validation problem.
    #[error("{0}")]
    Invalid(String),
}

impl Schema {
    /// Parse and validate a schema from TOML text.
    pub fn from_toml(s: &str) -> Result<Schema, SchemaError> {
        let schema: Schema = toml::from_str(s).map_err(|e| SchemaError::Toml(e.to_string()))?;
        schema.validate()?;
        Ok(schema)
    }

    /// Parse and validate a schema from a TOML file on disk.
    pub fn from_file(path: &std::path::Path) -> Result<Schema, SchemaError> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            SchemaError::Invalid(format!("cannot read schema file {}: {e}", path.display()))
        })?;
        Schema::from_toml(&text)
    }

    /// The schema used when a collection is added without `--schema`: all string leaves
    /// in one shared text field (`include` defaults, `mode = mutable`, no typed fields).
    pub fn default_schema() -> Schema {
        Schema {
            include: Vec::new(),
            mode: Mode::Mutable,
            text: Vec::new(),
            keyword: Vec::new(),
            integer: Vec::new(),
            boolean: Vec::new(),
            datetime: Vec::new(),
            payload_codec: PayloadCodec::default(),
            payload_block_bytes: DEFAULT_PAYLOAD_BLOCK_BYTES,
        }
    }

    /// `true` when this schema is the default "all string leaves" schema
    /// (no explicit `text`, `keyword`, `integer` or `boolean` declarations).
    pub fn is_default(&self) -> bool {
        self.text.is_empty()
            && self.keyword.is_empty()
            && self.integer.is_empty()
            && self.boolean.is_empty()
            && self.datetime.is_empty()
    }

    /// The include globs, or the defaults when empty.
    pub fn include_patterns(&self) -> &[String] {
        if self.include.is_empty() {
            &*DEFAULT_INCLUDE
        } else {
            &self.include
        }
    }

    /// Serialize back to canonical TOML (used to copy the schema into the collection
    /// definition). Keys are emitted in a fixed order so the output is stable.
    pub fn to_toml(&self) -> Result<String, SchemaError> {
        let mut out = String::new();
        if !self.include.is_empty() {
            push_entry(&mut out, "include", &self.include)?;
        }
        push_entry(&mut out, "mode", &self.mode)?;
        push_entry(&mut out, "text", &self.text)?;
        push_entry(&mut out, "keyword", &self.keyword)?;
        push_entry(&mut out, "integer", &self.integer)?;
        push_entry(&mut out, "boolean", &self.boolean)?;
        if !self.datetime.is_empty() {
            push_entry(&mut out, "datetime", &self.datetime)?;
        }
        if self.payload_codec != PayloadCodec::default() {
            push_entry(&mut out, "payload_codec", &self.payload_codec)?;
        }
        if self.payload_block_bytes != DEFAULT_PAYLOAD_BLOCK_BYTES {
            push_entry(&mut out, "payload_block_bytes", &self.payload_block_bytes)?;
        }
        Ok(out)
    }

    /// Structural validation: pointers are well-formed, no duplicate pointer within a
    /// list, boosts are finite and positive, include patterns are non-empty strings.
    pub fn validate(&self) -> Result<(), SchemaError> {
        if self.include.iter().any(|p| p.trim().is_empty()) {
            return Err(SchemaError::Invalid(
                "include patterns must not be empty".into(),
            ));
        }
        check_pointers("text", self.text.iter().map(|t| t.path.as_str()))?;
        check_pointers("keyword", self.keyword.iter().map(String::as_str))?;
        check_pointers("integer", self.integer.iter().map(String::as_str))?;
        check_pointers("boolean", self.boolean.iter().map(String::as_str))?;
        check_pointers("datetime", self.datetime.iter().map(String::as_str))?;
        for t in &self.text {
            if !(t.boost.is_finite() && t.boost > 0.0) {
                return Err(SchemaError::Invalid(format!(
                    "text: boost of {:?} must be a finite number greater than 0 (got {})",
                    t.path, t.boost
                )));
            }
        }
        if !(MIN_PAYLOAD_BLOCK_BYTES..=MAX_PAYLOAD_BLOCK_BYTES).contains(&self.payload_block_bytes)
        {
            return Err(SchemaError::Invalid(format!(
                "payload_block_bytes must be between {MIN_PAYLOAD_BLOCK_BYTES} and {MAX_PAYLOAD_BLOCK_BYTES} (got {})",
                self.payload_block_bytes
            )));
        }
        Ok(())
    }

    /// All declared kinds for a pointer, in a stable order (Text, Keyword, Integer, Boolean, Datetime).
    /// Empty when the pointer is not declared. Returns an error if `pointer` is not a
    /// valid JSON Pointer.
    pub fn kinds_of(&self, pointer: &str) -> Result<Vec<FieldKind>, SchemaError> {
        parse_pointer(pointer).map_err(|e| SchemaError::Invalid(e.to_string()))?;
        // Escaping is canonical (`~` and `/` must always be escaped), so comparing the
        // pointer strings is the same as comparing their reference tokens.
        let declared = |list: &[String]| list.iter().any(|p| p == pointer);
        let mut kinds = Vec::new();
        kinds.extend(self.text_boost(pointer).map(FieldKind::Text));
        kinds.extend(declared(&self.keyword).then_some(FieldKind::Keyword));
        kinds.extend(declared(&self.integer).then_some(FieldKind::Integer));
        kinds.extend(declared(&self.boolean).then_some(FieldKind::Boolean));
        kinds.extend(declared(&self.datetime).then_some(FieldKind::Datetime));
        Ok(kinds)
    }

    /// Boost of the text field for `pointer`, if declared as text.
    pub fn text_boost(&self, pointer: &str) -> Option<f32> {
        self.text
            .iter()
            .find(|t| t.path == pointer)
            .map(|t| t.boost)
    }

    /// Text fields in declaration order.
    pub fn text_fields(&self) -> &[TextField] {
        &self.text
    }

    /// Stable fingerprint of the schema + analyzer version, used in manifests to detect
    /// collections indexed under different rules. Hex-encoded BLAKE3 digest.
    ///
    /// Covers the *effective* include patterns, so spelling out the defaults does not
    /// change the fingerprint.
    pub fn fingerprint(&self) -> String {
        // Strings are written with `{:?}` (quoted and escaped) and every list with its
        // length, so two different schemas cannot produce the same canonical text.
        let mut c = format!(
            "jld-schema\nformat={}\nanalyzer={ANALYZER_VERSION}\ndefault={}\nmode={:?}\n",
            crate::INDEX_FORMAT_VERSION,
            self.is_default(),
            self.mode,
        );
        let _ = writeln!(c, "text {}", self.text.len());
        for t in &self.text {
            let _ = writeln!(c, "{:?} {:08x}", t.path, t.boost.to_bits());
        }
        for (name, list) in [
            ("keyword", self.keyword.as_slice()),
            ("integer", &self.integer),
            ("boolean", &self.boolean),
            ("datetime", &self.datetime),
            ("include", self.include_patterns()),
        ] {
            let _ = writeln!(c, "{name} {}", list.len());
            for item in list {
                let _ = writeln!(c, "{item:?}");
            }
        }
        blake3::hash(c.as_bytes()).to_hex().to_string()
    }
}

/// Append `key = <value>` with the value in inline TOML form.
fn push_entry<T: Serialize + ?Sized>(
    out: &mut String,
    key: &str,
    value: &T,
) -> Result<(), SchemaError> {
    let mut inline = String::new();
    value
        .serialize(toml::ser::ValueSerializer::new(&mut inline))
        .map_err(|e| SchemaError::Invalid(format!("cannot serialize schema: {e}")))?;
    let _ = writeln!(out, "{key} = {inline}");
    Ok(())
}

/// Every pointer of one list is well-formed and appears once.
fn check_pointers<'a>(
    list: &str,
    pointers: impl Iterator<Item = &'a str>,
) -> Result<(), SchemaError> {
    let mut seen = HashSet::new();
    for p in pointers {
        parse_pointer(p).map_err(|e| SchemaError::Invalid(format!("{list}: {e}")))?;
        if !seen.insert(p) {
            return Err(SchemaError::Invalid(format!(
                "{list}: duplicate pointer {p:?}"
            )));
        }
    }
    Ok(())
}

impl fmt::Display for Schema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.to_toml() {
            Ok(s) => write!(f, "{s}"),
            Err(e) => write!(f, "<invalid schema: {e}>"),
        }
    }
}

/// Per-update counters, keyed by error class name. Kept here so the engine, CLI and
/// reference evaluator all report the same vocabulary.
pub type ErrorCounts = BTreeMap<String, u64>;

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"
        include = ["**/*.jsonl"]
        mode = "append-only"
        text = [{ path = "/message", boost = 2.5 }, { path = "/a~1b" }]
        keyword = ["/service", "/message"]
        integer = ["/ts"]
        boolean = ["/ok"]
    "#;

    fn invalid(s: &str) -> String {
        match Schema::from_toml(s) {
            Err(SchemaError::Invalid(m)) => m,
            other => panic!("{s}: expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn parses_with_defaults() {
        let s = Schema::from_toml(FULL).unwrap();
        assert_eq!(s.mode, Mode::AppendOnly);
        assert_eq!(s.text_boost("/message"), Some(2.5));
        assert_eq!(s.text_boost("/a~1b"), Some(1.0));
        assert_eq!(s.text_boost("/service"), None);
        assert_eq!(
            s.kinds_of("/message").unwrap(),
            vec![FieldKind::Text(2.5), FieldKind::Keyword]
        );
        assert!(!s.is_default());
        assert_eq!(Schema::from_toml("").unwrap(), Schema::default_schema());
    }

    #[test]
    fn rejects_invalid() {
        for bad in [
            "nope = 1",
            "mode = \"x\"",
            "text = [{ path = \"/a\", bost = 1.0 }]",
            "= 1",
        ] {
            assert!(
                matches!(Schema::from_toml(bad), Err(SchemaError::Toml(_))),
                "{bad}"
            );
        }
        assert!(invalid("keyword = [\"a\"]").contains("keyword"));
        assert!(invalid("integer = [\"/a~2\"]").contains("bad escape"));
        assert!(invalid("boolean = [\"/a\", \"/a\"]").contains("duplicate pointer \"/a\""));
        assert!(
            invalid("text = [{ path = \"/a\" }, { path = \"/a\", boost = 2 }]")
                .contains("duplicate")
        );
        assert!(invalid("include = [\"\"]").contains("include"));
        for boost in ["0", "0.0", "-1.0", "nan", "inf", "1e300"] {
            assert!(
                invalid(&format!("text = [{{ path = \"/a\", boost = {boost} }}]"))
                    .contains("boost"),
                "{boost}"
            );
        }
    }

    #[test]
    fn from_file_reports_the_path() {
        let e = Schema::from_file(std::path::Path::new("/nonexistent/jld.toml")).unwrap_err();
        assert!(e.to_string().contains("/nonexistent/jld.toml"));
    }

    #[test]
    fn toml_round_trips_in_fixed_order() {
        let mut s = Schema::from_toml(FULL).unwrap();
        assert_eq!(
            s.to_toml().unwrap(),
            concat!(
                "include = [\"**/*.jsonl\"]\n",
                "mode = \"append-only\"\n",
                "text = [{ path = \"/message\", boost = 2.5 }, { path = \"/a~1b\", boost = 1.0 }]\n",
                "keyword = [\"/service\", \"/message\"]\n",
                "integer = [\"/ts\"]\n",
                "boolean = [\"/ok\"]\n",
            )
        );
        s.keyword.push("/we\"ird\\ '\n日本".into());
        for boost in [0.1, 1.0 / 3.0, f32::MIN_POSITIVE, f32::MAX] {
            s.text[0].boost = boost;
            assert_eq!(Schema::from_toml(&s.to_toml().unwrap()).unwrap(), s);
        }
        let d = Schema::default_schema();
        assert!(!d.to_toml().unwrap().contains("include"));
        assert_eq!(Schema::from_toml(&d.to_toml().unwrap()).unwrap(), d);
    }

    #[test]
    fn fingerprint_tracks_semantics() {
        let base = Schema::from_toml(FULL).unwrap();
        let fp = base.fingerprint();
        assert!(fp.len() == 64 && fp.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(fp, base.clone().fingerprint());

        let edits: [fn(&mut Schema); 7] = [
            |s| s.mode = Mode::Mutable,
            |s| s.text[0].boost = 2.0,
            |s| s.text.swap(0, 1),
            |s| s.keyword.swap(0, 1),
            |s| s.integer.extend(s.boolean.pop()),
            |s| s.keyword = vec!["/service\"\n\"/message".into()],
            |s| s.include.clear(),
        ];
        let mut seen = HashSet::from([fp, Schema::default_schema().fingerprint()]);
        for (i, edit) in edits.iter().enumerate() {
            let mut s = base.clone();
            edit(&mut s);
            assert!(
                seen.insert(s.fingerprint()),
                "edit {i} did not change the fingerprint"
            );
        }

        let mut explicit = Schema::default_schema();
        explicit.include = DEFAULT_INCLUDE.to_vec();
        assert_eq!(
            explicit.fingerprint(),
            Schema::default_schema().fingerprint()
        );
    }
}

#[cfg(test)]
mod storage_option_tests {
    use super::*;

    #[test]
    fn storage_options_default_and_round_trip() {
        let d = Schema::default_schema();
        assert_eq!(d.payload_codec, PayloadCodec::Lz4);
        assert_eq!(d.payload_block_bytes, DEFAULT_PAYLOAD_BLOCK_BYTES);
        assert!(
            !d.to_toml().unwrap().contains("payload_"),
            "defaults are not emitted"
        );
        let s =
            Schema::from_toml("payload_codec = \"zstd\"\npayload_block_bytes = 1048576\n").unwrap();
        assert_eq!(s.payload_codec, PayloadCodec::Zstd);
        assert_eq!(s.payload_block_bytes, 1 << 20);
        let again = Schema::from_toml(&s.to_toml().unwrap()).unwrap();
        assert_eq!(s, again);
        assert_eq!(
            s.to_toml().unwrap(),
            "mode = \"mutable\"\ntext = []\nkeyword = []\ninteger = []\nboolean = []\npayload_codec = \"zstd\"\npayload_block_bytes = 1048576\n"
        );
    }

    #[test]
    fn storage_options_do_not_change_the_fingerprint() {
        let a = Schema::default_schema();
        let mut b = a.clone();
        b.payload_codec = PayloadCodec::Zstd;
        b.payload_block_bytes = 1 << 20;
        assert_eq!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn datetime_pointers_round_trip_and_fingerprint() {
        let s = Schema::from_toml("datetime = [\"/timestamp\"]").unwrap();
        let again = Schema::from_toml(&s.to_toml().unwrap()).unwrap();
        assert_eq!(s, again);
        assert!(s.to_toml().unwrap().contains("datetime = [\"/timestamp\"]"));
        assert!(matches!(
            s.kinds_of("/timestamp").unwrap().as_slice(),
            [FieldKind::Datetime]
        ));
        let other = Schema::from_toml("").unwrap();
        assert_ne!(s.fingerprint(), other.fingerprint());
    }

    #[test]
    fn storage_options_are_validated() {
        assert!(Schema::from_toml("payload_block_bytes = 1024").is_err());
        assert!(Schema::from_toml("payload_block_bytes = 0").is_err());
        assert!(Schema::from_toml("payload_codec = \"gzip\"").is_err());
        assert!(Schema::from_toml("payload_block_bytes = 65536").is_ok());
    }
}
