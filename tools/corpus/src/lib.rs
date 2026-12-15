//! Independent JSONL oracle and deterministic benchmark fixtures.
mod framing;
pub mod generate;
pub mod scan;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::borrow::Cow;

fn analyze(s: &str) -> Result<Vec<String>> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|word| {
            let term = word.to_lowercase();
            ensure!(term.len() <= 512, "term exceeds 512 bytes");
            Ok(term)
        })
        .collect()
}

/// Parse a query into `(positive, excluded)` clauses, each a list of analyzed tokens.
/// `-term` and `-"a phrase"` exclude; a query of only exclusions is an error.
type Clauses = (Vec<Vec<String>>, Vec<Vec<String>>);

fn query(s: &str) -> Result<Clauses> {
    let mut positive = Vec::new();
    let mut excluded = Vec::new();
    let mut count = 0;
    let parts: Vec<_> = s.split('"').collect();
    ensure!(parts.len() % 2 == 1, "unmatched quote");
    for (i, part) in parts.iter().enumerate() {
        let mut add = |chunk: &str, neg: bool| -> Result<()> {
            let terms = analyze(chunk)?;
            count += terms.len();
            ensure!(count <= 64, "query exceeds 64 tokens");
            if !terms.is_empty() {
                if neg {
                    excluded.push(terms)
                } else {
                    positive.push(terms)
                }
            }
            Ok(())
        };
        if i % 2 == 1 {
            // A quoted phrase is negated when the text just before the opening quote ends
            // with `-` (as in `-"a b"`).
            // ... i.e. the text before the quote ends with `-` (`-"a b"` negates;
            // `x - "a b"` has a space between the dash and the quote and does not).
            let neg = parts[i - 1].ends_with('-');
            add(part, neg)?
        } else {
            for word in part.split_whitespace() {
                let (neg, word) = match word.strip_prefix('-') {
                    Some(rest) if !rest.is_empty() => (true, rest),
                    _ => (false, word),
                };
                add(word, neg)?
            }
        }
    }
    ensure!(count > 0, "empty analyzed query");
    ensure!(!positive.is_empty(), "query has only negated terms");
    Ok((positive, excluded))
}

#[derive(Debug)]
struct Pointer(Vec<String>);
impl Pointer {
    fn parse(path: &str) -> Result<Self> {
        if path.is_empty() {
            return Ok(Self(vec![]));
        }
        let mut keys = vec![];
        for key in path
            .strip_prefix('/')
            .context("pointer must start with /")?
            .split('/')
        {
            let mut decoded = String::new();
            let mut chars = key.chars();
            while let Some(c) = chars.next() {
                decoded.push(if c == '~' {
                    match chars.next() {
                        Some('0') => '~',
                        Some('1') => '/',
                        _ => anyhow::bail!("bad pointer escape in {path}"),
                    }
                } else {
                    c
                });
            }
            keys.push(decoded);
        }
        Ok(Self(keys))
    }
    /// Values at the pointer; a `*` token fans out over every array element or object
    /// value at that position, and a terminal array of scalars is flattened.
    fn values<'a>(&self, root: &'a Value) -> impl Iterator<Item = &'a Value> {
        let mut found: Vec<&Value> = vec![root];
        for key in &self.0 {
            let mut next = Vec::new();
            for v in found {
                match v {
                    Value::Array(a) if key == "*" => next.extend(a.iter()),
                    Value::Array(a)
                        if key == "0"
                            || (!key.starts_with('0')
                                && key.bytes().all(|b| b.is_ascii_digit())) =>
                    {
                        next.extend(a.get(key.parse::<usize>().ok().unwrap_or(usize::MAX)))
                    }
                    Value::Object(o) if key == "*" => next.extend(o.values()),
                    Value::Object(o) => next.extend(o.get(key)),
                    _ => {}
                }
            }
            found = next;
        }
        let items: Vec<&Value> = if self.0.is_empty() {
            vec![]
        } else {
            found
                .iter()
                .flat_map(|v| match v {
                    Value::Array(a) => a.as_slice(),
                    v => std::slice::from_ref(*v),
                })
                .collect()
        };
        items
            .into_iter()
            .filter(|v| matches!(v, Value::String(_) | Value::Bool(_) | Value::Number(_)))
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Schema {
    text: Vec<TextField>,
    keyword: Vec<String>,
    integer: Vec<String>,
    boolean: Vec<String>,
    #[serde(default)]
    datetime: Vec<String>,
    include: Vec<String>,
}
#[derive(Deserialize)]
struct TextField {
    path: String,
    #[serde(default = "unit_boost")]
    boost: f64,
}
fn unit_boost() -> f64 {
    1.0
}

/// Epoch milliseconds of a datetime value: integers as themselves, strings via the
/// `time` crate's RFC 3339 parser (a bare date means midnight UTC). `None` otherwise.
fn datetime_value(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => datetime_millis(s),
        _ => None,
    }
}

fn datetime_millis(s: &str) -> Option<i64> {
    use time::OffsetDateTime;
    use time::format_description::well_known::Rfc3339;
    let text = if s.len() == 10 && s.as_bytes()[4] == b'-' {
        Cow::Owned(format!("{s}T00:00:00Z"))
    } else if let Some((date, rest)) = s.split_once(' ') {
        Cow::Owned(format!("{date}T{rest}"))
    } else {
        Cow::Borrowed(s)
    };
    OffsetDateTime::parse(&text, &Rfc3339)
        .ok()
        .map(|t| t.unix_timestamp() * 1_000 + t.millisecond() as i64)
}

#[derive(Debug)]
struct Filter {
    path: Pointer,
    op: String,
    literal: Value,
}
impl Filter {
    fn parse(expr: &str, schema: Option<&Schema>) -> Result<Self> {
        let s = expr.trim();
        let (path, rest) = if s.starts_with('"') {
            let mut stream = serde_json::Deserializer::from_str(s).into_iter::<String>();
            let path = stream.next().context("missing pointer")??;
            (path, &s[stream.byte_offset()..])
        } else {
            let end = s.find(['=', '<', '>']).context("missing operator")?;
            let path = s[..end].trim_end();
            ensure!(
                !path.is_empty() && !path.contains(char::is_whitespace) && !path.contains('"'),
                "invalid bare pointer"
            );
            (path.to_owned(), &s[end..])
        };
        let rest = rest.trim_start();
        let op = ["<=", ">=", "=", "<", ">"]
            .into_iter()
            .find(|op| rest.starts_with(op))
            .context("missing operator")?;
        let rhs = rest[op.len()..].trim();
        let literal: Value = if rhs == "-0" {
            0.into()
        } else if let Ok(v) = serde_json::from_str(rhs) {
            v
        } else if datetime_millis(rhs).is_some() {
            Value::String(rhs.to_owned())
        } else {
            anyhow::bail!("invalid literal {rhs:?}")
        };
        ensure!(
            literal.is_i64()
                || (op == "=" && (literal.is_string() || literal.is_boolean()))
                || (literal.is_string() && datetime_value(&literal).is_some()),
            "expected signed integer, equality with string or boolean, or a timestamp"
        );
        if let Some(schema) = schema {
            // A datetime field accepts an integer literal or an RFC 3339 string literal.
            let declared: &[String] = if literal.is_string() {
                if schema.datetime.contains(&path) && datetime_value(&literal).is_some() {
                    &schema.datetime
                } else {
                    &schema.keyword
                }
            } else if literal.is_boolean() {
                &schema.boolean
            } else if schema.datetime.contains(&path) && !schema.integer.contains(&path) {
                &schema.datetime
            } else {
                &schema.integer
            };
            ensure!(
                declared.contains(&path),
                "undeclared or incompatible filter field {path}"
            );
        }
        Ok(Self {
            path: Pointer::parse(&path)?,
            op: op.into(),
            literal,
        })
    }
    /// A keyword equality: both sides are plain strings (neither a timestamp), so this
    /// is an exact string comparison rather than a datetime comparison.
    fn is_plain_string_eq(&self, v: &Value) -> bool {
        matches!((v, &self.literal), (Value::String(_), Value::String(_)))
            && (datetime_millis(self.literal.as_str().unwrap()).is_none()
                || datetime_value(v).is_none())
    }

    fn matches(&self, root: &Value) -> bool {
        self.path.values(root).any(|v| {
            // Datetime semantics: both sides resolve to epoch milliseconds when either is
            // a timestamp string; a plain integer comparison otherwise.
            if let (Some(n), Some(rhs)) = (datetime_value(v), datetime_value(&self.literal))
                && !self.is_plain_string_eq(v)
            {
                return match self.op.as_str() {
                    "=" => n == rhs,
                    "<" => n < rhs,
                    "<=" => n <= rhs,
                    ">" => n > rhs,
                    ">=" => n >= rhs,
                    _ => unreachable!(),
                };
            }
            if self.op == "=" {
                return v == &self.literal;
            }
            let Some(n) = v.as_i64() else { return false };
            let rhs = self.literal.as_i64().unwrap();
            match self.op.as_str() {
                "<" => n < rhs,
                "<=" => n <= rhs,
                ">" => n > rhs,
                ">=" => n >= rhs,
                _ => unreachable!(),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn analyzer() {
        for (input, expected) in [
            ("Hello, World!", "hello world"),
            ("multi-agent", "multi agent"),
            ("2026.4.10", "2026 4 10"),
            ("src/lib/i18n.ts", "src lib i18n ts"),
            ("Ünïcödé façade", "ünïcödé façade"),
            ("日本語 テスト", "日本語 テスト"),
            ("Ωmega", "ωmega"),
            ("the running dogs", "the running dogs"),
            ("", ""),
            (" ... --- ", ""),
        ] {
            assert_eq!(analyze(input).unwrap().join(" "), expected)
        }
        assert!(analyze(&"a".repeat(513)).is_err());
        assert!(analyze(&"a".repeat(512)).is_ok());
    }

    #[test]
    fn clauses() {
        assert_eq!(
            query("Error \"UPSTREAM timeout\" multi-agent").unwrap().0,
            vec![
                vec!["error"],
                vec!["upstream", "timeout"],
                vec!["multi", "agent"]
            ]
        );
        for bad in ["", "  ", "... ---", "\"unclosed", "a\"b", "a \"", "\"\""] {
            assert!(query(bad).is_err())
        }
        let (p, n) = query("error -recovered -\"multi agent\" timeout").unwrap();
        assert_eq!(p, vec![vec!["error"], vec!["timeout"]]);
        assert_eq!(n, vec![vec!["recovered"], vec!["multi", "agent"]]);
        let (p, n) = query("a - b").unwrap();
        assert_eq!(p, vec![vec!["a"], vec!["b"]]);
        assert!(n.is_empty());
        let (p, n) = query("x - \"a b\"").unwrap();
        assert_eq!(p, vec![vec!["x"], vec!["a", "b"]]);
        assert!(n.is_empty());
        for bad in ["-timeout", "-\"a b\" -c", " -timeout -..."] {
            assert!(query(bad).is_err(), "{bad}")
        }
        assert!(query(&"a ".repeat(64)).is_ok());
        assert!(query(&"a ".repeat(65)).is_err());
    }

    #[test]
    fn filters() {
        let schema: Schema = toml::from_str(
            r#"
 keyword = ["/service", "/trace", "/status", "/a>=b"]
 integer = ["/status", "/ts", "/a>=b"]
 boolean = ["/ok"]
 text = [{path="/message",boost=1.0}]
 "#,
        )
        .unwrap();
        let record = json!({"status":[500,"500"],"ts":-5,"a>=b":5,"ok":[true,false],"service":["api","with \"quotes\" and /slashes"]});
        for good in [
            r#"/service="api""#,
            "/status=500",
            r#"/status="500""#,
            "/ts>=-5",
            "/ts>-6",
            "/ts <= -5",
            "/ts<1",
            "/ok=true",
            "/ok=false",
            r#""/a>=b"=5"#,
            r#"/service="with \"quotes\" and /slashes""#,
        ] {
            assert!(
                Filter::parse(good, Some(&schema)).unwrap().matches(&record),
                "{good}"
            )
        }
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
            r#"/ts="x" extra"#,
            "/ok>=true",
        ] {
            assert!(Filter::parse(bad, None).is_err(), "{bad}")
        }
        for bad in [r#"/message="x""#, "/nope=1", "/service<5", "/ok>=1"] {
            assert!(Filter::parse(bad, Some(&schema)).is_err())
        }
        let ge = Filter::parse("/status>=500", None).unwrap();
        for v in [
            json!({"status":499}),
            json!({"status":"500"}),
            json!({}),
            json!({"status":500.0}),
        ] {
            assert!(!ge.matches(&v))
        }
        assert!(
            !Filter::parse(r#"/service="API""#, None)
                .unwrap()
                .matches(&record)
        );
    }

    #[test]
    fn pointers() {
        let v = json!({"a/b":{"~c":[["x",1,true,null,{},["b"]]]},"~1":"literal"});
        let vals = |s| {
            Pointer::parse(s)
                .unwrap()
                .values(&v)
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(vals("/a~1b/~0c/0"), vec![json!("x"), json!(1), json!(true)]);
        assert_eq!(vals("/~01"), vec![json!("literal")]);
        for p in ["", "/missing", "/a~1b/~0c/00"] {
            assert!(vals(p).is_empty())
        }
        for p in ["abc", "/~", "/a~2"] {
            assert!(Pointer::parse(p).is_err())
        }
    }

    #[test]
    fn framing_and_offsets() {
        let mut input = b" \r\n{}\r\n[]\n\xff\n{\"a\":{\"x\":1,\"\\u0078\":2}}\n{}{}\n".to_vec();
        let last = input.len() as u64;
        input.extend_from_slice("{\"x\":\"ü\\n\"}".as_bytes());
        let mut valid = vec![];
        let stats = framing::read(
            std::io::BufReader::with_capacity(1, input.as_slice()),
            "x",
            |r| {
                valid.push((r.line, r.offset, r.raw.to_vec()));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            (stats.records, stats.invalid, stats.blank, stats.bytes),
            (2, 4, 1, input.len() as u64)
        );
        assert_eq!(
            valid,
            [
                (2, 3, b"{}".to_vec()),
                (7, last, input[last as usize..].to_vec())
            ]
        );
    }

    #[test]
    fn limits_and_recovery() {
        let mut data = vec![b'a'; (8 << 20) + 5];
        for depth in [128, 129] {
            data.extend_from_slice(
                format!("\n{}0{}", "{\"x\":".repeat(depth), "}".repeat(depth)).as_bytes(),
            )
        }
        data.extend_from_slice(b"\n{}\n");
        let stats = framing::read(data.as_slice(), "x", |_| Ok(())).unwrap();
        assert_eq!(
            (stats.invalid, stats.records, stats.bytes),
            (2, 2, data.len() as u64)
        );
    }
}
