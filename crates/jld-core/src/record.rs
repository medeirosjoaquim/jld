//! JSONL record validation and JSON Pointer extraction (JLD.SPEC.MD §3 "Framing", "Fields").
//!
//! A *record* is one physical line (LF or CRLF delimited) whose bytes, excluding the
//! delimiter, are a UTF-8 JSON **object**. The validator rejects:
//!
//! - invalid UTF-8 (`RecordErrorKind::NotUtf8`),
//! - malformed JSON (`InvalidJson`),
//! - a non-object root such as an array, string or number (`NotAnObject`),
//! - duplicate keys in any object (`DuplicateKey`),
//! - nesting deeper than [`crate::MAX_DEPTH`] (`TooDeep`).
//!
//! Blank lines are **not** records: the framer counts them in line numbers and skips them.
//!
//! Field extraction uses JSON Pointer (RFC 6901) with `~1` → `/` and `~0` → `~`. A pointer
//! naming a terminal **array** contributes each scalar element as an independent value;
//! objects inside arrays contribute nothing. Missing pointers and `null` contribute nothing.
//! A value of an incompatible type (e.g. string `"500"` for an integer field, a float, or an
//! unsigned integer above `i64::MAX`) is a counted [`FieldError`] and **only that value** is
//! omitted. Strings are never coerced to numbers.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashSet;
use std::fmt;

use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::schema::Schema;

/// A string borrowed from the input when possible, owned when JSON escapes forced a copy.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Text<'a> {
    /// Borrowed directly from the line.
    Borrowed(&'a str),
    /// Allocated because the JSON contained escape sequences.
    Owned(String),
}

impl<'a> Text<'a> {
    pub fn as_str(&self) -> &str {
        match self {
            Text::Borrowed(s) => s,
            Text::Owned(s) => s,
        }
    }

    fn to_cow(&self) -> Cow<'a, str> {
        match self {
            Text::Borrowed(s) => Cow::Borrowed(s),
            Text::Owned(s) => Cow::Owned(s.clone()),
        }
    }
}

impl std::ops::Deref for Text<'_> {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for Text<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A validated JSON value node. Strings borrow from the input line when possible.
#[derive(Debug, Clone, PartialEq)]
pub enum Node<'a> {
    Null,
    Bool(bool),
    /// Integer that fits in `i64`.
    Int(i64),
    /// Non-negative integer above `i64::MAX`. Incompatible with integer fields.
    UInt(u64),
    Float(f64),
    Str(Text<'a>),
    Array(Vec<Node<'a>>),
    /// Object entries in document order; keys are unique (validated).
    Object(Vec<(Text<'a>, Node<'a>)>),
}

/// A scalar extracted by [`Record::values`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scalar<'a> {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Str(&'a str),
}

/// Class of a record-level validation failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordErrorKind {
    NotUtf8,
    InvalidJson,
    NotAnObject,
    DuplicateKey,
    TooDeep,
}

impl RecordErrorKind {
    /// Stable name used in error counters and reports.
    pub fn as_str(&self) -> &'static str {
        match self {
            RecordErrorKind::NotUtf8 => "not_utf8",
            RecordErrorKind::InvalidJson => "invalid_json",
            RecordErrorKind::NotAnObject => "not_an_object",
            RecordErrorKind::DuplicateKey => "duplicate_key",
            RecordErrorKind::TooDeep => "too_deep",
        }
    }
}

/// A record-level validation failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordError {
    pub kind: RecordErrorKind,
    pub message: String,
}

impl fmt::Display for RecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.as_str(), self.message)
    }
}

impl std::error::Error for RecordError {}

/// Malformed JSON Pointer syntax.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PointerError {
    /// Pointer does not start with `/` (the empty pointer is allowed and names the root).
    #[error("invalid JSON Pointer {0:?}: must be empty or start with '/'")]
    NoLeadingSlash(String),
    /// An escape `~` is not followed by `0` or `1`.
    #[error("invalid JSON Pointer {0:?}: bad escape at byte {1}")]
    BadEscape(String, usize),
}

/// Class of a per-value field error (counted, non-fatal unless `--strict`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FieldErrorKind {
    TypeMismatch,
    IntegerOutOfRange,
    OversizedTerm,
}

impl FieldErrorKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            FieldErrorKind::TypeMismatch => "type_mismatch",
            FieldErrorKind::IntegerOutOfRange => "integer_out_of_range",
            FieldErrorKind::OversizedTerm => "oversized_term",
        }
    }
}

impl fmt::Display for FieldErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A counted field error for one pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub pointer: String,
    pub kind: FieldErrorKind,
}

/// A validated record. Holds the object entries of the root in document order.
#[derive(Debug, Clone, PartialEq)]
pub struct Record<'a> {
    root: Vec<(Text<'a>, Node<'a>)>,
}

impl<'a> Record<'a> {
    /// Validate and parse one line (without its delimiter). Blank lines are rejected by
    /// the framer before reaching this function; an empty input is `InvalidJson`.
    pub fn parse(line: &'a [u8]) -> Result<Record<'a>, RecordError> {
        let error = |kind, message: String| RecordError { kind, message };
        let text = std::str::from_utf8(line)
            .map_err(|e| error(RecordErrorKind::NotUtf8, e.to_string()))?;

        let violation = Cell::new(None);
        let mut de = serde_json::Deserializer::from_str(text);
        // serde_json's own limit stops at 127 levels; `NodeSeed` enforces MAX_DEPTH instead.
        de.disable_recursion_limit();
        let root = NodeSeed {
            depth: 0,
            violation: &violation,
        }
        .deserialize(&mut de)
        .and_then(|node| de.end().map(|()| node))
        .map_err(|e| {
            error(
                violation.get().unwrap_or(RecordErrorKind::InvalidJson),
                e.to_string(),
            )
        })?;
        match root {
            Node::Object(root) => Ok(Record { root }),
            _ => Err(error(
                RecordErrorKind::NotAnObject,
                "record is not a JSON object".into(),
            )),
        }
    }

    /// Root object entries in document order.
    pub fn entries(&self) -> &[(Text<'a>, Node<'a>)] {
        &self.root
    }

    /// Look up a key in the root object.
    pub fn get(&self, key: &str) -> Option<&Node<'a>> {
        find(&self.root, key)
    }

    /// Values reachable through `pointer`. Terminal arrays contribute their scalar
    /// elements in order; objects (directly or inside arrays) contribute nothing;
    /// missing paths and `null` contribute nothing.
    ///
    /// A `*` reference token matches **every** element of an array or every value of an
    /// object at that position, so `/message/content/*/text` selects the text of every
    /// content part — the shape of LLM transcripts and chunked documents. The wildcard
    /// extends RFC 6901; a key literally named `*` is therefore addressed by it.
    pub fn values(&'a self, pointer: &str) -> Result<Vec<Scalar<'a>>, PointerError> {
        check_pointer(pointer)?;
        Ok(self.scalars(pointer))
    }

    /// Scalars at `pointer`, which must be syntactically valid.
    fn scalars(&'a self, pointer: &str) -> Vec<Scalar<'a>> {
        let mut out = Vec::new();
        for node in self.resolve_all(pointer) {
            match node {
                Node::Array(items) => out.extend(items.iter().filter_map(Node::as_scalar)),
                // A `null` at the pointer target contributes nothing (as before the wildcard).
                Node::Null => {}
                node => out.extend(Node::as_scalar(node)),
            }
        }
        out
    }

    /// Nodes reachable through `pointer`, with `*` fanning out over arrays and objects.
    /// Empty when the path is missing or names the root itself.
    fn resolve_all(&'a self, pointer: &str) -> Vec<&'a Node<'a>> {
        let mut tokens = raw_tokens(pointer).map(unescape_token);
        let mut current: Vec<&'a Node<'a>> = Vec::new();
        match tokens.next() {
            None => return current,
            Some(token) => {
                if token == "*" {
                    current.extend(self.root.iter().map(|(_, n)| n));
                } else if let Some(n) = self.get(&token) {
                    current.push(n);
                }
            }
        }
        for token in tokens {
            let wildcard = token == "*";
            let mut next: Vec<&'a Node<'a>> = Vec::new();
            for node in current {
                match node {
                    Node::Object(entries) if wildcard => {
                        next.extend(entries.iter().map(|(_, n)| n))
                    }
                    Node::Object(entries) => next.extend(find(entries, &token)),
                    Node::Array(items) if wildcard => next.extend(items.iter()),
                    Node::Array(items) => {
                        next.extend(array_index(&token).and_then(|i| items.get(i)))
                    }
                    _ => {}
                }
            }
            current = next;
        }
        current
    }

    /// Every string leaf in the document (depth-first, document order) with its JSON
    /// Pointer. Array elements are addressed by index (`/tags/0`). This is the input of
    /// the default schema's shared text field.
    pub fn string_leaves(&self) -> Vec<(String, &str)> {
        let mut leaves = Vec::new();
        collect_object_leaves(&self.root, &mut String::new(), &mut leaves);
        leaves
    }
}

impl<'a> Node<'a> {
    /// `None` for arrays and objects.
    fn as_scalar(&'a self) -> Option<Scalar<'a>> {
        Some(match self {
            Node::Null => Scalar::Null,
            Node::Bool(b) => Scalar::Bool(*b),
            Node::Int(i) => Scalar::Int(*i),
            Node::UInt(u) => Scalar::UInt(*u),
            Node::Float(f) => Scalar::Float(*f),
            Node::Str(s) => Scalar::Str(s),
            Node::Array(_) | Node::Object(_) => return None,
        })
    }
}

/// Look up a key by content. `Text`'s derived `PartialEq` must not be used for this: it
/// distinguishes borrowed from owned strings.
fn find<'n, 'a>(entries: &'n [(Text<'a>, Node<'a>)], key: &str) -> Option<&'n Node<'a>> {
    entries
        .iter()
        .find(|(k, _)| k.as_str() == key)
        .map(|(_, v)| v)
}

/// RFC 6901 array index: ASCII digits without leading zeros.
fn array_index(token: &str) -> Option<usize> {
    let canonical = token == "0" || !token.starts_with('0');
    (canonical && token.bytes().all(|b| b.is_ascii_digit())).then(|| token.parse().ok())?
}

fn collect_object_leaves<'n>(
    entries: &'n [(Text<'_>, Node<'_>)],
    pointer: &mut String,
    leaves: &mut Vec<(String, &'n str)>,
) {
    for (key, value) in entries {
        collect_leaves(key, value, pointer, leaves);
    }
}

/// Visit `node`, addressed by `token` below `pointer`. `pointer` is restored on return.
fn collect_leaves<'n>(
    token: &str,
    node: &'n Node<'_>,
    pointer: &mut String,
    leaves: &mut Vec<(String, &'n str)>,
) {
    let parent_len = pointer.len();
    push_token(pointer, token);
    match node {
        Node::Str(s) => leaves.push((pointer.clone(), s)),
        Node::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                collect_leaves(&i.to_string(), item, pointer, leaves);
            }
        }
        Node::Object(entries) => collect_object_leaves(entries, pointer, leaves),
        _ => {}
    }
    pointer.truncate(parent_len);
}

/// Objects with more keys than this switch from a linear scan to a hash set when checking
/// for duplicates, so a hostile line with many keys cannot cause quadratic work.
const LINEAR_KEY_SCAN: usize = 32;

/// Builds a [`Node`], enforcing the depth limit and unique keys.
#[derive(Clone, Copy)]
struct NodeSeed<'c> {
    /// Number of containers enclosing the value.
    depth: usize,
    /// Set just before failing for a reason other than JSON syntax.
    violation: &'c Cell<Option<RecordErrorKind>>,
}

impl NodeSeed<'_> {
    fn fail<E: serde::de::Error>(&self, kind: RecordErrorKind, message: String) -> E {
        self.violation.set(Some(kind));
        E::custom(message)
    }

    /// Seed for the children of a container at this position.
    fn descend<E: serde::de::Error>(self) -> Result<Self, E> {
        if self.depth >= crate::MAX_DEPTH {
            let message = format!("nesting exceeds {} levels", crate::MAX_DEPTH);
            return Err(self.fail(RecordErrorKind::TooDeep, message));
        }
        Ok(NodeSeed {
            depth: self.depth + 1,
            ..self
        })
    }
}

impl<'de> DeserializeSeed<'de> for NodeSeed<'_> {
    type Value = Node<'de>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Node<'de>, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for NodeSeed<'_> {
    type Value = Node<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_unit<E>(self) -> Result<Node<'de>, E> {
        Ok(Node::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Node<'de>, E> {
        Ok(Node::Bool(v))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Node<'de>, E> {
        Ok(Node::Int(v))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Node<'de>, E> {
        Ok(i64::try_from(v).map_or(Node::UInt(v), Node::Int))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Node<'de>, E> {
        Ok(Node::Float(v))
    }
    fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Node<'de>, E> {
        Ok(Node::Str(Text::Borrowed(v)))
    }
    fn visit_str<E>(self, v: &str) -> Result<Node<'de>, E> {
        Ok(Node::Str(Text::Owned(v.to_owned())))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node<'de>, A::Error> {
        let child = self.descend()?;
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(child)? {
            items.push(item);
        }
        Ok(Node::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node<'de>, A::Error> {
        let child = self.descend()?;
        let mut entries: Vec<(Text<'de>, Node<'de>)> = Vec::new();
        let mut seen: HashSet<Cow<'de, str>> = HashSet::new();
        while let Some(key) = map.next_key::<Text<'de>>()? {
            let duplicate = if entries.len() < LINEAR_KEY_SCAN {
                find(&entries, &key).is_some()
            } else {
                if seen.is_empty() {
                    seen.extend(entries.iter().map(|(k, _)| k.to_cow()));
                }
                !seen.insert(key.to_cow())
            };
            if duplicate {
                return Err(self.fail(
                    RecordErrorKind::DuplicateKey,
                    format!("duplicate key {:?}", key.as_str()),
                ));
            }
            entries.push((key, map.next_value_seed(child)?));
        }
        Ok(Node::Object(entries))
    }
}

/// Parse a JSON Pointer into its (unescaped) reference tokens. `""` yields an empty vec.
pub fn parse_pointer(pointer: &str) -> Result<Vec<String>, PointerError> {
    check_pointer(pointer)?;
    Ok(raw_tokens(pointer)
        .map(|t| unescape_token(t).into_owned())
        .collect())
}

/// Validate pointer syntax without allocating.
fn check_pointer(pointer: &str) -> Result<(), PointerError> {
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return Err(PointerError::NoLeadingSlash(pointer.to_owned()));
    }
    let bytes = pointer.as_bytes();
    match (0..bytes.len())
        .find(|&i| bytes[i] == b'~' && !matches!(bytes.get(i + 1), Some(b'0' | b'1')))
    {
        Some(i) => Err(PointerError::BadEscape(pointer.to_owned(), i)),
        None => Ok(()),
    }
}

/// Still-escaped reference tokens of a valid pointer.
fn raw_tokens(pointer: &str) -> impl Iterator<Item = &str> {
    pointer.split('/').skip(1)
}

fn unescape_token(raw: &str) -> Cow<'_, str> {
    if raw.contains('~') {
        // `~1` first, so that `~01` decodes to `~1` and not to `/`.
        Cow::Owned(raw.replace("~1", "/").replace("~0", "~"))
    } else {
        Cow::Borrowed(raw)
    }
}

/// Escape one reference token for inclusion in a JSON Pointer.
pub fn escape_token(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Build a JSON Pointer from reference tokens.
pub fn build_pointer(tokens: &[&str]) -> String {
    let mut pointer = String::new();
    for token in tokens {
        push_token(&mut pointer, token);
    }
    pointer
}

/// Append `/` and the escaped `token` to `pointer`.
fn push_token(pointer: &mut String, token: &str) {
    pointer.push('/');
    if token.contains(['~', '/']) {
        pointer.push_str(&escape_token(token));
    } else {
        pointer.push_str(token);
    }
}

/// Typed values extracted from one record for one schema.
///
/// `text`, `keyword`, `integer` and `boolean` are indexed in the same order as the
/// corresponding lists in [`Schema`]; entry *i* holds the values for pointer *i*.
/// `leaves` is only filled for the default schema ([`Schema::is_default`]).
#[derive(Debug, Default, PartialEq)]
pub struct ExtractedValues<'a> {
    pub text: Vec<Vec<&'a str>>,
    pub keyword: Vec<Vec<&'a str>>,
    pub integer: Vec<Vec<i64>>,
    pub boolean: Vec<Vec<bool>>,
    /// Datetime values as epoch milliseconds, in `schema.datetime` order.
    pub datetime: Vec<Vec<i64>>,
    /// (pointer, value) of every string leaf; populated only when `schema.is_default()`.
    pub leaves: Vec<(String, &'a str)>,
    pub field_errors: Vec<FieldError>,
}

/// Extract all declared fields of `schema` from `rec`, applying type rules.
///
/// For each declared pointer, each scalar produced by [`Record::values`] is converted:
/// - text/keyword: `Str` → kept; anything else → [`FieldErrorKind::TypeMismatch`].
/// - integer: `Int` → kept; `UInt` → [`FieldErrorKind::IntegerOutOfRange`]; anything else
///   (including `Float`, `Bool`, `Null`) → [`FieldErrorKind::TypeMismatch`].
/// - boolean: `Bool` → kept; anything else → [`FieldErrorKind::TypeMismatch`].
/// - datetime: `Int` → epoch milliseconds; `Str` → parsed as RFC 3339 (see
///   [`crate::datetime`]); `UInt` → [`FieldErrorKind::IntegerOutOfRange`]; anything else,
///   including a string that is not an RFC 3339 timestamp, → [`FieldErrorKind::TypeMismatch`].
///
/// Errors are reported per value, in pointer order, and never abort extraction.
///
/// `schema` must be valid ([`Schema::validate`]); a malformed pointer contributes nothing.
/// The extracted strings borrow from `rec` (see [`Record::values`]).
pub fn extract<'a>(rec: &'a Record<'_>, schema: &Schema) -> ExtractedValues<'a> {
    let mut out = ExtractedValues::default();
    if schema.is_default() {
        out.leaves = rec.string_leaves();
        return out;
    }

    fn string(value: Scalar<'_>) -> Result<&str, FieldErrorKind> {
        match value {
            Scalar::Str(s) => Ok(s),
            _ => Err(FieldErrorKind::TypeMismatch),
        }
    }
    fn integer(value: Scalar<'_>) -> Result<i64, FieldErrorKind> {
        match value {
            Scalar::Int(i) => Ok(i),
            Scalar::UInt(_) => Err(FieldErrorKind::IntegerOutOfRange),
            _ => Err(FieldErrorKind::TypeMismatch),
        }
    }
    fn boolean(value: Scalar<'_>) -> Result<bool, FieldErrorKind> {
        match value {
            Scalar::Bool(b) => Ok(b),
            _ => Err(FieldErrorKind::TypeMismatch),
        }
    }
    fn datetime(value: Scalar<'_>) -> Result<i64, FieldErrorKind> {
        match value {
            Scalar::Int(i) => Ok(i),
            Scalar::UInt(_) => Err(FieldErrorKind::IntegerOutOfRange),
            Scalar::Str(s) => {
                crate::datetime::parse_rfc3339_millis(s).ok_or(FieldErrorKind::TypeMismatch)
            }
            _ => Err(FieldErrorKind::TypeMismatch),
        }
    }

    let errors = &mut out.field_errors;
    out.text = schema
        .text
        .iter()
        .map(|t| extract_field(rec, &t.path, string, errors))
        .collect();
    out.keyword = schema
        .keyword
        .iter()
        .map(|p| extract_field(rec, p, string, errors))
        .collect();
    out.integer = schema
        .integer
        .iter()
        .map(|p| extract_field(rec, p, integer, errors))
        .collect();
    out.boolean = schema
        .boolean
        .iter()
        .map(|p| extract_field(rec, p, boolean, errors))
        .collect();
    out.datetime = schema
        .datetime
        .iter()
        .map(|p| extract_field(rec, p, datetime, errors))
        .collect();
    out
}

/// Convert every scalar at `pointer`, recording the ones `convert` refuses.
fn extract_field<'a, T>(
    rec: &'a Record<'_>,
    pointer: &str,
    convert: fn(Scalar<'a>) -> Result<T, FieldErrorKind>,
    errors: &mut Vec<FieldError>,
) -> Vec<T> {
    if check_pointer(pointer).is_err() {
        return Vec::new();
    }
    rec.scalars(pointer)
        .into_iter()
        .filter_map(|value| {
            convert(value)
                .map_err(|kind| {
                    errors.push(FieldError {
                        pointer: pointer.to_owned(),
                        kind,
                    })
                })
                .ok()
        })
        .collect()
}

impl<'de: 'a, 'a> Deserialize<'de> for Text<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Text<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string")
            }
            fn visit_borrowed_str<E: serde::de::Error>(self, v: &'de str) -> Result<Text<'de>, E> {
                Ok(Text::Borrowed(v))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Text<'de>, E> {
                Ok(Text::Owned(v.to_owned()))
            }
        }
        d.deserialize_str(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ptrs(s: &str) -> Vec<String> {
        parse_pointer(s).unwrap()
    }

    #[test]
    fn pointer_escaping() {
        assert_eq!(ptrs(""), Vec::<String>::new());
        assert_eq!(ptrs("/a~1b/~0c/d"), vec!["a/b", "~c", "d"]);
        assert!(parse_pointer("a/b").is_err());
        assert!(parse_pointer("/a~2b").is_err());
        assert_eq!(escape_token("a/b~c"), "a~1b~0c");
        assert_eq!(build_pointer(&["a/b", "~c"]), "/a~1b/~0c");
    }

    #[test]
    fn parses_and_borrows() {
        let line = br#"{"a":1,"b":"x","c":[true,null,1.5],"d":{"e":"y"}}"#;
        let r = Record::parse(line).unwrap();
        assert_eq!(r.get("a"), Some(&Node::Int(1)));
        assert_eq!(r.get("b"), Some(&Node::Str(Text::Borrowed("x"))));
        assert_eq!(
            r.values("/c").unwrap(),
            vec![Scalar::Bool(true), Scalar::Null, Scalar::Float(1.5)]
        );
        assert_eq!(r.values("/d/e").unwrap(), vec![Scalar::Str("y")]);
        assert!(r.values("/zzz").unwrap().is_empty());
    }

    #[test]
    fn escaped_strings_are_owned() {
        let r = Record::parse("{\"k\":\"a\\\"b\\nü\",\"a/b~c\":1}".as_bytes()).unwrap();
        assert_eq!(r.get("k"), Some(&Node::Str(Text::Owned("a\"b\nü".into()))));
        assert_eq!(r.values("/a~1b~0c").unwrap(), vec![Scalar::Int(1)]);
    }

    #[test]
    fn rejects_bad_records() {
        assert_eq!(
            Record::parse(b"[1,2]").unwrap_err().kind,
            RecordErrorKind::NotAnObject
        );
        assert_eq!(
            Record::parse(b"42").unwrap_err().kind,
            RecordErrorKind::NotAnObject
        );
        assert_eq!(
            Record::parse(b"{").unwrap_err().kind,
            RecordErrorKind::InvalidJson
        );
        assert_eq!(
            Record::parse(b"\"s\"").unwrap_err().kind,
            RecordErrorKind::NotAnObject
        );
        assert_eq!(
            Record::parse(&[0xff, 0xfe]).unwrap_err().kind,
            RecordErrorKind::NotUtf8
        );
        assert_eq!(
            Record::parse(b"{\"a\":1,\"a\":2}").unwrap_err().kind,
            RecordErrorKind::DuplicateKey
        );
        assert_eq!(
            Record::parse(b"{\"x\":{\"a\":1,\"a\":2}}")
                .unwrap_err()
                .kind,
            RecordErrorKind::DuplicateKey
        );
    }

    #[test]
    fn rejects_too_deep() {
        let mut s = String::new();
        for _ in 0..(crate::MAX_DEPTH + 1) {
            s.push_str("{\"a\":");
        }
        s.push('1');
        for _ in 0..(crate::MAX_DEPTH + 1) {
            s.push('}');
        }
        assert_eq!(
            Record::parse(s.as_bytes()).unwrap_err().kind,
            RecordErrorKind::TooDeep
        );
        // Exactly MAX_DEPTH levels is fine.
        let mut s = String::new();
        for _ in 0..crate::MAX_DEPTH {
            s.push_str("{\"a\":");
        }
        s.push('1');
        for _ in 0..crate::MAX_DEPTH {
            s.push('}');
        }
        assert!(Record::parse(s.as_bytes()).is_ok());
    }

    #[test]
    fn trailing_garbage_is_rejected() {
        assert_eq!(
            Record::parse(b"{\"a\":1} x").unwrap_err().kind,
            RecordErrorKind::InvalidJson
        );
        assert_eq!(
            Record::parse(b"{}{}").unwrap_err().kind,
            RecordErrorKind::InvalidJson
        );
    }

    #[test]
    fn unsigned_above_i64_max_is_uint() {
        let r = Record::parse(b"{\"u\":18446744073709551615,\"i\":9223372036854775807}").unwrap();
        assert_eq!(r.get("u"), Some(&Node::UInt(u64::MAX)));
        assert_eq!(r.get("i"), Some(&Node::Int(i64::MAX)));
    }

    #[test]
    fn wildcard_fans_out_over_arrays_and_objects() {
        let r = Record::parse(br#"{"message":{"content":[{"type":"text","text":"hi"},{"type":"toolCall","name":"bash"},{"type":"text","text":"bye"}],"usage":{"input":10,"output":5}}}"#).unwrap();
        assert_eq!(
            r.values("/message/content/*/text").unwrap(),
            vec![Scalar::Str("hi"), Scalar::Str("bye")]
        );
        assert_eq!(
            r.values("/message/content/*/name").unwrap(),
            vec![Scalar::Str("bash")]
        );
        assert_eq!(
            r.values("/message/content/*/type").unwrap(),
            vec![
                Scalar::Str("text"),
                Scalar::Str("toolCall"),
                Scalar::Str("text")
            ]
        );
        assert_eq!(
            r.values("/message/usage/*").unwrap(),
            vec![Scalar::Int(10), Scalar::Int(5)]
        );
        assert!(r.values("/message/content/*/missing").unwrap().is_empty());
        assert_eq!(
            r.values("/*/content/0/text").unwrap(),
            vec![Scalar::Str("hi")]
        );
        // A wildcard over a terminal array still flattens the scalars it selects.
        assert_eq!(
            r.values("/message/content/0/*").unwrap(),
            vec![Scalar::Str("text"), Scalar::Str("hi")]
        );
    }

    #[test]
    fn terminal_arrays_flatten_scalars() {
        let r = Record::parse(br#"{"t":["a",1,null,true,{"x":1},["b"]]}"#).unwrap();
        assert_eq!(
            r.values("/t").unwrap(),
            vec![
                Scalar::Str("a"),
                Scalar::Int(1),
                Scalar::Null,
                Scalar::Bool(true)
            ]
        );
    }

    #[test]
    fn string_leaves_with_pointers() {
        let r = Record::parse(br#"{"a":"x","b":{"c":["y",{"d":"z"}]},"e":5,"f":null}"#).unwrap();
        assert_eq!(
            r.string_leaves(),
            vec![
                ("/a".to_string(), "x"),
                ("/b/c/0".to_string(), "y"),
                ("/b/c/1/d".to_string(), "z")
            ]
        );
    }

    fn schema() -> Schema {
        Schema::from_toml(
            r#"
            text = [{ path = "/msg", boost = 2.0 }]
            keyword = ["/svc", "/tags"]
            integer = ["/status", "/code"]
            boolean = ["/ok"]
            "#,
        )
        .unwrap()
    }

    #[test]
    fn extract_applies_type_rules() {
        let r = Record::parse(
            br#"{"msg":"hi","svc":"api","tags":["a",5,"b"],"status":500,"code":18446744073709551615,"ok":"yes"}"#,
        )
        .unwrap();
        let x = extract(&r, &schema());
        assert_eq!(x.text, vec![vec!["hi"]]);
        assert_eq!(x.keyword, vec![vec!["api"], vec!["a", "b"]]);
        assert_eq!(x.integer, vec![vec![500], vec![]]);
        assert_eq!(x.boolean, vec![Vec::<bool>::new()]);
        assert_eq!(
            x.field_errors,
            vec![
                FieldError {
                    pointer: "/tags".into(),
                    kind: FieldErrorKind::TypeMismatch
                },
                FieldError {
                    pointer: "/code".into(),
                    kind: FieldErrorKind::IntegerOutOfRange
                },
                FieldError {
                    pointer: "/ok".into(),
                    kind: FieldErrorKind::TypeMismatch
                },
            ]
        );
        assert!(x.leaves.is_empty());
    }

    #[test]
    fn extract_never_coerces_strings_to_numbers() {
        let r = Record::parse(br#"{"status":"500"}"#).unwrap();
        let x = extract(&r, &schema());
        assert_eq!(x.integer[0], Vec::<i64>::new());
        assert_eq!(x.field_errors[0].kind, FieldErrorKind::TypeMismatch);
    }

    fn kind(s: &str) -> RecordErrorKind {
        Record::parse(s.as_bytes()).unwrap_err().kind
    }

    #[test]
    fn duplicate_keys_compare_decoded_content() {
        let e = Record::parse(br#"{"a":1,"\u0061":2}"#).unwrap_err();
        assert_eq!(e.kind, RecordErrorKind::DuplicateKey);
        assert!(e.message.contains(r#"duplicate key "a""#), "{e}");
        assert!(Record::parse(br#"{"a":{"a":1},"b":[{"a":1},{"a":1}]}"#).is_ok());
    }

    #[test]
    fn duplicate_keys_in_large_objects() {
        let body: Vec<String> = (0..100).map(|i| format!("\"k{i}\":{i}")).collect();
        let body = body.join(",");
        assert_eq!(
            Record::parse(format!("{{{body}}}").as_bytes())
                .unwrap()
                .entries()
                .len(),
            100
        );
        for dup in ["k0", "\\u006b5", "k31", "k32", "k99"] {
            assert_eq!(
                kind(&format!("{{{body},\"{dup}\":0}}")),
                RecordErrorKind::DuplicateKey,
                "{dup}"
            );
        }
    }

    #[test]
    fn depth_counts_arrays_and_stops_early() {
        let nested = |n: usize| format!("{{\"a\":{}{}}}", "[".repeat(n), "]".repeat(n));
        assert!(Record::parse(nested(crate::MAX_DEPTH - 1).as_bytes()).is_ok());
        assert_eq!(kind(&nested(crate::MAX_DEPTH)), RecordErrorKind::TooDeep);
        assert_eq!(kind(&nested(1_000_000)), RecordErrorKind::TooDeep);
    }

    #[test]
    fn empty_input_and_surrounding_whitespace() {
        assert_eq!(kind(""), RecordErrorKind::InvalidJson);
        assert_eq!(kind("null"), RecordErrorKind::NotAnObject);
        assert!(Record::parse(b" {\"a\" : 1}\t\r").is_ok());
        assert_eq!(
            Record::parse(b"{\"a\":\"\xff\"}").unwrap_err().kind,
            RecordErrorKind::NotUtf8
        );
    }

    #[test]
    fn values_walks_arrays_and_ignores_containers() {
        let r = Record::parse(br#"{"a":[{"b":1},[2,3],null],"o":{"x":1},"n":null,"":"e","0":"z"}"#)
            .unwrap();
        let v = |p: &str| r.values(p).unwrap();
        assert_eq!(v("/a/0/b"), vec![Scalar::Int(1)]);
        assert_eq!(v("/a/1"), vec![Scalar::Int(2), Scalar::Int(3)]);
        assert_eq!(v("/a/1/1"), vec![Scalar::Int(3)]);
        assert_eq!(v("/"), vec![Scalar::Str("e")]);
        assert_eq!(v("/0"), vec![Scalar::Str("z")]);
        for nothing in [
            "", "/o", "/n", "/a/2", "/a/b", "/a/00", "/a/-", "/a/+1", "/a/", "/a/9", "/o/x/y",
        ] {
            assert!(v(nothing).is_empty(), "{nothing}");
        }
        assert!(r.values("a").is_err());
    }

    #[test]
    fn pointer_errors_and_escape_order() {
        assert_eq!(ptrs("/~01"), vec!["~1"]);
        assert_eq!(ptrs("/"), vec![""]);
        assert_eq!(
            ptrs(&build_pointer(&["~1", "/~0", ""])),
            vec!["~1", "/~0", ""]
        );
        assert_eq!(
            parse_pointer("/a/é~"),
            Err(PointerError::BadEscape("/a/é~".into(), 5))
        );
    }

    #[test]
    fn escaped_strings_are_extracted() {
        let r = Record::parse(br#"{"msg":"a\nb","x/y":["\u00e9"]}"#).unwrap();
        assert_eq!(extract(&r, &schema()).text, vec![vec!["a\nb"]]);
        assert_eq!(
            r.string_leaves(),
            vec![("/msg".to_string(), "a\nb"), ("/x~1y/0".to_string(), "é")]
        );
    }

    #[test]
    fn datetime_fields_accept_integers_and_rfc3339_strings() {
        let schema =
            Schema::from_toml("datetime = [\"/ts\", \"/created\"]\nkeyword = [\"/label\"]")
                .unwrap();
        let r = Record::parse(
            br#"{"ts":1735689600,"created":"2025-01-01T00:00:00.250Z","label":"2025-01-01"}"#,
        )
        .unwrap();
        let x = extract(&r, &schema);
        assert_eq!(
            x.datetime,
            vec![vec![1_735_689_600], vec![1_735_689_600_250]]
        );
        assert!(x.field_errors.is_empty());
        // The same string is a plain keyword over there.
        assert_eq!(x.keyword, vec![vec!["2025-01-01"]]);
        let r = Record::parse(br#"{"ts":"yesterday","created":18446744073709551615}"#).unwrap();
        let x = extract(&r, &schema);
        assert_eq!(
            x.field_errors[0],
            FieldError {
                pointer: "/ts".into(),
                kind: FieldErrorKind::TypeMismatch
            }
        );
        assert_eq!(
            x.field_errors[1],
            FieldError {
                pointer: "/created".into(),
                kind: FieldErrorKind::IntegerOutOfRange
            }
        );
    }

    #[test]
    fn default_schema_collects_leaves() {
        let r = Record::parse(br#"{"a":"x","b":{"c":["y"]},"n":1}"#).unwrap();
        let x = extract(&r, &Schema::default_schema());
        assert_eq!(
            x.leaves,
            vec![("/a".to_string(), "x"), ("/b/c/0".to_string(), "y")]
        );
        assert!(x.text.is_empty() && x.field_errors.is_empty());
    }
}
