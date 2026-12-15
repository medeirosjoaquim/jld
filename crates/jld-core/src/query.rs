//! Free-text query parsing (JLD.SPEC.MD §3 "Text").
//!
//! - Whitespace-separated **terms are ANDed**; each term matches across any configured text field.
//! - Double quotes require the tokens to be **contiguous** (a phrase) within one string value.
//! - Every term and phrase is run through the same analyzer as the documents. An unquoted
//!   term that analyzes to several tokens (e.g. `multi-agent`, `2026.4.10`) is matched as a
//!   phrase of those tokens — exactly how it was split at index time.
//! - A leading `-` excludes: `-term` and `-"a phrase"` must **not** match (AND NOT, as in
//!   qmd). A query made only of exclusions is rejected — there must be something to match.
//! - Rejected with [`QueryError`]: empty analyzed text, unmatched quotes, queries longer
//!   than [`crate::analyzer::MAX_QUERY_TOKENS`] tokens, and only-negation queries.
//! - No stemming, no stop words.

use std::fmt;

use thiserror::Error;

use crate::analyzer::{MAX_QUERY_TOKENS, analyze_terms};

/// One clause of a text query. Clauses are ANDed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clause {
    /// A single analyzed token.
    Term(String),
    /// Two or more tokens that must appear contiguously in one string value.
    Phrase(Vec<String>),
    /// A term or phrase (never a nested exclusion) that must **not** match.
    Exclude(Box<Clause>),
}

impl Clause {
    /// Tokens of the clause.
    pub fn tokens(&self) -> &[String] {
        match self {
            Clause::Term(t) => std::slice::from_ref(t),
            Clause::Phrase(v) => v,
            Clause::Exclude(inner) => inner.tokens(),
        }
    }

    /// `true` for a `-term` / `-"phrase"` clause.
    pub fn is_excluded(&self) -> bool {
        matches!(self, Clause::Exclude(_))
    }

    /// The clause without its exclusion wrapper.
    pub fn positive(&self) -> &Clause {
        match self {
            Clause::Exclude(inner) => inner,
            c => c,
        }
    }

    fn write(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Clause::Exclude(inner) => {
                f.write_str("-")?;
                inner.write(f)
            }
            Clause::Term(t) => f.write_str(t),
            Clause::Phrase(v) => write!(f, "\"{}\"", v.join(" ")),
        }
    }
}

impl fmt::Display for Clause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write(f)
    }
}

/// A parsed, analyzed text query.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextQuery {
    pub clauses: Vec<Clause>,
}

impl TextQuery {
    /// Total token count across all clauses (excluded tokens included).
    pub fn token_count(&self) -> usize {
        self.clauses.iter().map(|c| c.tokens().len()).sum()
    }

    /// `true` when every clause is an exclusion (such a query is rejected by [`parse_query`]).
    pub fn is_only_negations(&self) -> bool {
        !self.clauses.is_empty() && self.clauses.iter().all(Clause::is_excluded)
    }
}

impl fmt::Display for TextQuery {
    /// Renders back to the query syntax (`parse(q.to_string()) == q`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, c) in self.clauses.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            c.write(f)?;
        }
        Ok(())
    }
}

/// Errors while parsing a text query.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum QueryError {
    /// No tokens remain after analysis.
    #[error("query has no searchable terms")]
    Empty,
    /// A `"` has no closing `"` (or a stray closing quote).
    #[error("unmatched double quote in query")]
    UnmatchedQuote,
    /// Every clause is negated; there is nothing to match.
    #[error("query has only negated terms; add at least one term to match")]
    OnlyNegations,
    /// More than [`crate::analyzer::MAX_QUERY_TOKENS`] tokens.
    #[error(
        "query has {_0} tokens, maximum is {}",
        crate::analyzer::MAX_QUERY_TOKENS
    )]
    TooLong(usize),
    /// A term exceeded the analyzer's maximum term length.
    #[error(transparent)]
    Analysis(#[from] crate::analyzer::AnalysisError),
}

/// Parse and analyze a user query. Terms are lowercased; a 2+-token unquoted term
/// becomes a [`Clause::Phrase`]. A single-token quoted phrase becomes a [`Clause::Term`].
pub fn parse_query(q: &str) -> Result<TextQuery, QueryError> {
    let mut query = TextQuery::default();
    let mut rest = q.trim_start();
    while !rest.is_empty() {
        // A leading `-` excludes the following term or quoted phrase. A bare `-` (followed
        // by whitespace or nothing) analyzes to nothing and is ignored like any separator.
        let mut excluded = false;
        if let Some(after) = rest.strip_prefix('-')
            && !after.is_empty()
            && !after.starts_with(char::is_whitespace)
        {
            excluded = true;
            rest = after;
        }
        let text;
        if let Some(body) = rest.strip_prefix('"') {
            let end = body.find('"').ok_or(QueryError::UnmatchedQuote)?;
            text = &body[..end];
            rest = &body[end + 1..];
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            (text, rest) = rest.split_at(end);
            if text.contains('"') {
                return Err(QueryError::UnmatchedQuote);
            }
        }
        let mut tokens = analyze_terms(text)?;
        let clause = match tokens.len() {
            0 => None,
            1 => Some(Clause::Term(tokens.remove(0))),
            _ => Some(Clause::Phrase(tokens)),
        };
        if let Some(clause) = clause {
            query.clauses.push(if excluded {
                Clause::Exclude(Box::new(clause))
            } else {
                clause
            });
        }
        rest = rest.trim_start();
    }
    match query.token_count() {
        0 => Err(QueryError::Empty),
        n if n > MAX_QUERY_TOKENS => Err(QueryError::TooLong(n)),
        _ if query.is_only_negations() => Err(QueryError::OnlyNegations),
        _ => Ok(query),
    }
}

/// Parse a query that may be absent (filter-only search): `None` or blank input → `Ok(None)`.
pub fn parse_optional_query(q: Option<&str>) -> Result<Option<TextQuery>, QueryError> {
    match q {
        Some(q) if !q.trim().is_empty() => parse_query(q).map(Some),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clauses(s: &str) -> Vec<Clause> {
        parse_query(s).unwrap().clauses
    }

    #[test]
    fn terms_are_anded_and_lowercased() {
        assert_eq!(
            clauses("Error Timeout"),
            vec![Clause::Term("error".into()), Clause::Term("timeout".into())]
        );
        assert_eq!(
            clauses("  a   b  "),
            vec![Clause::Term("a".into()), Clause::Term("b".into())]
        );
    }

    #[test]
    fn phrases_are_contiguous() {
        assert_eq!(
            clauses("\"Upstream timeout\""),
            vec![Clause::Phrase(vec!["upstream".into(), "timeout".into()])]
        );
        assert_eq!(
            clauses("x \"a b\" y"),
            vec![
                Clause::Term("x".into()),
                Clause::Phrase(vec!["a".into(), "b".into()]),
                Clause::Term("y".into())
            ]
        );
    }

    #[test]
    fn compound_unquoted_terms_become_phrases() {
        assert_eq!(
            clauses("multi-agent"),
            vec![Clause::Phrase(vec!["multi".into(), "agent".into()])]
        );
        assert_eq!(
            clauses("2026.4.10"),
            vec![Clause::Phrase(vec!["2026".into(), "4".into(), "10".into()])]
        );
        assert_eq!(
            clauses("src/lib/i18n.ts"),
            vec![Clause::Phrase(vec![
                "src".into(),
                "lib".into(),
                "i18n".into(),
                "ts".into()
            ])]
        );
        assert_eq!(clauses("\"single\""), vec![Clause::Term("single".into())]);
    }

    #[test]
    fn rejects_bad_queries() {
        assert_eq!(parse_query(""), Err(QueryError::Empty));
        assert_eq!(parse_query("   "), Err(QueryError::Empty));
        assert_eq!(parse_query("... ---"), Err(QueryError::Empty));
        assert_eq!(parse_query("\"unclosed"), Err(QueryError::UnmatchedQuote));
        assert_eq!(parse_query("a\"b"), Err(QueryError::UnmatchedQuote));
        assert_eq!(parse_query("a \""), Err(QueryError::UnmatchedQuote));
        assert_eq!(parse_query("\"\""), Err(QueryError::Empty));
    }

    #[test]
    fn rejects_too_long() {
        let ok: Vec<String> = (0..crate::analyzer::MAX_QUERY_TOKENS)
            .map(|i| format!("t{i}"))
            .collect();
        assert_eq!(
            parse_query(&ok.join(" ")).unwrap().token_count(),
            crate::analyzer::MAX_QUERY_TOKENS
        );
        let too: Vec<String> = (0..=crate::analyzer::MAX_QUERY_TOKENS)
            .map(|i| format!("t{i}"))
            .collect();
        assert_eq!(
            parse_query(&too.join(" ")),
            Err(QueryError::TooLong(crate::analyzer::MAX_QUERY_TOKENS + 1))
        );
    }

    #[test]
    fn adjacent_phrases_and_separator_only_terms() {
        let phrase = |a: &str, b: &str| Clause::Phrase(vec![a.into(), b.into()]);
        assert_eq!(
            clauses("\"a b\"\"c d\" -- e"),
            vec![phrase("a", "b"), phrase("c", "d"), Clause::Term("e".into())]
        );
        let long = "a".repeat(crate::analyzer::MAX_TERM_BYTES + 1);
        assert!(matches!(parse_query(&long), Err(QueryError::Analysis(_))));
        // The limit counts tokens, also within a single phrase.
        let phrase = format!("\"{}\"", "x ".repeat(MAX_QUERY_TOKENS + 1));
        assert_eq!(
            parse_query(&phrase),
            Err(QueryError::TooLong(MAX_QUERY_TOKENS + 1))
        );
        assert!(
            QueryError::TooLong(65)
                .to_string()
                .contains("65 tokens, maximum is 64")
        );
    }

    #[test]
    fn negation_is_and_not() {
        assert_eq!(
            clauses("timeout -recovered"),
            vec![
                Clause::Term("timeout".into()),
                Clause::Exclude(Box::new(Clause::Term("recovered".into())))
            ]
        );
        assert_eq!(
            clauses("-\"upstream timeout\" error -multi-agent"),
            vec![
                Clause::Exclude(Box::new(Clause::Phrase(vec![
                    "upstream".into(),
                    "timeout".into()
                ]))),
                Clause::Term("error".into()),
                Clause::Exclude(Box::new(Clause::Phrase(vec![
                    "multi".into(),
                    "agent".into()
                ]))),
            ]
        );
        // A bare dash is a separator; a dash before separators that analyze away is ignored.
        assert_eq!(
            clauses("a - b"),
            vec![Clause::Term("a".into()), Clause::Term("b".into())]
        );
        assert_eq!(clauses("a -..."), vec![Clause::Term("a".into())]);
        // Excluded tokens count towards the 64-token limit.
        let long: Vec<String> = (0..32).map(|i| format!("-x{i}")).collect();
        let q = format!("keep {}", long.join(" "));
        assert_eq!(parse_query(&q).unwrap().token_count(), 33);
    }

    #[test]
    fn only_negations_are_rejected() {
        assert_eq!(parse_query("-timeout"), Err(QueryError::OnlyNegations));
        assert_eq!(parse_query("-\"a b\" -c"), Err(QueryError::OnlyNegations));
        assert_eq!(
            parse_query(" -timeout -..."),
            Err(QueryError::OnlyNegations)
        );
    }

    #[test]
    fn display_round_trips() {
        for q in [
            "Error Timeout",
            "\"UPSTREAM timeout\" multi-agent",
            "error -recovered -\"multi agent\" zztenth",
            "日本語 -x",
        ] {
            let parsed = parse_query(q).unwrap();
            let rendered = parsed.to_string();
            assert_eq!(parse_query(&rendered).unwrap(), parsed, "{rendered}");
        }
    }

    #[test]
    fn optional_query() {
        assert_eq!(parse_optional_query(None).unwrap(), None);
        assert_eq!(parse_optional_query(Some("")).unwrap(), None);
        assert_eq!(parse_optional_query(Some("  ")).unwrap(), None);
        assert_eq!(
            parse_optional_query(Some("a")).unwrap(),
            Some(TextQuery {
                clauses: vec![Clause::Term("a".into())]
            })
        );
        assert!(parse_optional_query(Some("\"")).is_err());
    }
}
