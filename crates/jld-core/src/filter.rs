//! `--where` filter expressions (JLD.SPEC.MD §3 "Filters").
//!
//! Grammar (whitespace allowed around the operator):
//!
//! ```text
//! filter   := pointer ws* op ws* scalar
//! pointer  := json-quoted-string | (any run of chars except whitespace, '=', '<', '>')
//! op       := '=' | '<=' | '>=' | '<' | '>'
//! scalar   := json-quoted-string | '-'? [0-9]+ | 'true' | 'false'
//! ```
//!
//! Examples: `/service="api"`, `/status>=500`, `/ts>1735689600`, `"/weird>=key"=5`,
//! `/enabled=true`.
//!
//! Semantics are enforced in [`validate_filters`] against the schema *before* execution:
//! - `=` works on keyword, boolean and integer fields; `< <= > >=` only on integer fields.
//! - The literal's type selects the field kind: a string literal targets a `keyword`
//!   declaration, an integer literal an `integer` declaration, `true`/`false` a `boolean`
//!   declaration. A pointer with no compatible declaration is an error — there is **never**
//!   a fallback to scanning source files.
//! - Floats, `null`, and out-of-`i64`-range literals are rejected at parse time.
//! - Multiple filters are ANDed; each predicate independently requires **at least one**
//!   matching value among the record's values for that pointer (no array-element correlation).

use std::fmt;

use crate::record::{Scalar, parse_pointer};
use crate::schema::{FieldKind, Schema};

/// Comparison operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterOp {
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
}

impl FilterOp {
    pub fn as_str(&self) -> &'static str {
        match self {
            FilterOp::Eq => "=",
            FilterOp::Lt => "<",
            FilterOp::Le => "<=",
            FilterOp::Gt => ">",
            FilterOp::Ge => ">=",
        }
    }
}

/// A parsed `--where` expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    /// JSON Pointer exactly as written (unescaped to tokens during validation).
    pub pointer: String,
    pub op: FilterOp,
    /// String literal (owned), integer or boolean.
    pub value: FilterLiteral,
}

/// Filter literal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterLiteral {
    Str(String),
    Int(i64),
    Bool(bool),
}

/// Errors while parsing or validating filters.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FilterError {
    /// The expression does not match the grammar.
    #[error("malformed filter {0:?}: {1}")]
    Malformed(String, String),
    /// Unsupported literal (float, null, unknown bare word, integer overflow).
    #[error("unsupported filter literal in {0:?}: {1}")]
    BadLiteral(String, String),
    /// Operator is not valid for the field kind (e.g. `<` on a keyword).
    #[error("operator {op} is not valid for field {pointer:?} ({found})")]
    IncompatibleOperator {
        pointer: String,
        op: &'static str,
        found: &'static str,
    },
    /// Pointer is not declared in a kind compatible with the literal type.
    #[error("field {pointer:?} is not declared as a filterable {wanted} field (declared: {found})")]
    Undeclared {
        pointer: String,
        wanted: &'static str,
        found: String,
    },
    /// Pointer syntax is invalid.
    #[error(transparent)]
    Pointer(#[from] crate::record::PointerError),
}

/// A filter validated against a schema, paired with the field kind it will use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterField {
    Keyword,
    Integer,
    Boolean,
    /// Epoch-millisecond timestamps; literals may be integers or RFC 3339 strings.
    Datetime,
}

/// A validated filter bound to its field kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedFilter<'a> {
    pub filter: &'a Filter,
    pub field: FilterField,
    /// For datetime fields: the literal resolved to epoch milliseconds.
    pub resolved_millis: Option<i64>,
}

impl TypedFilter<'_> {
    /// The epoch-millisecond integer a datetime filter compares against.
    pub fn millis(&self) -> i64 {
        self.resolved_millis.unwrap_or(0)
    }
}

impl fmt::Display for Filter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `pointer` is already in escaped JSON Pointer form; it only needs JSON quoting
        // when it could not be read back as a bare pointer.
        if !self.pointer.is_empty() && self.pointer.chars().all(is_bare_pointer_char) {
            f.write_str(&self.pointer)?;
        } else {
            write_json_string(f, &self.pointer)?;
        }
        f.write_str(self.op.as_str())?;
        match &self.value {
            FilterLiteral::Str(s) => write_json_string(f, s),
            FilterLiteral::Int(i) => write!(f, "{i}"),
            FilterLiteral::Bool(b) => write!(f, "{b}"),
        }
    }
}

fn write_json_string(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
    f.write_str(&serde_json::to_string(s).map_err(|_| fmt::Error)?)
}

/// Characters allowed in an unquoted pointer; anything else requires a JSON-quoted pointer.
fn is_bare_pointer_char(c: char) -> bool {
    !c.is_whitespace() && !matches!(c, '=' | '<' | '>' | '"')
}

/// Parse one `--where` expression.
pub fn parse_filter(expr: &str) -> Result<Filter, FilterError> {
    let malformed = |why: &str| FilterError::Malformed(expr.to_owned(), why.to_owned());

    let (pointer, rest) = if expr.starts_with('"') {
        // Let serde_json find the closing quote; what follows is the operator.
        let mut strings = serde_json::Deserializer::from_str(expr).into_iter::<String>();
        match strings.next() {
            Some(Ok(pointer)) => (pointer, &expr[strings.byte_offset()..]),
            _ => return Err(malformed("invalid JSON-quoted pointer")),
        }
    } else {
        let end = expr
            .find(|c| !is_bare_pointer_char(c))
            .unwrap_or(expr.len());
        if end == 0 {
            return Err(malformed("expected a field pointer"));
        }
        (expr[..end].to_owned(), &expr[end..])
    };

    let rest = rest.trim_start();
    // Two-character operators first, so `<=` is not read as `<`.
    let (op, literal) = [FilterOp::Le, FilterOp::Ge, FilterOp::Eq, FilterOp::Lt, FilterOp::Gt]
        .into_iter()
        .find_map(|op| Some((op, rest.strip_prefix(op.as_str())?)))
        .ok_or_else(|| {
            malformed("expected one of = < <= > >= after the pointer (JSON-quote pointers containing spaces, quotes or operators)")
        })?;
    let value = parse_literal(expr, literal.trim_start())?;
    Ok(Filter { pointer, op, value })
}

/// Parse the scalar of `expr`; `s` must be consumed entirely.
fn parse_literal(expr: &str, s: &str) -> Result<FilterLiteral, FilterError> {
    let bad = |why: &str| FilterError::BadLiteral(expr.to_owned(), why.to_owned());
    if s.is_empty() {
        return Err(FilterError::Malformed(
            expr.to_owned(),
            "missing literal after the operator".into(),
        ));
    }
    if s.starts_with('"') {
        return serde_json::from_str(s)
            .map(FilterLiteral::Str)
            .map_err(|e| {
                FilterError::Malformed(expr.to_owned(), format!("invalid string literal: {e}"))
            });
    }
    let digits = s.strip_prefix('-').unwrap_or(s);
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        return s
            .parse()
            .map(FilterLiteral::Int)
            .map_err(|_| bad("integer is outside the signed 64-bit range"));
    }
    match s {
        "true" => Ok(FilterLiteral::Bool(true)),
        "false" => Ok(FilterLiteral::Bool(false)),
        // A bare RFC 3339 timestamp is unambiguous and reads naturally in time filters:
        // `/timestamp>=2026-12-15`. It is a string literal like any other.
        _ if crate::datetime::parse_rfc3339_millis(s).is_some() => {
            Ok(FilterLiteral::Str(s.to_owned()))
        }
        _ => Err(bad(
            "expected a JSON-quoted string, an integer, an RFC 3339 timestamp, true or false",
        )),
    }
}

/// Parse every `--where` expression (errors reference the offending expression).
pub fn parse_filters(
    exprs: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<Vec<Filter>, FilterError> {
    exprs
        .into_iter()
        .map(|e| parse_filter(e.as_ref()))
        .collect()
}

/// Validate parsed filters against the schema and bind each to a field kind.
///
/// Rejects undeclared pointers and incompatible operators before any execution.
pub fn validate_filters<'a>(
    schema: &Schema,
    filters: &'a [Filter],
) -> Result<Vec<TypedFilter<'a>>, FilterError> {
    filters
        .iter()
        .map(|filter| bind_filter(schema, filter))
        .collect()
}

fn kind_name(kind: &FieldKind) -> &'static str {
    match kind {
        FieldKind::Text(_) => "text",
        FieldKind::Keyword => "keyword",
        FieldKind::Integer => "integer",
        FieldKind::Boolean => "boolean",
        FieldKind::Datetime => "datetime",
    }
}

fn bind_filter<'a>(schema: &Schema, filter: &'a Filter) -> Result<TypedFilter<'a>, FilterError> {
    parse_pointer(&filter.pointer)?;
    // The pointer syntax was checked above, the only way `kinds_of` can fail.
    let declared = schema.kinds_of(&filter.pointer).unwrap_or_default();
    // A string literal targets a datetime field when it is an RFC 3339 timestamp and the
    // pointer is declared as datetime; an integer literal may target integer or datetime.
    let datetime_ok = declared.contains(&FieldKind::Datetime)
        && match &filter.value {
            FilterLiteral::Str(s) => crate::datetime::parse_rfc3339_millis(s).is_some(),
            // An integer literal on a pointer declared as both prefers the plain integer
            // field; datetime is used only when it is the sole declaration.
            FilterLiteral::Int(_) => !declared.contains(&FieldKind::Integer),
            FilterLiteral::Bool(_) => false,
        };
    let (field, kind) = match (&filter.value, datetime_ok) {
        (FilterLiteral::Str(_), true) => (FilterField::Datetime, FieldKind::Datetime),
        (FilterLiteral::Str(_), false) => (FilterField::Keyword, FieldKind::Keyword),
        (FilterLiteral::Int(_), true) => (FilterField::Datetime, FieldKind::Datetime),
        (FilterLiteral::Int(_), false) => (FilterField::Integer, FieldKind::Integer),
        (FilterLiteral::Bool(_), _) => (FilterField::Boolean, FieldKind::Boolean),
    };
    if !declared.contains(&kind) {
        let found = if declared.is_empty() {
            "nothing".to_owned()
        } else {
            declared
                .iter()
                .map(kind_name)
                .collect::<Vec<_>>()
                .join(", ")
        };
        return Err(FilterError::Undeclared {
            pointer: filter.pointer.clone(),
            wanted: kind_name(&kind),
            found,
        });
    }
    if filter.op != FilterOp::Eq && !matches!(field, FilterField::Integer | FilterField::Datetime) {
        return Err(FilterError::IncompatibleOperator {
            pointer: filter.pointer.clone(),
            op: filter.op.as_str(),
            found: kind_name(&kind),
        });
    }
    let resolved_millis = match (&filter.value, field) {
        (FilterLiteral::Str(s), FilterField::Datetime) => crate::datetime::parse_rfc3339_millis(s),
        (FilterLiteral::Int(i), FilterField::Datetime) => Some(*i),
        _ => None,
    };
    Ok(TypedFilter {
        filter,
        field,
        resolved_millis,
    })
}

/// Compare one scalar value against one filter, for the reference evaluator and tests.
/// `value` is `None` when the record has no value for the pointer (never matches).
pub fn matches_scalar(filter: &Filter, value: Option<crate::record::Scalar<'_>>) -> bool {
    match (&filter.value, value) {
        (FilterLiteral::Int(want), Some(Scalar::Int(got))) => match filter.op {
            FilterOp::Eq => got == *want,
            FilterOp::Lt => got < *want,
            FilterOp::Le => got <= *want,
            FilterOp::Gt => got > *want,
            FilterOp::Ge => got >= *want,
        },
        (FilterLiteral::Str(want), Some(Scalar::Str(got))) => {
            filter.op == FilterOp::Eq && got == want
        }
        (FilterLiteral::Bool(want), Some(Scalar::Bool(got))) => {
            filter.op == FilterOp::Eq && got == *want
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(s: &str) -> Filter {
        parse_filter(s).unwrap()
    }

    fn schema() -> Schema {
        Schema::from_toml(
            r#"
            keyword = ["/service", "/trace", "/status", "/a>=b"]
            integer = ["/status", "/ts"]
            boolean = ["/ok"]
            text = [{ path = "/message", boost = 1.0 }]
            "#,
        )
        .unwrap()
    }

    #[test]
    fn parses_all_operators_and_types() {
        assert_eq!(
            f("/service=\"api\""),
            Filter {
                pointer: "/service".into(),
                op: FilterOp::Eq,
                value: FilterLiteral::Str("api".into())
            }
        );
        assert_eq!(f("/status=500").value, FilterLiteral::Int(500));
        assert_eq!(f("/ts>=1735689600").op, FilterOp::Ge);
        assert_eq!(f("/ts>1").op, FilterOp::Gt);
        assert_eq!(f("/ts<=1").op, FilterOp::Le);
        assert_eq!(f("/ts<1").op, FilterOp::Lt);
        assert_eq!(f("/ok=true").value, FilterLiteral::Bool(true));
        assert_eq!(f("/ok=false").value, FilterLiteral::Bool(false));
        assert_eq!(
            f("/ts <= -5"),
            Filter {
                pointer: "/ts".into(),
                op: FilterOp::Le,
                value: FilterLiteral::Int(-5)
            }
        );
        assert_eq!(f(r#""/a>=b"=5"#).pointer, "/a>=b");
        assert_eq!(
            f(r#"/service="with \"quotes\" and /slashes""#).value,
            FilterLiteral::Str("with \"quotes\" and /slashes".into())
        );
    }

    #[test]
    fn rejects_malformed() {
        for bad in [
            "",
            "/service",
            "=5",
            "/status>",
            "/status>>5",
            "/ts=1.5",
            "/ts=null",
            "/ok=yes",
            "/ts=9223372036854775808",
            "/a\"b=1",
            "/ts=\"x\" extra",
        ] {
            assert!(parse_filter(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn display_round_trips() {
        for s in ["/service=\"api\"", "/ts>=10", "/ok=true", r#""/a>=b"=5"#] {
            assert_eq!(f(s).to_string(), s);
        }
    }

    #[test]
    fn display_quotes_only_when_needed() {
        for s in [
            r#""/a b"=1"#,
            r#""/a\"b"<-1"#,
            r#"""=true"#,
            r#"/a~1b/~0c="x\ny""#,
            "/ts=-9223372036854775808",
        ] {
            assert_eq!(f(s).to_string(), s);
        }
    }

    #[test]
    fn literal_and_pointer_edge_cases() {
        for bad in [
            "/ts=+5", "/ts=-", "/ts=--5", "/ts=1e3", "/ts=", "/a b=1", "\"/a=1", "\"/a\"",
            "/s='x'", "/ts=5 6", "/ts==5", "/ts=٣",
        ] {
            assert!(parse_filter(bad).is_err(), "{bad:?} should be rejected");
        }
        assert!(matches!(
            parse_filter("/ts=-9223372036854775809"),
            Err(FilterError::BadLiteral(..))
        ));
        assert_eq!(f("\"/a\" >= 1").op, FilterOp::Ge);
        assert_eq!(f(r#"/s="a=b<c""#).value, FilterLiteral::Str("a=b<c".into()));
    }

    #[test]
    fn validation_errors_are_descriptive() {
        let s = schema();
        let err = |e: &str| validate_filters(&s, &[f(e)]).unwrap_err();
        assert!(matches!(err("ts=1"), FilterError::Pointer(_)));
        assert!(err("/message=\"x\"").to_string().contains("declared: text"));
        assert!(err("/nope=1").to_string().contains("declared: nothing"));
        assert!(
            err("/status=true")
                .to_string()
                .contains("declared: keyword, integer")
        );
        assert!(matches!(
            err("/service<\"x\""),
            FilterError::IncompatibleOperator {
                op: "<",
                found: "keyword",
                ..
            }
        ));
    }

    #[test]
    fn integer_filters_never_match_other_numbers() {
        let gt = f("/ts>0");
        assert!(!matches_scalar(&gt, Some(Scalar::UInt(u64::MAX))));
        assert!(!matches_scalar(&gt, Some(Scalar::Float(5.0))));
        assert!(!matches_scalar(&gt, Some(Scalar::Null)));
    }

    #[test]
    fn validation_binds_kinds_and_rejects_incompatible() {
        let s = schema();
        let ok = parse_filters([
            "/service=\"api\"",
            "/status>=500",
            "/ok=true",
            "/status=\"500\"",
            "/trace=\"a-42\"",
        ])
        .unwrap();
        let t = validate_filters(&s, &ok).unwrap();
        assert_eq!(
            t.iter().map(|t| t.field).collect::<Vec<_>>(),
            vec![
                FilterField::Keyword,
                FilterField::Integer,
                FilterField::Boolean,
                FilterField::Keyword,
                FilterField::Keyword
            ]
        );

        let bad = parse_filters(["/message=\"x\""]).unwrap();
        assert!(matches!(
            validate_filters(&s, &bad),
            Err(FilterError::Undeclared { .. })
        ));
        let bad = parse_filters(["/nope=1"]).unwrap();
        assert!(matches!(
            validate_filters(&s, &bad),
            Err(FilterError::Undeclared { .. })
        ));
        let bad = parse_filters(["/service<5"]).unwrap();
        assert!(matches!(
            validate_filters(&s, &bad),
            Err(FilterError::Undeclared { .. }) | Err(FilterError::IncompatibleOperator { .. })
        ));
        let bad = vec![Filter {
            pointer: "/ok".into(),
            op: FilterOp::Ge,
            value: FilterLiteral::Int(1),
        }];
        assert!(matches!(
            validate_filters(&s, &bad),
            Err(FilterError::Undeclared { .. })
        ));
        let bad = parse_filters(["/ok>=true"]).unwrap();
        assert!(matches!(
            validate_filters(&s, &bad),
            Err(FilterError::IncompatibleOperator { .. })
        ));
    }

    #[test]
    fn bare_timestamps_are_string_literals() {
        for (expr, millis) in [
            ("/timestamp>=2026-12-15", Some(1_797_292_800_000)),
            ("/timestamp<2026-12-15T01:00:00Z", Some(1_797_296_400_000)),
            (
                "/timestamp=2026-12-15 01:00:00+02:00",
                Some(1_797_289_200_000),
            ),
        ] {
            let f = parse_filter(expr).unwrap();
            assert!(matches!(f.value, FilterLiteral::Str(_)), "{expr}");
            assert_eq!(
                crate::datetime::parse_rfc3339_millis(match &f.value {
                    FilterLiteral::Str(s) => s,
                    _ => unreachable!(),
                }),
                millis,
                "{expr}"
            );
        }
        // Still rejected: bare words, floats, null.
        for bad in ["/service=api", "/x=1.5", "/x=null", "/x=2026-13-40"] {
            assert!(parse_filter(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn datetime_filters_accept_both_spellings() {
        let s = Schema::from_toml(
            "datetime = [\"/ts\"]\nkeyword = [\"/label\"]\ninteger = [\"/n\", \"/ts\"]",
        )
        .unwrap();
        macro_rules! bind {
            ($pf:ident, $t:ident, $s:expr, [$($e:expr),*]) => {
                let $pf = parse_filters(&[$($e),*]).unwrap();
                let $t = validate_filters($s, &$pf).unwrap();
            };
        }
        // String literals on a datetime field resolve to epoch milliseconds.
        bind!(pf, t, &s, ["/ts>=\"2025-01-01\""]);
        assert_eq!(t[0].field, FilterField::Datetime);
        assert_eq!(t[0].millis(), 1_735_689_600_000);
        bind!(pf, t, &s, ["/ts<\"2025-01-01T00:00:00.250+01:00\""]);
        assert_eq!(t[0].millis(), 1_735_689_600_250 - 3_600_000);
        bind!(pf, t, &s, ["/ts=\"2025-01-01\""]);
        assert_eq!(t[0].millis(), 1_735_689_600_000);
        // Integer literals: on a pointer declared as both, the integer kind wins; on a
        // pointer declared only as datetime, the datetime kind.
        bind!(pf, t, &s, ["/ts>=1735689600"]);
        assert_eq!(t[0].field, FilterField::Integer);
        let s2 = Schema::from_toml("datetime = [\"/ts\"]").unwrap();
        bind!(pf2, t2, &s2, ["/ts>=1735689600"]);
        assert_eq!(t2[0].field, FilterField::Datetime);
        // A non-timestamp string on a datetime field is a type error, as is a timestamp
        // string on a plain integer field.
        let bad = parse_filters(["/ts>=\"yesterday\""]).unwrap();
        assert!(matches!(
            validate_filters(&s, &bad),
            Err(FilterError::Undeclared { .. })
        ));
        let s3 = Schema::from_toml("integer = [\"/n\"]").unwrap();
        let bad = parse_filters(["/n>=\"2025-01-01\""]).unwrap();
        assert!(matches!(
            validate_filters(&s3, &bad),
            Err(FilterError::Undeclared { .. })
        ));
    }

    #[test]
    fn scalar_matching() {
        let eq = f("/service=\"api\"");
        assert!(matches_scalar(&eq, Some(Scalar::Str("api"))));
        assert!(!matches_scalar(&eq, Some(Scalar::Str("API"))));
        assert!(!matches_scalar(&eq, None));
        let ge = f("/status>=500");
        assert!(matches_scalar(&ge, Some(Scalar::Int(500))));
        assert!(!matches_scalar(&ge, Some(Scalar::Int(499))));
        assert!(!matches_scalar(&ge, Some(Scalar::Str("500"))));
        let bt = f("/ok=true");
        assert!(matches_scalar(&bt, Some(Scalar::Bool(true))));
        assert!(!matches_scalar(&bt, Some(Scalar::Bool(false))));
    }

    #[test]
    fn kinds_of_reports_declarations() {
        let s = schema();
        assert!(s.kinds_of("/status").unwrap().contains(&FieldKind::Keyword));
        assert!(s.kinds_of("/status").unwrap().contains(&FieldKind::Integer));
        assert!(s.kinds_of("/message").unwrap() == vec![FieldKind::Text(1.0)]);
        assert!(s.kinds_of("/zzz").unwrap().is_empty());
        assert!(s.kinds_of("nope").is_err());
    }

    #[test]
    fn default_schema_has_no_typed_fields() {
        let s = Schema::default_schema();
        assert!(s.is_default());
        assert_eq!(s.include_patterns(), ["**/*.jsonl", "**/*.ndjson"]);
        let fl = parse_filters(["/a=1"]).unwrap();
        assert!(validate_filters(&s, &fl).is_err());
    }
}
