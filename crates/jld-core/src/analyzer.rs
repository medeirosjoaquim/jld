//! The versioned text analyzer.
//!
//! Shared by indexing and query time so a query term can never be analyzed differently
//! from the documents it must match (JLD.SPEC.MD §3 "Text").
//!
//! - Tokens are maximal runs of `char::is_alphanumeric()` characters (Unicode-aware:
//!   letters, digits, letter-numbers, other numbers). Everything else is a separator.
//!   This means `multi-agent`, `DEC-0054`, `2026.4.10` and `src/lib/i18n.ts` all split
//!   into several tokens — a query term containing separators therefore becomes a phrase.
//! - Tokens are lowercased with the Unicode default lowercase mapping of each char
//!   (`char::to_lowercase`), no stemming, no stop-word removal.
//! - Byte offsets into the *original* (non-lowercased) string are retained for highlighting.
//! - A term longer than [`MAX_TERM_BYTES`] (UTF-8 bytes after lowercasing) is an error:
//!   [`analyze`] reports it via [`AnalysisError::OversizedTerm`] so callers must reject it
//!   explicitly instead of silently indexing nothing.

use thiserror::Error;

/// Bump when tokenization rules change. Stored in manifests and in the index so a
/// query is rejected (or the collection flagged for rebuild) when versions differ.
pub const ANALYZER_VERSION: u32 = 1;

/// Minimum number of positions separating consecutive values of one field. Tantivy inserts
/// exactly one between values (`POSITION_GAP = 1` in its `postings_writer.rs`); any value ≥ 1
/// prevents an exact phrase — the only phrase mode in v1 — from bridging two values.
pub const POSITION_GAP: u32 = 1;

/// Maximum number of tokens a query may contain after analysis.
pub const MAX_QUERY_TOKENS: usize = 64;

/// Maximum UTF-8 byte length of a single lowercased term. Longer runs are rejected.
pub const MAX_TERM_BYTES: usize = 512;

/// One analyzed token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// Lowercased term text.
    pub term: String,
    /// Byte offset of the first byte of the token in the original string.
    pub start: usize,
    /// Byte offset one past the last byte of the token in the original string.
    pub end: usize,
}

impl Token {
    /// The original (non-lowercased) slice of `text`.
    pub fn original<'a>(&self, text: &'a str) -> &'a str {
        &text[self.start..self.end]
    }
}

/// Errors from analysis.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AnalysisError {
    /// A single token exceeded [`MAX_TERM_BYTES`]. Carries the offending length.
    #[error("term exceeds {MAX_TERM_BYTES} bytes (got {0} bytes)")]
    OversizedTerm(usize),
}

/// Split `text` into lowercased alphanumeric tokens with byte offsets.
///
/// This is the hot path at index time; keep it allocation-free per token where possible
/// (one `String` per token is acceptable for v1).
pub fn analyze(text: &str) -> Result<Vec<Token>, AnalysisError> {
    token_runs(text)
        .map(|(start, end)| {
            Ok(Token {
                term: checked_term(&text[start..end])?,
                start,
                end,
            })
        })
        .collect()
}

/// Same as [`analyze`] but yields term strings only; convenient for query analysis.
pub fn analyze_terms(text: &str) -> Result<Vec<String>, AnalysisError> {
    token_runs(text)
        .map(|(start, end)| checked_term(&text[start..end]))
        .collect()
}

/// `true` when `c` is a token character (Unicode alphanumeric).
#[inline]
pub fn is_token_char(c: char) -> bool {
    c.is_alphanumeric()
}

/// Lowercase a term per the analyzer rules. Exposed so Tantivy tokenizers and the
/// reference evaluator use exactly the same mapping.
///
/// The mapping is applied per character. `str::to_lowercase` is deliberately not used:
/// it maps a word-final `Σ` to `ς` instead of `σ`, so it depends on context.
#[inline]
pub fn lowercase(term: &str) -> String {
    if term.is_ascii() {
        term.to_ascii_lowercase()
    } else {
        term.chars().flat_map(char::to_lowercase).collect()
    }
}

/// Byte ranges of the maximal runs of token characters in `text`.
fn token_runs(text: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut chars = text.char_indices();
    std::iter::from_fn(move || {
        let (start, _) = chars.find(|&(_, c)| is_token_char(c))?;
        let end = chars
            .find(|&(_, c)| !is_token_char(c))
            .map_or(text.len(), |(i, _)| i);
        Some((start, end))
    })
}

/// Lowercase one token and enforce [`MAX_TERM_BYTES`].
fn checked_term(raw: &str) -> Result<String, AnalysisError> {
    let term = lowercase(raw);
    if term.len() > MAX_TERM_BYTES {
        return Err(AnalysisError::OversizedTerm(term.len()));
    }
    Ok(term)
}

/// Count of tokens in `text` without materializing them (used for field lengths).
pub fn count_tokens(text: &str) -> usize {
    token_runs(text).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms(s: &str) -> Vec<String> {
        analyze_terms(s).unwrap()
    }

    #[test]
    fn splits_on_non_alphanumeric() {
        assert_eq!(terms("Hello, World!"), vec!["hello", "world"]);
        assert_eq!(terms("multi-agent"), vec!["multi", "agent"]);
        assert_eq!(terms("2026.4.10"), vec!["2026", "4", "10"]);
        assert_eq!(terms("src/lib/i18n.ts"), vec!["src", "lib", "i18n", "ts"]);
    }

    #[test]
    fn unicode_is_alphanumeric() {
        assert_eq!(terms("Ünïcödé façade"), vec!["ünïcödé", "façade"]);
        assert_eq!(terms("日本語 テスト"), vec!["日本語", "テスト"]);
        assert_eq!(terms("Ωmega"), vec!["ωmega"]);
    }

    #[test]
    fn no_stop_words_no_stemming() {
        assert_eq!(terms("the running dogs"), vec!["the", "running", "dogs"]);
    }

    #[test]
    fn empty_and_separators_only() {
        assert!(terms("").is_empty());
        assert!(terms("  ... ---  ").is_empty());
    }

    #[test]
    fn offsets_point_into_original() {
        let text = "AbC def";
        let toks = analyze(text).unwrap();
        assert_eq!(toks[0].original(text), "AbC");
        assert_eq!(toks[1].original(text), "def");
        assert_eq!(toks[0].term, "abc");
    }

    #[test]
    fn oversized_term_is_rejected() {
        let long = "a".repeat(MAX_TERM_BYTES + 1);
        assert_eq!(
            analyze(&long),
            Err(AnalysisError::OversizedTerm(MAX_TERM_BYTES + 1))
        );
        let ok = "a".repeat(MAX_TERM_BYTES);
        assert!(analyze(&ok).is_ok());
    }

    #[test]
    fn limit_applies_to_lowercased_bytes() {
        // `İ` is 2 bytes but lowercases to 3 (`i` + combining dot).
        let s = "İ".repeat(200);
        assert!(s.len() <= MAX_TERM_BYTES);
        assert_eq!(analyze(&s), Err(AnalysisError::OversizedTerm(600)));
    }

    #[test]
    fn lowercase_is_per_char_and_matches_analyze() {
        assert_eq!(lowercase("ΟΔΟΣ"), "οδοσ");
        for s in ["ΟΔΟΣ", "İstanbul", "ABC", "ẞ"] {
            assert_eq!(analyze(s).unwrap()[0].term, lowercase(s));
        }
    }

    #[test]
    fn multibyte_offsets() {
        let text = "«Été» 日本!";
        let originals: Vec<_> = analyze(text)
            .unwrap()
            .iter()
            .map(|t| t.original(text).to_string())
            .collect();
        assert_eq!(originals, ["Été", "日本"]);
    }

    #[test]
    fn count_tokens_matches_analyze() {
        for s in ["", "a b c", "x,y;z", "日本語 テスト", "one"] {
            assert_eq!(count_tokens(s), analyze(s).unwrap().len());
        }
    }
}
