//! The parallel ingestion pipeline must be indistinguishable from a serial loop.
//!
//! The pipeline is tuned through process-wide environment variables, so every test holds
//! [`Env`] (a global lock that also restores the environment).

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::Duration;

use jld_core::filter::{parse_filters, validate_filters};
use jld_core::query::parse_query;
use jld_core::schema::Schema;
use jld_engine::manifest::{Manifest, VERIFY_CHUNK_BYTES};
use jld_engine::{
    Collection, EngineError, Hit, PayloadMode, SearchRequest, UpdateOptions, UpdateReport,
};

const THREADS: &str = "JLD_PARSE_THREADS";
const QUEUE: &str = "JLD_PARSE_QUEUE_BYTES";
const MAX_LINE: usize = 4096;
const CHUNK: usize = 1 << 20;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct Env(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Env {
    fn lock() -> Env {
        Env(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn set(&self, name: &str, value: impl ToString) {
        // SAFETY: every test in this binary holds ENV_LOCK, and the engine only reads the
        // environment through `std::env`.
        unsafe { std::env::set_var(name, value.to_string()) }
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // SAFETY: as in `set`; the lock is still held here.
        unsafe {
            std::env::remove_var(THREADS);
            std::env::remove_var(QUEUE);
        }
    }
}

fn schema(mode: &str) -> Schema {
    Schema::from_toml(&format!(
        r#"
include = ["**/*.jsonl"]
mode = "{mode}"
text = [{{ path = "/message", boost = 2.0 }}, {{ path = "/tags", boost = 1.0 }}]
keyword = ["/service"]
integer = ["/n"]
"#
    ))
    .unwrap()
}

/// All collections share one UUID (in separate caches) so that record ids are comparable.
fn collection(base: &Path, name: &str, mode: &str) -> Collection {
    Collection::create(&base.join(name), [7; 16], &schema(mode)).unwrap()
}

fn source_dir(base: &Path) -> PathBuf {
    let root = base.join("logs");
    fs::create_dir_all(&root).unwrap();
    root
}

fn record(n: usize, filler: usize) -> String {
    format!(
        r#"{{"n":{n},"service":"s{}","message":"common event","pad":"{}"}}"#,
        n % 3,
        "x".repeat(filler)
    )
}

/// Append records until exactly `target` bytes, where the last record has `é` straddling
/// the byte offset `target`, then finish that record.
fn straddle(out: &mut String, target: usize, n: &mut usize) {
    while out.len() + 1500 < target {
        // Uneven line lengths give batches uneven parse times.
        let _ = writeln!(out, "{}", record(*n, *n * 37 % 700));
        *n += 1;
    }
    let _ = write!(out, r#"{{"n":{n},"service":"split","message":"common "#);
    *n += 1;
    let pad = target - 1 - out.len();
    out.push_str(&"y".repeat(pad % 100));
    for _ in 0..pad / 100 {
        out.push(' ');
        out.push_str(&"y".repeat(99));
    }
    assert_eq!(out.len(), target - 1);
    out.push('é');
    out.push_str("\"}\n");
}

/// About 5 MiB containing every framing and record oddity, several times over.
fn odd_file() -> String {
    let mut s = String::new();
    let mut n = 0;
    for i in 1..=5 {
        for _ in 0..40 {
            let _ = write!(s, "{}\r\n\n\r\n", record(n, 10)); // CRLF, then two blank lines
            n += 1;
        }
        s.push_str("{not json\n");
        let _ = writeln!(s, "{}", record(n, MAX_LINE)); // oversized
        s.push_str("{\"n\":1,\"n\":2,\"service\":\"dup\",\"message\":\"common duplicate\"}\n");
        s.push_str("{\"n\":[3,[4,5]],\"service\":[\"a\",[\"b\"]],\"message\":\"common\",\"tags\":[\"x\",[\"y\",\"z\"]]}\n");
        s.push_str("{\"n\":\"text\",\"service\":\"bad\",\"message\":\"common\"}\n"); // field error
        // Thousands of short lines: batches cut by line count rather than size.
        for _ in 0..2500 {
            let _ = writeln!(s, r#"{{"n":{n},"message":"common"}}"#);
            n += 1;
        }
        straddle(&mut s, i * CHUNK, &mut n);
    }
    s.push_str(r#"{"n":99,"service":"last","message":"common end"}"#); // no LF
    s
}

type Row = (String, u64, u64, String, u32);

fn rows(hits: &[Hit]) -> Vec<Row> {
    hits.iter()
        .map(|h| {
            (
                h.path.clone(),
                h.line,
                h.offset,
                h.id.clone(),
                h.score.to_bits(),
            )
        })
        .collect()
}

fn search(coll: &Collection, text: Option<&str>, filters: &[&str], k: usize) -> Vec<Hit> {
    let query = text.map(|t| parse_query(t).unwrap());
    let parsed = parse_filters(filters).unwrap();
    let typed = validate_filters(coll.schema(), &parsed).unwrap();
    let req = SearchRequest {
        after: None,
        query: query.as_ref(),
        filters: &typed,
        k,
        payload: PayloadMode::Record,
    };
    coll.snapshot().unwrap().search(&req, None).unwrap()
}

fn manifest(coll: &Collection) -> Manifest {
    let mut m = coll.snapshot().unwrap().manifest().clone();
    m.created_unix_ms = 0;
    m
}

fn tmp_files(coll: &Collection) -> Vec<PathBuf> {
    fs::read_dir(coll.gen_dir().join("payload"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "tmp"))
        .collect()
}

/// `(line, offset)` of every physical line, computed without the engine.
fn coordinates(content: &[u8]) -> Vec<(u64, u64)> {
    let mut offset = 0;
    content
        .split_inclusive(|b| *b == b'\n')
        .zip(1u64..)
        .map(|(line, no)| {
            let at = offset;
            offset += line.len() as u64;
            (no, at)
        })
        .collect()
}

#[test]
fn results_do_not_depend_on_the_number_of_workers() {
    let env = Env::lock();
    let base = tempfile::tempdir().unwrap();
    let root = source_dir(base.path());
    let odd = odd_file();
    assert!(odd.len() > 5 * CHUNK);
    for i in 1..=5 {
        assert!(
            !odd.is_char_boundary(i * CHUNK),
            "é must straddle chunk {i}"
        );
    }
    fs::write(root.join("a.jsonl"), &odd).unwrap();
    fs::write(root.join("b.jsonl"), record(1, 5)).unwrap(); // below one batch
    fs::write(root.join("c.jsonl"), "").unwrap();
    fs::write(root.join("d.jsonl"), &odd[..odd.len() / 2]).unwrap(); // cut mid-line

    struct Run {
        report: UpdateReport,
        manifest: Manifest,
        count: u64,
        text: Vec<Row>,
        filter: Vec<Row>,
    }
    let runs: Vec<Run> = [1, 3, 8]
        .into_iter()
        .map(|threads| {
            env.set(THREADS, threads);
            let coll = collection(base.path(), &format!("w{threads}"), "mutable");
            let opts = UpdateOptions {
                max_line_bytes: MAX_LINE,
                ..UpdateOptions::default()
            };
            let report = coll.update(&root, &opts).unwrap();
            let text = search(&coll, Some("common"), &[], 5_000);
            let filter = search(&coll, None, &["/n>=0"], 5_000);
            // Coordinates and payloads agree with the source itself.
            let coords = coordinates(odd.as_bytes());
            for h in text.iter().chain(&filter).filter(|h| h.path == "a.jsonl") {
                assert_eq!(coords[h.line as usize - 1], (h.line, h.offset));
                let rec = h.record.as_deref().unwrap();
                assert_eq!(rec, &odd.as_bytes()[h.offset as usize..][..rec.len()]);
            }
            Run {
                report,
                manifest: manifest(&coll),
                count: coll.snapshot().unwrap().count(&[]).unwrap(),
                text: rows(&text),
                filter: rows(&filter),
            }
        })
        .collect();

    let first = &runs[0];
    let a = &first.manifest.files[0];
    assert_eq!(a.lines, coordinates(odd.as_bytes()).len() as u64);
    assert_eq!(a.committed_bytes, odd.len() as u64);
    assert_eq!(a.blank_lines, 5 * 80);
    assert_eq!(a.record_errors["oversized_line"], 5);
    assert!(a.skipped_lines >= 10, "invalid and oversized lines");
    assert!(!a.field_errors.is_empty());
    assert_eq!(a.lines, a.live_records + a.skipped_lines + a.blank_lines);
    assert_eq!(first.count, first.report.records_live);
    assert_eq!((first.text.len(), first.filter.len()), (5_000, 5_000));
    let at: Vec<_> = first
        .report
        .error_reports
        .iter()
        .map(|e| (e.path.clone(), e.line))
        .collect();
    assert!(at.len() > 10 && at.is_sorted(), "{at:?}");

    for run in &runs[1..] {
        assert_eq!(run.count, first.count);
        assert!(run.text == first.text, "text hits differ");
        assert!(run.filter == first.filter, "filter-only hits differ");
        assert_eq!(run.manifest, first.manifest);
        assert_eq!(run.report.record_errors, first.report.record_errors);
        assert_eq!(run.report.field_errors, first.report.field_errors);
        assert_eq!(run.report.skipped_lines, first.report.skipped_lines);
        assert_eq!(run.report.error_reports, first.report.error_reports);
        assert_eq!(run.report.bytes_read, first.report.bytes_read);
    }
}

#[test]
fn strict_mode_reports_the_first_error_and_keeps_the_previous_snapshot() {
    let env = Env::lock();
    let base = tempfile::tempdir().unwrap();
    let root = source_dir(base.path());
    let coll = collection(base.path(), "strict", "mutable");
    fs::write(root.join("a.jsonl"), format!("{}\n", record(0, 5))).unwrap();
    let strict = UpdateOptions {
        strict: true,
        ..UpdateOptions::default()
    };
    coll.update(&root, &strict).unwrap();
    let before = manifest(&coll);

    // Every line from 7,001 on is invalid: many batches fail, whichever worker is first.
    let mut bad = String::new();
    for n in 0..30_000 {
        let line = if n < 7_000 {
            record(n, 200)
        } else {
            format!("{{bad {n}")
        };
        let _ = writeln!(bad, "{line}");
    }
    fs::write(root.join("b.jsonl"), bad).unwrap();
    for threads in [1, 3, 8] {
        env.set(THREADS, threads);
        match coll.update(&root, &strict) {
            Err(EngineError::Strict(msg)) => {
                assert!(msg.starts_with("b.jsonl:7001: "), "{msg}")
            }
            other => panic!("expected a strict error, got {other:?}"),
        }
        assert_eq!(tmp_files(&coll), Vec::<PathBuf>::new());
        assert_eq!(manifest(&coll), before);
        assert_eq!(coll.snapshot().unwrap().count(&[]).unwrap(), 1);
    }

    // The collection is still writable, and the same input is accepted without --strict.
    let rep = coll.update(&root, &UpdateOptions::default()).unwrap();
    assert_eq!((rep.records_live, rep.skipped_lines), (7_001, 23_000));
}

#[test]
fn append_only_resumes_after_a_partial_tail() {
    let _env = Env::lock();
    let base = tempfile::tempdir().unwrap();
    let root = source_dir(base.path());
    let coll = collection(base.path(), "append", "append-only");
    let path = root.join("app.jsonl");
    let append = |s: &str| {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(s.as_bytes()).unwrap();
    };
    let opts = UpdateOptions::default();
    let mut n = 0;
    let mut lines = |count: usize| {
        let mut s = String::new();
        for _ in 0..count {
            let eol = ["\n", "\r\n", "\n\n"][n % 3];
            let _ = write!(s, "{}{eol}", record(n, 300));
            n += 1;
        }
        s
    };
    let check = |pending: usize, live: u64| {
        let content = fs::read(&path).unwrap();
        let committed = &content[..content.len() - pending];
        let st = coll.status().unwrap();
        assert_eq!(st.pending_tail_bytes, pending as u64);
        assert_eq!(st.pending_tail_files, (pending > 0) as u64);
        assert_eq!(st.live_records, live);
        let m = manifest(&coll);
        assert_eq!(m.files[0].committed_bytes, committed.len() as u64);
        assert_eq!(m.files[0].lines, coordinates(committed).len() as u64);
        let digests: Vec<String> = committed
            .chunks(VERIFY_CHUNK_BYTES as usize)
            .map(|c| blake3::hash(c).to_hex().to_string())
            .collect();
        assert_eq!(m.files[0].append.as_ref().unwrap().chunk_digests, digests);
    };

    let tail = r#"{"n":-1,"service":"tail","message":"partial"#;
    append(&lines(12_000));
    append(tail);
    coll.update(&root, &opts).unwrap();
    check(tail.len(), 12_000);

    // The tail grows but is still incomplete: nothing is committed, nothing is forgotten.
    append(" tail");
    let rep = coll.update(&root, &opts).unwrap();
    assert_eq!((rep.files_appended, rep.records_indexed), (1, 0));
    check(tail.len() + 5, 12_000);

    // Completed, followed by several more batches.
    append("\"}\n");
    append(&lines(12_000));
    let rep = coll.update(&root, &opts).unwrap();
    assert_eq!((rep.files_appended, rep.records_indexed), (1, 12_001));
    check(0, 24_001);

    let hits = search(&coll, Some("tail"), &[], 10);
    assert_eq!(hits.len(), 1);
    let content = fs::read(&path).unwrap();
    let coords = coordinates(&content);
    assert_eq!(coords[hits[0].line as usize - 1].1, hits[0].offset);
    assert_eq!(
        hits[0].record.as_deref(),
        Some(format!("{tail} tail\"}}").as_bytes())
    );

    let verify = UpdateOptions {
        verify: true,
        ..UpdateOptions::default()
    };
    let rep = coll.update(&root, &verify).unwrap();
    assert_eq!((rep.verified_files, rep.repaired_files), (1, 0));
    assert_eq!(rep.records_indexed, 0);
}

#[test]
fn a_small_input_queue_blocks_the_reader_without_deadlock() {
    let env = Env::lock();
    env.set(QUEUE, CHUNK);
    let base = tempfile::tempdir().unwrap();
    let root = source_dir(base.path());
    let coll = collection(base.path(), "queue", "mutable");
    let mut s = String::new();
    let mut n = 0u64;
    while s.len() < 20 * CHUNK {
        // One line is larger than the whole queue.
        let filler = if n == 5_000 { 3 * CHUNK } else { 900 };
        let _ = writeln!(s, "{}", record(n as usize, filler));
        n += 1;
    }
    fs::write(root.join("big.jsonl"), s).unwrap();

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(coll.update(&root, &UpdateOptions::default()));
    });
    let rep = rx
        .recv_timeout(Duration::from_secs(120))
        .expect("the update deadlocked")
        .unwrap();
    assert_eq!((rep.records_live, rep.skipped_lines), (n, 0));
}
