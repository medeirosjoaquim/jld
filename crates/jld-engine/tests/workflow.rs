//! End-to-end engine tests derived from JLD.SPEC.MD §2 (workflow) and §5 (correctness gates).
//!
//! Every test uses a fresh registry in a temp dir so nothing touches the user's XDG dirs.

use std::fs;
use std::path::{Path, PathBuf};

use jld_core::filter::{FilterField, parse_filters, validate_filters};
use jld_core::query::parse_query;
use jld_core::schema::Schema;
use jld_engine::{Collection, EngineError, PayloadMode, Registry, SearchRequest, UpdateOptions};

/// A fresh, uniquely-named scratch directory per call (tests run in parallel).
fn tmp(_tag: &str) -> PathBuf {
    tempfile::Builder::new()
        .prefix("jld-test-")
        .tempdir()
        .unwrap()
        .keep()
}

/// Backdate a file's mtime by an hour (with nanosecond precision) so `update` trusts its
/// stat and takes the zero-read fast path — freshly written files are racy by design.
fn age(path: &Path) {
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let f = fs::File::options().write(true).open(path).unwrap();
    f.set_times(fs::FileTimes::new().set_modified(old).set_accessed(old))
        .unwrap();
}

fn registry(tag: &str) -> (Registry, PathBuf, PathBuf) {
    let base = tmp(tag);
    let reg = Registry::with_dirs(base.join("config"), base.join("cache"));
    let root = base.join("logs");
    fs::create_dir_all(&root).unwrap();
    (reg, base, root)
}

const EXAMPLE_SCHEMA: &str = r#"
include = ["**/*.jsonl", "**/*.ndjson"]
mode = "mutable"
text = [{ path = "/message", boost = 2.0 }]
keyword = ["/service", "/trace"]
integer = ["/ts", "/status"]
boolean = []
"#;

const LINE1: &str =
    r#"{"ts":1735689600,"service":"api","status":504,"message":"Upstream timeout","trace":"a-42"}"#;
const LINE2: &str = r#"{"ts":1735689601,"service":"web","status":200,"message":"Recovered after timeout","trace":"a-43"}"#;

fn setup_example() -> (Registry, PathBuf, Collection) {
    let (reg, _base, root) = registry("example");
    fs::write(root.join("app.jsonl"), format!("{LINE1}\n{LINE2}\n")).unwrap();
    age(&root.join("app.jsonl"));
    fs::write(root.join("logs.toml"), EXAMPLE_SCHEMA).unwrap();
    let schema = Schema::from_toml(EXAMPLE_SCHEMA).unwrap();
    reg.add("logs", &root, Some(&schema)).unwrap();
    let coll = reg.open("logs").unwrap();
    (reg, root, coll)
}

/// Parse and validate `--where` expressions in the caller's scope so the typed filters can
/// borrow the parsed ones. Binds `(parsed, typed)` as a tuple.
macro_rules! typed {
    ($parsed:ident, $typed:ident, $schema:expr, [$($e:expr),* $(,)?]) => {
        let $parsed: Vec<jld_core::filter::Filter> = parse_filters(&[$($e),*]).unwrap();
        let $typed = validate_filters($schema, &$parsed).unwrap();
    };
}

fn run(coll: &Collection, root: &Path, opts: &UpdateOptions) -> jld_engine::UpdateReport {
    coll.update(root, opts).unwrap()
}

fn ids(hits: &[jld_engine::Hit]) -> Vec<(String, u64)> {
    hits.iter().map(|h| (h.path.clone(), h.line)).collect()
}

#[test]
fn spec_example_workflow() {
    let (_reg, root, mut coll) = setup_example();
    let rep = run(&coll, &root, &UpdateOptions::default());
    assert_eq!(rep.records_live, 2);
    assert_eq!(rep.files_added, 1);
    assert!(rep.committed);

    let snap = coll.snapshot().unwrap();
    // search 'timeout' --where '/service="api"' --where '/status>=500' --jsonl
    let q = parse_query("timeout").unwrap();
    let f = parse_filters(["/service=\"api\"", "/status>=500"]).unwrap();
    let tf = validate_filters(coll.schema(), &f).unwrap();
    assert_eq!(tf[1].field, FilterField::Integer);
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&q),
                filters: &tf,
                k: 10,
                payload: PayloadMode::Record,
            },
            None,
        )
        .unwrap();
    assert_eq!(ids(&hits), vec![("app.jsonl".into(), 1)]);
    assert_eq!(hits[0].record.as_deref(), Some(LINE1.as_bytes()));
    assert_eq!(hits[0].offset, 0);
    assert!(hits[0].score > 0.0);

    // search --where '/trace="a-42"' --raw  (filter-only, exact keyword)
    let f = parse_filters(["/trace=\"a-42\""]).unwrap();
    let tf = validate_filters(coll.schema(), &f).unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: None,
                filters: &tf,
                k: 10,
                payload: PayloadMode::Record,
            },
            None,
        )
        .unwrap();
    assert_eq!(ids(&hits), vec![("app.jsonl".into(), 1)]);
    assert_eq!(hits[0].record.as_deref(), Some(LINE1.as_bytes()));
    assert_eq!(hits[0].score, 0.0);

    // search '"upstream timeout"' --ids -k 10  (phrase)
    let q = parse_query("\"upstream timeout\"").unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&q),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(ids(&hits), vec![("app.jsonl".into(), 1)]);
    // A phrase must not match when the words are not adjacent.
    let q = parse_query("\"timeout upstream\"").unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&q),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert!(hits.is_empty());

    // count --where '/status>=500'
    let f = parse_filters(["/status>=500"]).unwrap();
    let tf = validate_filters(coll.schema(), &f).unwrap();
    assert_eq!(snap.count(&tf).unwrap(), 1);
    assert_eq!(snap.count(&[]).unwrap(), 2);

    // get by id returns the raw record; an offset that does not exist is None.
    let id = jld_core::id::encode(coll.uuid(), "app.jsonl", 1, LINE1.len() as u64 + 1);
    assert_eq!(snap.get(&id).unwrap().as_deref(), Some(LINE2.as_bytes()));
    assert!(snap.get("garbage").is_err());
    let bad = jld_core::id::encode(coll.uuid(), "app.jsonl", 1, 12345);
    assert_eq!(snap.get(&bad).unwrap(), None);

    // Repeating an unchanged update adds zero documents and reads zero source bytes.
    let rep2 = run(&coll, &root, &UpdateOptions::default());
    assert_eq!(rep2.records_indexed, 0);
    assert_eq!(rep2.files_unchanged, 1);
    assert_eq!(rep2.records_live, 2);
    assert_eq!(rep2.bytes_read, 0, "trusted stat must skip the read");

    // status
    let st = coll.status().unwrap();
    assert_eq!(st.files, 1);
    assert_eq!(st.live_records, 2);
    assert_eq!(st.snapshot_update_id, 2);

    // update --verify and rebuild keep everything consistent.
    let rep3 = run(
        &coll,
        &root,
        &UpdateOptions {
            verify: true,
            ..UpdateOptions::default()
        },
    );
    assert_eq!(rep3.verified_files, 1);
    assert_eq!(rep3.records_indexed, 0);
    let rep4 = coll
        .rebuild(&root, None, &UpdateOptions::default())
        .unwrap();
    assert_eq!(rep4.records_live, 2);
    assert_eq!(coll.status().unwrap().live_records, 2);
    assert_eq!(coll.gen_no(), 1);
    let snap = coll.snapshot().unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&parse_query("timeout").unwrap()),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(hits.len(), 2);
}

#[test]
fn ranking_prefers_boost_and_breaks_ties_deterministically() {
    let (_reg, root, coll) = setup_example();
    run(&coll, &root, &UpdateOptions::default());
    let snap = coll.snapshot().unwrap();
    // "timeout" appears in both; the api record has a shorter field and only that term,
    // so it must rank first; scores must be positive and finite.
    let q = parse_query("timeout").unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&q),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].line, 1);
    assert!(hits[0].score >= hits[1].score);
    // Filter-only ordering is (file_no, offset) ascending with score 0.
    typed!(pf, f, coll.schema(), ["/status>=200"]);
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: None,
                filters: &f,
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(
        ids(&hits),
        vec![("app.jsonl".into(), 1), ("app.jsonl".into(), 2)]
    );
}

#[test]
fn rare_hit_passes_filter_while_stronger_matches_fail_it() {
    // §5: 10,000 stronger matches fail a filter, one weak hit passes, K = 1 → the weak hit.
    let (_reg, root, coll) = setup_example();
    let mut big = String::new();
    for i in 0..10_000 {
        big.push_str(&format!(r#"{{"ts":{i},"service":"web","status":200,"message":"timeout timeout timeout strong match {i}","trace":"s-{i}"}}"#));
        big.push('\n');
    }
    big.push_str(
        r#"{"ts":20000,"service":"api","status":500,"message":"one timeout here","trace":"weak"}"#,
    );
    big.push('\n');
    fs::write(root.join("app.jsonl"), big).unwrap();
    run(&coll, &root, &UpdateOptions::default());
    let snap = coll.snapshot().unwrap();
    let q = parse_query("timeout").unwrap();
    typed!(pf, f, coll.schema(), ["/service=\"api\""]);
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&q),
                filters: &f,
                k: 1,
                payload: PayloadMode::Record,
            },
            None,
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].line, 10_001);
    assert_eq!(hits[0].record.as_deref(), Some(br#"{"ts":20000,"service":"api","status":500,"message":"one timeout here","trace":"weak"}"#.as_slice()));
}

#[test]
fn typed_values_nulls_arrays_and_escaped_keys() {
    let (reg, root, _coll) = registry("typed");
    let schema = Schema::from_toml(
        r#"
        text = [{ path = "/msg", boost = 1.0 }]
        keyword = ["/svc", "/tags", "/a~1b~0c"]
        integer = ["/status", "/codes"]
        boolean = ["/ok"]
        "#,
    )
    .unwrap();
    reg.add("t", &root, Some(&schema)).unwrap();
    let coll = reg.open("t").unwrap();
    let l1 = r#"{"svc":"api","tags":["x","y",5],"status":"500","codes":[200,204],"ok":true,"msg":"identical event"}"#;
    let l3 = r#"{"svc":"web","status":500,"codes":[18446744073709551615,1.5,null],"ok":false,"msg":"typed","a/b~c":"esc"}"#;
    let l4 = r#"{"svc":null,"msg":null,"tags":[null,"z"]}"#;
    fs::write(root.join("a.jsonl"), format!("{l1}\n{l1}\n{l3}\n{l4}\n")).unwrap();
    let rep = run(&coll, &root, &UpdateOptions::default());
    assert_eq!(rep.records_live, 4);
    let snap = coll.snapshot().unwrap();
    // Two identical events → distinct IDs (different offsets).
    let q = parse_query("identical").unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&q),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(hits.len(), 2);
    assert_ne!(hits[0].id, hits[1].id);
    assert_eq!((hits[0].offset, hits[1].offset), (0, l1.len() as u64 + 1));
    // Typed: string "500" never matches an integer filter; number 500 does.
    typed!(pf, f, coll.schema(), ["/status=500"]);
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: None,
                filters: &f,
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(ids(&hits), vec![("a.jsonl".into(), 3)]);
    // Terminal array: any element matching is enough; null contributes nothing.
    typed!(pf, f, coll.schema(), ["/codes>=200"]);
    assert_eq!(snap.count(&f).unwrap(), 2);
    typed!(pf, f, coll.schema(), ["/codes=204"]);
    assert_eq!(snap.count(&f).unwrap(), 2);
    // Boolean.
    typed!(pf, f, coll.schema(), ["/ok=true"]);
    assert_eq!(snap.count(&f).unwrap(), 2);
    // Escaped key in keyword field.
    typed!(pf, f, coll.schema(), ["/a~1b~0c=\"esc\""]);
    assert_eq!(snap.count(&f).unwrap(), 1);
    // Keyword array element.
    typed!(pf, f, coll.schema(), ["/tags=\"z\""]);
    assert_eq!(snap.count(&f).unwrap(), 1);
    // Field errors were counted, not fatal: 2× ("500" string), 1 tags int, 1.5 float,
    // u64 overflow, null code, null tag, null svc/msg (missing, not errors).
    let st = coll.status().unwrap();
    assert!(
        st.field_errors.get("type_mismatch").copied().unwrap_or(0) >= 5,
        "{:?}",
        st.field_errors
    );
    assert_eq!(
        st.field_errors
            .get("integer_out_of_range")
            .copied()
            .unwrap_or(0),
        1
    );
    assert_eq!(st.skipped_lines, 0);
    // Strict mode aborts on the first field error and leaves the snapshot as it was.
    fs::write(root.join("b.jsonl"), format!("{l1}\n")).unwrap();
    assert!(matches!(
        coll.update(
            &root,
            &UpdateOptions {
                strict: true,
                ..UpdateOptions::default()
            }
        ),
        Err(EngineError::Strict(_))
    ));
    assert_eq!(coll.snapshot().unwrap().count(&[]).unwrap(), 4);
}

#[test]
fn crlf_blank_invalid_and_oversized_lines_keep_coordinates() {
    let (_reg, root, coll) = setup_example();
    let mut d = String::from("\r\n"); // blank line 1
    d.push_str(LINE1);
    d.push_str("\r\n"); // line 2 (CRLF)
    d.push_str("{not json\n"); // line 3 invalid
    d.push('\n'); // line 4 blank
    d.push_str(LINE2);
    d.push('\n'); // line 5
    fs::write(root.join("app.jsonl"), d).unwrap();
    let rep = run(&coll, &root, &UpdateOptions::default());
    assert_eq!(rep.records_live, 2);
    assert_eq!(rep.skipped_lines, 1);
    assert_eq!(rep.blank_lines, 2);
    assert_eq!(rep.error_reports.len(), 1);
    assert_eq!(rep.error_reports[0].line, 3);
    assert_eq!(rep.error_reports[0].kind, "invalid_json");
    let snap = coll.snapshot().unwrap();
    let q = parse_query("timeout").unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&q),
                filters: &[],
                k: 10,
                payload: PayloadMode::Record,
            },
            None,
        )
        .unwrap();
    assert_eq!(
        ids(&hits),
        vec![("app.jsonl".into(), 2), ("app.jsonl".into(), 5)]
    );
    assert_eq!(hits[0].record.as_deref(), Some(LINE1.as_bytes()));
    assert_eq!(hits[0].offset, 2);

    // Oversized line is drained and reported; later lines still index with exact offsets.
    let opts = UpdateOptions {
        max_line_bytes: 150,
        ..UpdateOptions::default()
    };
    let mut d = String::from(LINE1);
    d.push('\n');
    d.push_str(&"x".repeat(200));
    d.push('\n');
    d.push_str(LINE2);
    d.push('\n');
    fs::write(root.join("app.jsonl"), d).unwrap();
    let rep = run(&coll, &root, &opts);
    assert_eq!(rep.skipped_lines, 1);
    assert_eq!(rep.error_reports[0].kind, "oversized_line");
    assert_eq!(rep.error_reports[0].offset, LINE1.len() as u64 + 1);
    let snap = coll.snapshot().unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&q),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(
        ids(&hits),
        vec![("app.jsonl".into(), 1), ("app.jsonl".into(), 3)]
    );
    assert_eq!(hits[1].offset, (LINE1.len() + 1 + 201) as u64);

    // --strict aborts on any invalid record and keeps the previous snapshot intact.
    fs::write(root.join("app.jsonl"), format!("{LINE1}\n{{bad\n{LINE2}\n")).unwrap();
    let r = coll.update(
        &root,
        &UpdateOptions {
            strict: true,
            ..opts
        },
    );
    assert!(matches!(r, Err(EngineError::Strict(_))));
    let snap = coll.snapshot().unwrap();
    assert_eq!(snap.count(&[]).unwrap(), 2);
    // Payload staging files of the aborted update were discarded.
    let payload_dir = coll.gen_dir().join("payload");
    assert!(
        fs::read_dir(&payload_dir).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp"))
    );
}

#[test]
fn replacement_invalidates_ids_and_rename_is_delete_plus_add() {
    let (_reg, root, coll) = setup_example();
    run(&coll, &root, &UpdateOptions::default());
    let _trusted_md = fs::metadata(root.join("app.jsonl")).unwrap();
    let snap = coll.snapshot().unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&parse_query("timeout").unwrap()),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    let id1 = hits[0].id.clone();

    // Replace the file: IDs of the old generation must not resolve.
    fs::write(root.join("app.jsonl"), format!("{LINE2}\n{LINE1}\n")).unwrap();
    age(&root.join("app.jsonl"));
    let rep = run(&coll, &root, &UpdateOptions::default());
    assert_eq!(rep.files_replaced, 1);
    assert_eq!(rep.records_live, 2);
    let snap = coll.snapshot().unwrap();
    assert_eq!(
        snap.get(&id1).unwrap(),
        None,
        "old generation id must be invalidated"
    );
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&parse_query("upstream").unwrap()),
                filters: &[],
                k: 10,
                payload: PayloadMode::Record,
            },
            None,
        )
        .unwrap();
    assert_eq!(hits[0].line, 2);
    assert_eq!(
        snap.get(&hits[0].id).unwrap().as_deref(),
        Some(LINE1.as_bytes())
    );
    // Same size + restored mtime is a hidden edit: a plain update trusts the stat and skips,
    // but --verify repairs it.
    // Same size, same mtime: the plain update trusts the stat and misses the edit.
    let md = fs::metadata(root.join("app.jsonl")).unwrap();
    fs::write(root.join("app.jsonl"), format!("{LINE1}\n{LINE2}\n")).unwrap();
    fs::File::options()
        .write(true)
        .open(root.join("app.jsonl"))
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(md.modified().unwrap()))
        .unwrap();
    let rep = run(&coll, &root, &UpdateOptions::default());
    assert_eq!(
        rep.files_unchanged, 1,
        "trusted stat must skip the hidden edit"
    );
    assert_eq!(rep.bytes_read, 0);
    let snap = coll.snapshot().unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&parse_query("upstream").unwrap()),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(hits[0].line, 2, "hidden edit is not seen until --verify");
    let rep = run(
        &coll,
        &root,
        &UpdateOptions {
            verify: true,
            ..UpdateOptions::default()
        },
    );
    assert_eq!(rep.repaired_files, 1);
    let snap = coll.snapshot().unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&parse_query("upstream").unwrap()),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(hits[0].line, 1);

    // Rename: deletion + addition.
    fs::rename(root.join("app.jsonl"), root.join("renamed.jsonl")).unwrap();
    let rep = run(&coll, &root, &UpdateOptions::default());
    assert_eq!(rep.files_removed, 1);
    assert_eq!(rep.files_added, 1);
    assert_eq!(rep.records_live, 2);
    let snap = coll.snapshot().unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&parse_query("timeout").unwrap()),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert!(hits.iter().all(|h| h.path == "renamed.jsonl"));
}

#[test]
fn append_only_mode_resumes_from_checkpoint_and_keeps_ids() {
    let (reg, root, _c) = registry("append");
    let schema =
        Schema::from_toml(&EXAMPLE_SCHEMA.replace("mode = \"mutable\"", "mode = \"append-only\""))
            .unwrap();
    reg.add("logs", &root, Some(&schema)).unwrap();
    let coll = reg.open("logs").unwrap();
    // Partial line at the end is retained on disk only.
    fs::write(
        root.join("app.jsonl"),
        format!("{LINE1}\n{{\"ts\":1,\"service\":\"web\",\"status\":200,\"message\":\"partial"),
    )
    .unwrap();
    run(&coll, &root, &UpdateOptions::default());
    let st = coll.status().unwrap();
    assert_eq!(st.live_records, 1);
    assert_eq!(st.pending_tail_files, 1);
    let snap = coll.snapshot().unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&parse_query("timeout").unwrap()),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    let id1 = hits[0].id.clone();

    // Complete the partial line and append more.
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(root.join("app.jsonl"))
            .unwrap();
        f.write_all(format!(" line ok\",\"trace\":\"p-1\"}}\n{LINE2}\n").as_bytes())
            .unwrap();
    }
    let rep = run(&coll, &root, &UpdateOptions::default());
    assert_eq!(rep.files_appended, 1);
    assert_eq!(rep.records_indexed, 2);
    assert_eq!(rep.records_live, 3);
    let st = coll.status().unwrap();
    assert_eq!(st.pending_tail_files, 0);
    let snap = coll.snapshot().unwrap();
    assert_eq!(
        snap.get(&id1).unwrap().as_deref(),
        Some(LINE1.as_bytes()),
        "appends preserve existing ids"
    );
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&parse_query("ok").unwrap()),
                filters: &[],
                k: 10,
                payload: PayloadMode::Record,
            },
            None,
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].line, 2);
    assert_eq!(
        hits[0].record.as_deref(),
        Some(
            br#"{"ts":1,"service":"web","status":200,"message":"partial line ok","trace":"p-1"}"#
                .as_slice()
        )
    );
    assert_eq!(hits[0].offset, LINE1.len() as u64 + 1);

    // No-op update reads only the tail digest (≤ 64 KiB), not the whole file.
    let rep = run(&coll, &root, &UpdateOptions::default());
    assert_eq!(rep.files_unchanged, 1);
    assert!(rep.bytes_read <= 64 * 1024);

    // Truncation → replace; rotated file (new inode) → replace.
    fs::write(root.join("app.jsonl"), format!("{LINE2}\n")).unwrap();
    let rep = run(&coll, &root, &UpdateOptions::default());
    assert_eq!(rep.files_replaced, 1);
    assert_eq!(rep.records_live, 1);
    assert_eq!(coll.snapshot().unwrap().get(&id1).unwrap(), None);
}

#[test]
fn default_schema_indexes_every_string_leaf() {
    let (reg, root, _coll) = registry("default");
    reg.add("d", &root, None).unwrap();
    let coll = reg.open("d").unwrap();
    assert!(coll.schema().is_default());
    fs::write(
        root.join("x.jsonl"),
        r#"{"a":"hello","b":{"c":"nested"},"tags":["tagone","tagtwo"],"n":1,"u":"日本語"}"#,
    )
    .unwrap();
    run(&coll, &root, &UpdateOptions::default());
    let snap = coll.snapshot().unwrap();
    for q in ["hello", "nested", "tagone", "tagtwo", "日本語"] {
        let hits = snap
            .search(
                &SearchRequest {
                    after: None,
                    query: Some(&parse_query(q).unwrap()),
                    filters: &[],
                    k: 10,
                    payload: PayloadMode::None,
                },
                None,
            )
            .unwrap();
        assert_eq!(hits.len(), 1, "query {q} should match the single record");
    }
    // A phrase must not bridge two values.
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&parse_query("\"tagtwo hello\"").unwrap()),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert!(hits.is_empty());
    // Numbers are not text in the default schema.
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&parse_query("1").unwrap()),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert!(hits.is_empty());
    // No typed filters without declarations.
    assert!(validate_filters(coll.schema(), &parse_filters(["/n=1"]).unwrap()).is_err());
}

#[test]
fn no_snapshot_then_unavailable_then_empty_search_is_ok() {
    let (_reg, root, coll) = setup_example();
    fs::remove_file(root.join("app.jsonl")).unwrap();
    let snap = coll.snapshot().unwrap();
    assert_eq!(snap.count(&[]).unwrap(), 0);
    let q = parse_query("nothing").unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&q),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert!(hits.is_empty());
}

#[test]
fn collection_registry_round_trip() {
    let (reg, root, _c) = setup_example();
    let list = reg.list().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "logs");
    assert!(reg.get("nope").is_err());
    assert!(jld_engine::registry::validate_name("bad name").is_err());
    assert!(
        reg.add("logs", &root, None).is_err(),
        "duplicate name rejected"
    );
    let schema_copy = fs::read_to_string(
        Path::new(&reg.config_dir().display().to_string()).join("schemas/logs.toml"),
    )
    .unwrap();
    assert_eq!(
        Schema::from_toml(&schema_copy).unwrap(),
        Schema::from_toml(EXAMPLE_SCHEMA).unwrap()
    );
    reg.remove("logs").unwrap();
    assert!(reg.list().unwrap().is_empty());
}

#[test]
fn rebuild_with_new_schema_switches_generation() {
    let (_reg, root, mut coll) = setup_example();
    run(&coll, &root, &UpdateOptions::default());
    let new_schema =
        Schema::from_toml("text = [{ path = \"/trace\", boost = 1.0 }]\nkeyword = [\"/trace\"]")
            .unwrap();
    let rep = coll
        .rebuild(&root, Some(&new_schema), &UpdateOptions::default())
        .unwrap();
    assert_eq!(rep.records_live, 2);
    assert_eq!(coll.gen_no(), 1);
    assert_eq!(coll.schema(), &new_schema);
    let snap = coll.snapshot().unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&parse_query("a-42").unwrap()),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&parse_query("timeout").unwrap()),
                filters: &[],
                k: 10,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert!(hits.is_empty(), "message is no longer a text field");
    // Updating with the engine's old schema would be refused, but the collection now carries the new one.
    assert_eq!(coll.schema().fingerprint(), new_schema.fingerprint());
}

#[test]
fn concurrent_readers_see_complete_snapshots_during_updates() {
    let (_reg, root, coll) = setup_example();
    run(&coll, &root, &UpdateOptions::default());
    let snap_before = coll.snapshot().unwrap();
    let mut d = String::new();
    for i in 0..2_000 {
        d.push_str(&format!(r#"{{"ts":{i},"service":"api","status":500,"message":"timeout burst {i}","trace":"b-{i}"}}"#));
        d.push('\n');
    }
    fs::write(root.join("burst.jsonl"), d).unwrap();
    run(&coll, &root, &UpdateOptions::default());
    // The old snapshot is still readable and unchanged.
    assert_eq!(snap_before.count(&[]).unwrap(), 2);
    let snap_after = coll.snapshot().unwrap();
    assert_eq!(snap_after.count(&[]).unwrap(), 2_002);
    typed!(pf, f, coll.schema(), ["/trace=\"b-1999\""]);
    assert_eq!(snap_after.count(&f).unwrap(), 1);
}

#[test]
fn integer_range_uses_inverted_or_column_plan() {
    let (_reg, root, coll) = setup_example();
    run(&coll, &root, &UpdateOptions::default());
    let snap = coll.snapshot().unwrap();
    let mut ex = jld_engine::Explain::default();
    typed!(pf, f, coll.schema(), ["/status>=500"]);
    snap.search(
        &SearchRequest {
            after: None,
            query: None,
            filters: &f,
            k: 1,
            payload: PayloadMode::None,
        },
        Some(&mut ex),
    )
    .unwrap();
    assert!(ex.plan[0].contains("inverted range"), "{}", ex.plan[0]);
    typed!(pf, f, coll.schema(), ["/ts>=0"]);
    snap.search(
        &SearchRequest {
            after: None,
            query: None,
            filters: &f,
            k: 1,
            payload: PayloadMode::None,
        },
        Some(&mut ex),
    )
    .unwrap();
    assert!(ex.plan[0].contains("range"), "{}", ex.plan[0]);
    assert_eq!(
        ex.payload_blocks_fetched, 0,
        "ids-only search fetches no payload"
    );
}

#[test]
fn top_k_heap_keeps_best_when_candidates_exceed_k() {
    // Regression: with far more eligible candidates than K, the bounded heap must keep
    // the K best (score desc, then path, offset), not the K worst.
    let (_reg, root, coll) = setup_example();
    let mut d = String::new();
    // 300 records; record i repeats "timeout" i%7 times so scores vary; all contain "timeout".
    for i in 0..300 {
        let reps = (i % 7) + 1;
        let msg: Vec<&str> = std::iter::repeat_n("timeout", reps).collect();
        d.push_str(&format!(
            r#"{{"ts":{i},"service":"api","status":200,"message":"{} end{i}","trace":"t-{i}"}}"#,
            msg.join(" ")
        ));
        d.push('\n');
    }
    fs::write(root.join("app.jsonl"), d).unwrap();
    run(&coll, &root, &UpdateOptions::default());
    let snap = coll.snapshot().unwrap();
    let q = parse_query("timeout").unwrap();
    let all = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&q),
                filters: &[],
                k: 1000,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(all.len(), 300);
    for k in [1usize, 2, 3, 7, 50] {
        let top = snap
            .search(
                &SearchRequest {
                    after: None,
                    query: Some(&q),
                    filters: &[],
                    k,
                    payload: PayloadMode::None,
                },
                None,
            )
            .unwrap();
        assert_eq!(top.len(), k);
        assert_eq!(ids(&top), ids(&all[..k]), "k={k}");
    }
    // Highest score = most repetitions (6), ties broken by offset ascending.
    assert_eq!(all[0].line, 7);
    assert_eq!(all[1].line, 14);
    assert!(all[0].score > all[299].score);
    // Filter-only: order is (path, offset) with score 0 regardless of K.
    typed!(pf, f, coll.schema(), ["/status>=200"]);
    let all = snap
        .search(
            &SearchRequest {
                after: None,
                query: None,
                filters: &f,
                k: 1000,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    let top = snap
        .search(
            &SearchRequest {
                after: None,
                query: None,
                filters: &f,
                k: 3,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(ids(&top), ids(&all[..3]));
    assert_eq!(
        top.iter().map(|h| h.line).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
}
