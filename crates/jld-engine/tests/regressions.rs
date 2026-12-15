//! Regression tests for bugs found by review after the parallel-ingestion and compaction
//! work (kept separate from `workflow.rs` so each has a focused fixture).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jld_core::query::parse_query;
use jld_engine::{Collection, PayloadMode, Registry, SearchRequest, UpdateOptions};

fn fresh(tag: &str) -> (tempfile::TempDir, PathBuf) {
    let td = tempfile::Builder::new()
        .prefix(&format!("jld-reg-{tag}-"))
        .tempdir()
        .unwrap();
    let root = td.path().join("logs");
    fs::create_dir_all(&root).unwrap();
    (td, root)
}

fn setup(tag: &str, schema_toml: &str) -> (tempfile::TempDir, PathBuf, Collection) {
    let (td, root) = fresh(tag);
    let reg = Registry::with_dirs(td.path().join("config"), td.path().join("cache"));
    let schema = jld_core::schema::Schema::from_toml(schema_toml).unwrap();
    reg.add("c", &root, Some(&schema)).unwrap();
    let coll = reg.open("c").unwrap();
    (td, root, coll)
}

const SCHEMA: &str = r#"
include = ["**/*.jsonl"]
mode = "mutable"
text = [{ path = "/message", boost = 1.0 }]
keyword = ["/service"]
integer = ["/status"]
boolean = []
"#;

fn line(i: usize) -> String {
    format!(
        r#"{{"service":"svc{}","status":{},"message":"line {i} of the log with some words to make it a reasonable length"}}"#,
        i % 7,
        200 + (i % 5) * 100
    )
}

/// Backdate a file's mtime (nanosecond precision) so `update` trusts its stat.
fn age(path: &Path) {
    let old = std::time::SystemTime::now() - Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(old))
        .unwrap();
}

/// A file that grows *while* it is being indexed must not yield duplicates: the whole
/// update restarts from a clean writer, and the restart is reported.
#[test]
fn file_changing_during_index_restarts_without_duplicates() {
    let (_td, root, coll) = setup("unstable", SCHEMA);
    let path = root.join("big.jsonl");
    {
        let mut f = std::io::BufWriter::new(fs::File::create(&path).unwrap());
        for i in 0..600_000 {
            writeln!(f, "{}", line(i)).unwrap();
        }
    }
    let root2 = root.clone();
    let handle = std::thread::spawn(move || {
        // Append in small doses spread over the first moments of the update so at least
        // one lands while the indexer is mid-file whatever the machine's speed, then stop
        // touching the file so the restarted update can finish.
        let mut i = 600_000;
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(30));
            let mut f = fs::OpenOptions::new()
                .append(true)
                .open(root2.join("big.jsonl"))
                .unwrap();
            for _ in 0..80 {
                writeln!(f, "{}", line(i)).unwrap();
                i += 1;
            }
        }
        i
    });
    let rep = coll.update(&root, &UpdateOptions::default()).unwrap();
    let total = handle.join().unwrap() as u64;
    assert!(rep.committed);
    assert!(
        rep.restarts >= 1,
        "the unstable read must have restarted the update: {rep:?}"
    );
    let snap = coll.snapshot().unwrap();
    assert_eq!(
        snap.count(&[]).unwrap(),
        total,
        "no duplicates, nothing missing"
    );
    let q = parse_query("line").unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&q),
                filters: &[],
                k: 1_000_000,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    assert_eq!(hits.len() as u64, total);
    // Every record has a unique (path, offset).
    let mut offs: Vec<u64> = hits.iter().map(|h| h.offset).collect();
    offs.sort_unstable();
    offs.dedup();
    assert_eq!(offs.len() as u64, total);
}

/// Sources that never stop changing fail the update after three attempts with the previous
/// snapshot intact (nothing is committed).
#[test]
fn perpetually_changing_source_fails_without_committing() {
    let (td, root, coll) = setup("perpetual", SCHEMA);
    // First, a stable update so there is a previous snapshot.
    fs::write(root.join("a.jsonl"), format!("{}\n", line(0))).unwrap();
    coll.update(&root, &UpdateOptions::default()).unwrap();
    let before = coll.snapshot().unwrap().count(&[]).unwrap();

    // Now a file that is rewritten (same size, new inode+mtime) continuously.
    let path = root.join("b.jsonl");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let p2 = path.clone();
    {
        let mut f = std::io::BufWriter::new(fs::File::create(&path).unwrap());
        for i in 0..300_000 {
            writeln!(f, "{}", line(i)).unwrap();
        }
    }
    let handle = std::thread::spawn(move || {
        let mut n = 300_000;
        while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
            // Rewrite via rename so the inode changes: a change the stat check cannot miss.
            let tmp = p2.with_extension("tmp");
            {
                let mut f = std::io::BufWriter::new(fs::File::create(&tmp).unwrap());
                for i in 0..300_000 {
                    writeln!(f, "{}", line(i + n)).unwrap();
                }
            }
            fs::rename(&tmp, &p2).unwrap();
            n += 1;
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    let res = coll.update(&root, &UpdateOptions::default());
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    handle.join().unwrap();
    match res {
        Err(jld_engine::EngineError::Traversal(msg)) => {
            assert!(msg.contains("kept changing"), "{msg}")
        }
        Err(e) => panic!("expected Traversal, got {e:?}"),
        Ok(r) => panic!("update must not succeed against a perpetually changing source: {r:?}"),
    }
    let _ = td;
    let snap = coll.snapshot().unwrap();
    assert_eq!(snap.count(&[]).unwrap(), before, "previous snapshot intact");
    // The writer lock is released: a normal update now succeeds and sees the final content.
    let rep = coll.update(&root, &UpdateOptions::default()).unwrap();
    assert_eq!(rep.records_live, before + 300_000);
    assert_eq!(
        coll.snapshot().unwrap().count(&[]).unwrap(),
        before + 300_000
    );
}

/// In mutable mode the stored digest must cover the *whole* file, oversized lines
/// included; otherwise `--verify` (and any untrusted-stat update) would re-index the file
/// on every run.
#[test]
fn mutable_digest_covers_oversized_lines() {
    let (_td, root, coll) = setup("oversized", SCHEMA);
    let opts = UpdateOptions {
        max_line_bytes: 120,
        ..UpdateOptions::default()
    };
    fs::write(
        root.join("a.jsonl"),
        format!("{}\n{}\n{}\n", line(0), "x".repeat(5_000), line(1)),
    )
    .unwrap();
    age(&root.join("a.jsonl"));
    let rep = coll.update(&root, &opts).unwrap();
    assert_eq!(rep.skipped_lines, 1);
    assert_eq!(rep.records_live, 2);

    // Same content, untrusted stat (racy mtime): the hash path must recognise it.
    let now = std::time::SystemTime::now();
    fs::File::options()
        .write(true)
        .open(root.join("a.jsonl"))
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(now))
        .unwrap();
    let rep = coll.update(&root, &opts).unwrap();
    assert_eq!(
        rep.files_rehashed, 1,
        "digest must match the whole-file hash: {rep:?}"
    );
    assert_eq!(rep.files_replaced, 0);

    // --verify must agree as well.
    let rep = coll
        .update(
            &root,
            &UpdateOptions {
                verify: true,
                ..opts.clone()
            },
        )
        .unwrap();
    assert_eq!(rep.verified_files, 1);
    assert_eq!(rep.repaired_files, 0, "{rep:?}");
    assert_eq!(rep.records_indexed, 0);
}
