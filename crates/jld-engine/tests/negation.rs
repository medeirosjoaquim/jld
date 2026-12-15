//! `-term` / `-"phrase"` exclusions (AND NOT), as in qmd.

use std::fs;
use std::path::PathBuf;

use jld_core::filter::{parse_filters, validate_filters};
use jld_core::query::{QueryError, parse_query};
use jld_engine::{Collection, PayloadMode, Registry, SearchRequest, UpdateOptions};

const SCHEMA: &str = r#"
text = [{ path = "/message", boost = 1.0 }]
keyword = ["/service"]
integer = ["/status"]
boolean = []
"#;

fn setup() -> (tempfile::TempDir, PathBuf, Collection) {
    let td = tempfile::tempdir().unwrap();
    let root = td.path().join("logs");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("a.jsonl"),
        concat!(
            r#"{"service":"api","status":504,"message":"Upstream timeout after retry"}"#,
            "\n",
            r#"{"service":"web","status":200,"message":"Recovered after timeout"}"#,
            "\n",
            r#"{"service":"api","status":502,"message":"upstream connection refused"}"#,
            "\n",
            r#"{"service":"db","status":200,"message":"checkpoint complete"}"#,
            "\n"
        ),
    )
    .unwrap();
    let reg = Registry::with_dirs(td.path().join("config"), td.path().join("cache"));
    let schema = jld_core::schema::Schema::from_toml(SCHEMA).unwrap();
    reg.add("c", &root, Some(&schema)).unwrap();
    let coll = reg.open("c").unwrap();
    coll.update(&root, &UpdateOptions::default()).unwrap();
    (td, root, coll)
}

/// Lines of the hits, sorted (ranking order is not what these tests are about).
fn lines(coll: &Collection, q: &str, filters: &[&str]) -> Vec<u64> {
    let snap = coll.snapshot().unwrap();
    let q = parse_query(q).unwrap();
    let f = jld_core::filter::parse_filters(filters).unwrap();
    let tf = jld_core::filter::validate_filters(coll.schema(), &f).unwrap();
    snap.search(
        &SearchRequest {
            after: None,
            query: Some(&q),
            filters: &tf,
            k: 10,
            payload: PayloadMode::None,
        },
        None,
    )
    .unwrap()
    .iter()
    .map(|h| h.line)
    .collect::<Vec<u64>>()
    .into_iter()
    .fold(Vec::<u64>::new(), |mut acc, l| {
        acc.push(l);
        acc.sort_unstable();
        acc
    })
}

#[test]
fn exclusions_are_and_not() {
    let (_td, _root, coll) = setup();
    assert_eq!(lines(&coll, "timeout", &[]), vec![1, 2]);
    assert_eq!(lines(&coll, "timeout -recovered", &[]), vec![1]);
    assert_eq!(lines(&coll, "upstream", &[]), vec![1, 3]);
    assert_eq!(
        lines(&coll, "upstream -\"connection refused\"", &[]),
        vec![1]
    );
    assert_eq!(lines(&coll, "-\"upstream timeout\" timeout", &[]), vec![2]);
    assert_eq!(lines(&coll, "timeout -timeout", &[]), Vec::<u64>::new());
    assert_eq!(lines(&coll, "complete -timeout", &[]), vec![4]);
    // Exclusions compose with typed filters.
    assert_eq!(
        lines(&coll, "timeout -recovered", &["/service=\"web\""]),
        Vec::<u64>::new()
    );
    assert_eq!(
        lines(&coll, "timeout -\"after retry\"", &["/status>=500"]),
        Vec::<u64>::new()
    );
    // Case-insensitive like every term; a bare dash is a separator.
    assert_eq!(lines(&coll, "TIMEOUT -RECOVERED", &[]), vec![1]);
    // A bare dash separates two positive terms: `timeout AND recovered`.
    assert_eq!(lines(&coll, "timeout - recovered", &[]), vec![2]);
}

#[test]
fn only_negations_are_rejected() {
    let (_td, _root, coll) = setup();
    assert_eq!(
        parse_query("-timeout").unwrap_err(),
        QueryError::OnlyNegations
    );
    assert_eq!(
        parse_query("-\"a b\" -c").unwrap_err(),
        QueryError::OnlyNegations
    );
    assert!(matches!(parse_query("-..."), Err(QueryError::Empty)));
    // A negation that excludes nothing keeps every hit.
    assert_eq!(lines(&coll, "timeout -zzz_not_there", &[]), vec![1, 2]);
    let _ = coll;
}

/// `--after` pagination: filter-only results are ordered by (file number, offset), and a
/// cursor at the last hit of a page yields exactly the remaining records, once each.
#[test]
fn after_cursor_pages_a_filter_only_search() {
    let (_td, root, coll) = setup();
    fs::write(
        root.join("b.jsonl"),
        concat!(
            r#"{"service":"api","status":500,"message":"more one"}"#,
            "\n",
            r#"{"service":"api","status":500,"message":"more two"}"#,
            "\n"
        ),
    )
    .unwrap();
    fs::write(
        root.join("a.jsonl"),
        format!(
            "{}\n{}\n",
            r#"{"service":"api","status":500,"message":"alpha"}"#,
            r#"{"service":"api","status":500,"message":"beta"}"#
        ),
    )
    .unwrap();
    coll.update(&root, &UpdateOptions::default()).unwrap();
    let snap = coll.snapshot().unwrap();
    let q = parse_query("timeout").unwrap();
    let f = jld_core::filter::parse_filters(["/status>=500"]).unwrap();
    let tf = jld_core::filter::validate_filters(coll.schema(), &f).unwrap();
    let all = snap
        .search(
            &SearchRequest {
                query: None,
                filters: &tf,
                k: 100,
                payload: PayloadMode::None,
                after: None,
            },
            None,
        )
        .unwrap();
    assert_eq!(all.len(), 4, "two in a.jsonl, two in b.jsonl");
    // Pages of 2 chain through cursors without gaps or repeats.
    let mut seen = Vec::new();
    let mut after = None;
    for _ in 0..10 {
        let page = snap
            .search(
                &SearchRequest {
                    query: None,
                    filters: &tf,
                    k: 2,
                    payload: PayloadMode::None,
                    after,
                },
                None,
            )
            .unwrap();
        if page.is_empty() {
            break;
        }
        seen.extend(page.iter().map(|h| (h.path.clone(), h.line)));
        let last = page.last().unwrap();
        after = Some(jld_engine::Cursor {
            file_no: snap.manifest().entry_by_path(&last.path).unwrap().file_no,
            offset: last.offset,
        });
    }
    let expected: Vec<_> = all.iter().map(|h| (h.path.clone(), h.line)).collect();
    assert_eq!(seen, expected);
    // The cursor can be resolved from PATH:LINE and from an ID.
    let c1 = snap.cursor_at("b.jsonl", 2).unwrap().unwrap();
    let c2 = snap.cursor_for_id(&all[all.len() - 1].id).unwrap().unwrap();
    assert_eq!(
        c1,
        jld_engine::Cursor {
            file_no: snap.manifest().entry_by_path("b.jsonl").unwrap().file_no,
            offset: all[all.len() - 1].offset
        }
    );
    assert_eq!(c2, c1);
    assert!(snap.cursor_at("b.jsonl", 99).unwrap().is_none());
    // A cursor past the last record yields an empty page, not an error.
    let rest = snap
        .search(
            &SearchRequest {
                query: None,
                filters: &tf,
                k: 10,
                payload: PayloadMode::None,
                after: Some(c1),
            },
            None,
        )
        .unwrap();
    assert!(rest.is_empty());
    // Ranked searches have no stable cursor.
    let err = snap
        .search(
            &SearchRequest {
                query: Some(&q),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
                after: Some(c1),
            },
            None,
        )
        .unwrap_err();
    assert!(err.to_string().contains("--after"), "{err}");
}

#[test]
fn count_matching_honours_exclusions_and_filters() {
    let (_td, _root, coll) = setup();
    let snapshot = coll.snapshot().unwrap();
    let timeout = parse_query("timeout").unwrap();
    assert_eq!(snapshot.count_matching(Some(&timeout), &[]).unwrap(), 2);
    let excluded = parse_query("timeout -recovered").unwrap();
    assert_eq!(snapshot.count_matching(Some(&excluded), &[]).unwrap(), 1);
    let phrase = parse_query("\"upstream connection\" -\"connection refused\"").unwrap();
    assert_eq!(snapshot.count_matching(Some(&phrase), &[]).unwrap(), 0);
    let filters = parse_filters(["/service=\"api\""]).unwrap();
    let typed = validate_filters(coll.schema(), &filters).unwrap();
    assert_eq!(snapshot.count_matching(Some(&timeout), &typed).unwrap(), 1);
    assert_eq!(snapshot.count_matching(None, &typed).unwrap(), 2);
}
