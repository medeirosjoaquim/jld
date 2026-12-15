//! Field discovery and `path:line` access, through the public API.

use std::fs;
use std::path::PathBuf;

use jld_core::schema::Schema;
use jld_engine::{
    Collection, EngineError, FieldSummary, Registry, Snapshot, UpdateOptions, set_thread_failpoint,
};
use tempfile::TempDir;

const SCHEMA: &str = r#"
text = [{ path = "/message", boost = 2.0 }]
keyword = ["/service", "/tags"]
integer = ["/status", "/http.code"]
boolean = ["/ok"]
"#;

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    coll: Collection,
}

impl Fixture {
    fn new(schema: Option<&str>) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::with_dirs(dir.path().join("config"), dir.path().join("cache"));
        let root = dir.path().join("logs");
        fs::create_dir(&root).unwrap();
        let schema = schema.map(|s| Schema::from_toml(s).unwrap());
        reg.add("logs", &root, schema.as_ref()).unwrap();
        let coll = reg.open("logs").unwrap();
        Fixture {
            _dir: dir,
            root,
            coll,
        }
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        fs::write(self.root.join(name), content).unwrap();
    }

    fn update(&self) -> Snapshot {
        self.coll
            .update(&self.root, &UpdateOptions::default())
            .unwrap();
        self.coll.snapshot().unwrap()
    }
}

/// 100 records: service api 60, web 30, db 10; status 200 x90, 404 x7, 500 x3; ok true x25,
/// false x50, absent x25; tags on every tenth record.
fn skewed() -> String {
    (0..100)
        .map(|i| {
            let service = match i {
                0..60 => "api",
                60..90 => "web",
                _ => "db",
            };
            let status = match i {
                0..90 => 200,
                90..97 => 404,
                _ => 500,
            };
            let ok = match i % 4 {
                0 => r#","ok":true"#,
                1 | 2 => r#","ok":false"#,
                _ => "",
            };
            let tags = if i % 10 == 0 {
                r#","tags":["x","y"]"#
            } else {
                ""
            };
            format!(
                r#"{{"service":"{service}","status":{status},"http.code":{},"message":"Request {i} done"{ok}{tags}}}"#,
                i - 50
            ) + "\n"
        })
        .collect()
}

fn pairs(items: &[(String, u64)]) -> Vec<(&str, u64)> {
    items.iter().map(|(v, n)| (v.as_str(), *n)).collect()
}

fn text(record: Option<Vec<u8>>) -> Option<String> {
    record.map(|r| String::from_utf8(r).unwrap())
}

#[test]
fn discover_reports_typed_statistics() {
    let f = Fixture::new(Some(SCHEMA));
    f.write("app.jsonl", skewed());
    let snap = f.update();
    let s = snap.discover(10).unwrap();
    assert_eq!(s.records, 100);

    let service = &s.keyword[0];
    assert_eq!(service.pointer, "/service");
    assert_eq!((service.distinct_terms, service.docs_with_value), (3, 100));
    assert_eq!(
        pairs(&service.top_values),
        [("api", 60), ("web", 30), ("db", 10)]
    );
    // Two values per record: coverage counts records, not values. Ties go by value.
    let tags = &s.keyword[1];
    assert_eq!((tags.distinct_terms, tags.docs_with_value), (2, 10));
    assert_eq!(pairs(&tags.top_values), [("x", 10), ("y", 10)]);

    let status = &s.integer[0];
    assert_eq!((status.min, status.max), (200, 500));
    assert_eq!((status.distinct_values, status.docs_with_value), (3, 100));
    assert_eq!(status.top_values, [(200, 90), (404, 7), (500, 3)]);
    // Negative values, and a dot in the field name.
    let code = &s.integer[1];
    assert_eq!((code.min, code.max), (-50, 49));
    assert_eq!((code.distinct_values, code.docs_with_value), (100, 100));
    assert_eq!(code.top_values[0], (-50, 1));

    let ok = &s.boolean[0];
    assert_eq!(
        (ok.true_docs, ok.false_docs, ok.docs_with_value),
        (25, 50, 75)
    );

    let message = &s.text[0];
    assert_eq!((message.pointer.as_str(), message.boost), ("/message", 2.0));
    assert_eq!(
        (message.distinct_terms, message.docs_with_value),
        (102, 100)
    );
    assert_eq!(
        pairs(&message.top_terms)[..3],
        [("done", 100), ("request", 100), ("0", 1)]
    );

    assert_eq!(snap.payload_cache_stats(), (0, 0));
    snap.get_at("app.jsonl", 1).unwrap().unwrap();
    assert_eq!(snap.payload_cache_stats(), (0, 1), "the counter works");
}

#[test]
fn discover_limit() {
    let f = Fixture::new(Some(SCHEMA));
    f.write("app.jsonl", skewed());
    let snap = f.update();
    let s = snap.discover(2).unwrap();
    assert_eq!(pairs(&s.keyword[0].top_values), [("api", 60), ("web", 30)]);
    assert_eq!(s.keyword[0].distinct_terms, 3);
    assert!(snap.discover(1000).is_ok());
    assert!(matches!(snap.discover(1001), Err(EngineError::Other(_))));
}

#[test]
fn discover_default_schema_uses_the_shared_text_field() {
    let f = Fixture::new(None);
    f.write(
        "app.jsonl",
        "{\"a\":\"Red blue\",\"b\":{\"c\":\"red\"}}\n{\"a\":\"green\"}\n{\"n\":1}\n{\"a\":\"--\"}\n",
    );
    let s = f.update().discover(10).unwrap();
    assert_eq!(s.text.len(), 1);
    let all = &s.text[0];
    assert_eq!((all.pointer.as_str(), all.boost), ("*", 1.0));
    assert_eq!((all.distinct_terms, all.docs_with_value), (3, 2));
    assert_eq!(
        pairs(&all.top_terms),
        [("blue", 1), ("green", 1), ("red", 1)]
    );
    assert!(s.keyword.is_empty() && s.integer.is_empty() && s.boolean.is_empty());
}

#[test]
fn discover_empty_collection_and_absent_fields() {
    let f = Fixture::new(Some(SCHEMA));
    let check = |s: FieldSummary, records| {
        assert_eq!(s.records, records);
        assert_eq!(
            (s.keyword[0].distinct_terms, s.keyword[0].docs_with_value),
            (0, 0)
        );
        assert_eq!((s.integer[0].min, s.integer[0].max), (0, 0));
        assert_eq!(
            (s.integer[0].distinct_values, s.integer[0].docs_with_value),
            (0, 0)
        );
        assert_eq!(s.boolean[0].docs_with_value, 0);
        assert_eq!(
            (s.text[0].distinct_terms, s.text[0].docs_with_value),
            (0, 0)
        );
    };
    check(f.update().discover(10).unwrap(), 0);
    f.write("app.jsonl", "{\"other\":1}\n");
    check(f.update().discover(10).unwrap(), 1);
}

#[test]
fn discover_merges_segments_and_ignores_replaced_records() {
    let f = Fixture::new(Some(SCHEMA));
    let record = |service: &str, status: i64, ok: bool| {
        format!(r#"{{"service":"{service}","status":{status},"ok":{ok},"message":"m {service}"}}"#)
            + "\n"
    };
    // `keep.jsonl` and the first `old.jsonl` share a segment, so it keeps deleted documents.
    f.write("keep.jsonl", record("api", 200, true).repeat(50));
    f.write(
        "old.jsonl",
        record("api", 1, false) + &record("gone", 999, false),
    );
    f.update();
    f.write(
        "old.jsonl",
        record("web", 300, true) + &record("api", 200, true),
    );
    // Stop before the post-commit merge, which would purge the deleted documents.
    set_thread_failpoint(Some("error@after_commit".into()));
    let stopped = f.coll.update(&f.root, &UpdateOptions::default());
    set_thread_failpoint(None);
    assert!(stopped.is_err());
    let snap = f.coll.snapshot().unwrap();
    let searcher = snap.searcher();
    assert!(searcher.segment_readers().iter().any(|s| s.has_deletes()));
    let before = snap.discover(10).unwrap();

    assert_eq!(before.records, 52);
    let service = &before.keyword[0];
    assert_eq!(pairs(&service.top_values), [("api", 51), ("web", 1)]);
    assert_eq!((service.distinct_terms, service.docs_with_value), (2, 52));
    let status = &before.integer[0];
    assert_eq!(
        (status.min, status.max, status.distinct_values),
        (200, 300, 2)
    );
    assert_eq!(status.docs_with_value, 52);
    let ok = &before.boolean[0];
    assert_eq!(
        (ok.true_docs, ok.false_docs, ok.docs_with_value),
        (52, 0, 52)
    );
    assert_eq!(
        pairs(&before.text[0].top_terms),
        [("m", 52), ("api", 51), ("web", 1)]
    );

    // The old generation's line 1 is still in the segment; only the new one is live.
    let line = text(snap.get_at("old.jsonl", 1).unwrap()).unwrap();
    assert!(line.contains("web"), "{line}");

    drop(snap);
    f.coll.compact().unwrap();
    let after = f.coll.snapshot().unwrap().discover(10).unwrap();
    assert_eq!(after, before, "compaction changes no statistic");
}

#[test]
fn get_at_resolves_physical_lines() {
    let f = Fixture::new(Some(SCHEMA));
    let (a, b, c) = (r#"{"status":1}"#, r#"{ "status" : 2 }"#, r#"{"status":3}"#);
    // Line 2 is blank, line 4 invalid, the last line has no newline.
    f.write("app.jsonl", format!("{a}\n\n{b}\r\nnot json\n{c}"));
    f.write("other.jsonl", "{\"status\":9}\n");
    let snap = f.update();
    let at = |line| text(snap.get_at("app.jsonl", line).unwrap());
    assert_eq!(at(1).as_deref(), Some(a));
    assert_eq!(at(2), None);
    assert_eq!(at(3).as_deref(), Some(b));
    assert_eq!(at(4), None);
    assert_eq!(at(5).as_deref(), Some(c));
    for line in [0, 6, u64::MAX] {
        assert_eq!(at(line), None);
    }
    assert_eq!(snap.get_at("nope.jsonl", 1).unwrap(), None);
}

#[test]
fn get_at_follows_replacement_and_removal() {
    let f = Fixture::new(Some(SCHEMA));
    f.write("keep.jsonl", "{\"status\":0}\n");
    f.write("app.jsonl", "{\"status\":1}\n{\"status\":2}\n");
    let old = f.update();
    let old_id = old.records_in_range("app.jsonl", 1, 1).unwrap()[0]
        .id
        .clone();
    assert!(old.hit_by_id(&old_id).unwrap().is_some());

    f.write("app.jsonl", "{\"status\":100}\n");
    let new = f.update();
    assert_eq!(
        text(new.get_at("app.jsonl", 1).unwrap()).as_deref(),
        Some("{\"status\":100}")
    );
    assert_eq!(new.get_at("app.jsonl", 2).unwrap(), None);
    assert_eq!(new.hit_by_id(&old_id).unwrap(), None);

    // Records come from the snapshot, not from the source file.
    fs::remove_file(f.root.join("app.jsonl")).unwrap();
    assert!(new.get_at("app.jsonl", 1).unwrap().is_some());
    let last = f.update();
    assert_eq!(last.get_at("app.jsonl", 1).unwrap(), None);
    assert!(
        last.records_in_range("app.jsonl", 1, 10)
            .unwrap()
            .is_empty()
    );
    assert!(last.get_at("keep.jsonl", 1).unwrap().is_some());
}

#[test]
fn records_in_range_is_ordered_and_counts_records() {
    let f = Fixture::new(Some(&format!("mode = \"append-only\"\n{SCHEMA}")));
    let line = |i: u64| format!("{{\"status\":{i}}}\n");
    // Several appends, so the file spans segments; every fifth line is blank.
    let mut content = String::new();
    for batch in 0..4 {
        for i in batch * 25 + 1..=(batch + 1) * 25 {
            content += &if i % 5 == 0 { "\n".into() } else { line(i) };
        }
        f.write("app.jsonl", &content);
        f.update();
    }
    let check = |snap: &Snapshot| {
        let lines = |from, count| -> Vec<u64> {
            let hits = snap.records_in_range("app.jsonl", from, count).unwrap();
            for h in &hits {
                let expected = line(h.line);
                assert_eq!(h.record.as_deref(), Some(expected.trim_end().as_bytes()));
                assert_eq!((h.path.as_str(), h.score), ("app.jsonl", 0.0));
                assert_eq!(snap.hit_by_id(&h.id).unwrap().as_ref(), Some(h));
                assert!(content[h.offset as usize..].starts_with(&expected));
            }
            hits.iter().map(|h| h.line).collect()
        };
        assert_eq!(lines(1, 3), [1, 2, 3]);
        assert_eq!(lines(23, 5), [23, 24, 26, 27, 28]);
        assert_eq!(lines(5, 1), [6]);
        assert_eq!(lines(98, 1000), [98, 99]);
        assert_eq!(lines(1, 1000).len(), 80);
        assert!(lines(1, 0).is_empty() && lines(101, 5).is_empty());
        assert!(snap.records_in_range("nope", 1, 5).unwrap().is_empty());
        assert!(matches!(
            snap.records_in_range("app.jsonl", 1, 1001),
            Err(EngineError::Other(_))
        ));
    };
    check(&f.coll.snapshot().unwrap());
    f.coll.compact().unwrap();
    check(&f.coll.snapshot().unwrap());
}

#[test]
fn files_matching_globs() {
    let f = Fixture::new(None);
    fs::create_dir(f.root.join("sub")).unwrap();
    for name in ["b.jsonl", "a.jsonl", "sub/c.jsonl"] {
        f.write(name, "{}\n");
    }
    let snap = f.update();
    let paths = |glob: &str| -> Vec<String> {
        let files = snap.files_matching(glob).unwrap();
        files.iter().map(|f| f.path.clone()).collect()
    };
    assert_eq!(paths("*.jsonl"), ["a.jsonl", "b.jsonl"]);
    assert_eq!(paths("**/*.jsonl"), ["a.jsonl", "b.jsonl", "sub/c.jsonl"]);
    assert_eq!(paths("?.jsonl"), ["a.jsonl", "b.jsonl"]);
    assert!(paths("x*").is_empty());
    assert!(snap.files_matching("[").is_err());
}
