#![no_main]
use jld_core::{
    analyzer::{MAX_QUERY_TOKENS, analyze_terms},
    query::{Clause, parse_query},
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(q) = parse_query(&String::from_utf8_lossy(data)) {
        assert!((1..=MAX_QUERY_TOKENS).contains(&q.token_count()));
        // A query that parses always has something to match.
        assert!(!q.is_only_negations());
        // It renders back to itself, except when lowercasing introduced a combining mark
        // (U+0130 → i + U+0307): re-analysing that text splits at the mark. Index and query
        // agree with each other (both split, then lowercase), so this is not a mismatch.
        let rendered = q.to_string();
        if !rendered.contains('\u{307}') {
            assert_eq!(parse_query(&rendered).unwrap(), q);
        }
        for clause in q.clauses {
            assert!(!matches!(clause.positive(), Clause::Exclude(_)));
            for token in clause.tokens() {
                for token in clause.tokens() {
                    assert!(!token.is_empty());
                    let again = analyze_terms(token).unwrap();
                    // U+0130 lowercases to i + combining dot after tokenization.
                    // On the next pass that dot acts as a separator.
                    if token.contains('\u{307}') {
                        assert!(
                            token
                                .replace("i\u{307}", "i")
                                .chars()
                                .all(char::is_alphanumeric)
                        );
                        assert_eq!(
                            again,
                            token
                                .split('\u{307}')
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                        );
                    } else {
                        assert_eq!(again, std::slice::from_ref(token));
                    }
                }
            }
        }
    }
});
