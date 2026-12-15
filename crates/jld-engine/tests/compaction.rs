//! Compaction (JLD.SPEC.MD §4, §5): forced merges, payload reclamation, interruption, disk
//! exhaustion and pinned readers.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use jld_core::error::ErrorKind;
use jld_core::filter::{parse_filters, validate_filters};
use jld_core::query::parse_query;
use jld_core::schema::Schema;
use jld_engine::{
    Collection, EngineError, Hit, PayloadMode, SearchRequest, Snapshot, UpdateOptions,
};
use tempfile::TempDir;

const SCHEMA: &str = r#"
text = [{ path = "/message", boost = 1.0 }]
keyword = ["/service"]
integer = ["/status"]
"#;

const FILTERS: [&str; 5] = [
    "/service=\"api\"",
    "/service=\"web\"",
    "/status>=500",
    "/status<300",
    "/status=404",
];

struct Env {
    dir: TempDir,
    coll: Collection,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("logs")).unwrap();
        let schema = Schema::from_toml(SCHEMA).unwrap();
        let coll = Collection::create(&dir.path().join("cache"), [7; 16], &schema).unwrap();
        Env { dir, coll }
    }

    /// `a.jsonl` replaced three times. Every update also adds a small file that stays, so
    /// each old payload file and segment holds both live and dead data.
    fn churned() -> Env {
        let env = Env::new();
        for generation in 0..4 {
            env.write("a.jsonl", generation, 3000);
            env.write(&format!("keep-{generation}.jsonl"), 100 + generation, 50);
            env.update();
        }
        env
    }

    fn write(&self, name: &str, seed: u64, lines: u64) {
        let path = self.dir.path().join("logs").join(name);
        fs::write(&path, corpus(seed, lines)).unwrap();
        age(&path, seed);
    }

    fn update(&self) {
        // One thread, so that the records of one update share a segment.
        let opts = UpdateOptions {
            threads: 1,
            ..UpdateOptions::default()
        };
        self.coll
            .update(&self.dir.path().join("logs"), &opts)
            .unwrap();
    }

    fn snapshot(&self) -> Snapshot {
        self.coll.snapshot().unwrap()
    }

    fn sub(&self, name: &str) -> PathBuf {
        self.coll.gen_dir().join(name)
    }

    fn names(&self, sub: &str) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.sub(sub))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    /// Every live record by ID, plus the counts of all filters.
    fn contents(&self) -> Contents {
        contents(&self.coll, &self.snapshot())
    }

    /// Compact in a child process with `JLD_FAILPOINT` set: the variable is process-wide and
    /// `abort@` exits, so neither can be done in this one.
    fn compact_in_child(&self, failpoint: &str) -> (i32, String) {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child_compacts", "--ignored", "--nocapture"])
            .env("JLD_TEST_CACHE", self.dir.path().join("cache"))
            .env("JLD_FAILPOINT", failpoint)
            .output()
            .unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

/// Backdate by an hour plus `n` seconds: trusted by `update`, and different for each `n`.
fn age(path: &Path, n: u64) {
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600 + n);
    let f = fs::File::options().write(true).open(path).unwrap();
    f.set_modified(old).unwrap();
}

/// Poorly compressible records (about 220 bytes) that all contain the word `event`.
fn corpus(seed: u64, lines: u64) -> String {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    (0..lines)
        .map(|i| {
            let words: Vec<String> = (0..8).map(|_| format!("{:016x}", next())).collect();
            format!(
                "{{\"service\":\"{}\",\"status\":{},\"message\":\"event seed{seed} {}\"}}\n",
                if i % 3 == 0 { "api" } else { "web" },
                [200, 404, 500, 503][(i % 4) as usize],
                words.join(" ")
            )
        })
        .collect()
}

fn search(coll: &Collection, snap: &Snapshot, query: Option<&str>, filters: &[&str]) -> Vec<Hit> {
    let query = query.map(|q| parse_query(q).unwrap());
    let filters = parse_filters(filters).unwrap();
    let request = SearchRequest {
        after: None,
        query: query.as_ref(),
        filters: &validate_filters(coll.schema(), &filters).unwrap(),
        k: 100_000,
        payload: PayloadMode::Record,
    };
    snap.search(&request, None).unwrap()
}

fn count(coll: &Collection, snap: &Snapshot, filter: &str) -> u64 {
    let filters = parse_filters([filter]).unwrap();
    snap.count(&validate_filters(coll.schema(), &filters).unwrap())
        .unwrap()
}

type Contents = (BTreeMap<String, Vec<u8>>, Vec<u64>, Vec<Vec<String>>);

/// `(records by ID, counts per filter, matching IDs per filter)`; text and filter-only
/// searches must agree on which records exist.
fn contents(coll: &Collection, snap: &Snapshot) -> Contents {
    let records = |hits: Vec<Hit>| -> BTreeMap<String, Vec<u8>> {
        hits.into_iter()
            .map(|h| (h.id, h.record.unwrap()))
            .collect()
    };
    let by_text = records(search(coll, snap, Some("event"), &[]));
    assert_eq!(by_text, records(search(coll, snap, None, &["/status>0"])));
    assert_eq!(by_text.len() as u64, snap.num_docs());
    let ids = |f: &&str| {
        let hits = search(coll, snap, None, &[*f]);
        hits.into_iter().map(|h| h.id).collect()
    };
    (
        by_text,
        FILTERS.iter().map(|f| count(coll, snap, f)).collect(),
        FILTERS.iter().map(ids).collect(),
    )
}

fn assert_resolves(snap: &Snapshot, records: &BTreeMap<String, Vec<u8>>) {
    for (id, record) in records {
        assert_eq!(snap.get(id).unwrap().as_ref(), Some(record), "{id}");
    }
}

/// Changes a directory's mode, restoring it even if the test fails.
struct ReadOnly(PathBuf);

impl ReadOnly {
    fn new(dir: PathBuf) -> ReadOnly {
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(
            fs::write(dir.join("probe"), b"").is_err(),
            "this test cannot run as root"
        );
        ReadOnly(dir)
    }
}

impl Drop for ReadOnly {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
    }
}

#[test]
fn forced_merge_keeps_order_ids_and_counts_of_tied_records() {
    let env = Env::new();
    for (f, name) in ["a.jsonl", "b.jsonl", "c.jsonl"].into_iter().enumerate() {
        let lines: String = (0..12)
            .map(|i| {
                let (service, status) = (["api", "web"][i % 2], [200, 404, 500][(i + f) % 3]);
                format!(
                    "{{\"service\":\"{service}\",\"status\":{status},\"message\":\"event f{f} n{i}\"}}\n"
                )
            })
            .collect();
        let path = env.dir.path().join("logs").join(name);
        fs::write(&path, lines).unwrap();
        age(&path, 0);
        env.update();
    }
    let before = env.coll.status().unwrap();
    assert_eq!(before.segments, 3);
    assert_eq!((before.deleted_docs, before.deleted_fraction), (0, 0.0));

    let run = |query: Option<&str>, filters: &[&str]| -> Vec<(String, String, u64, f32)> {
        let filters = parse_filters(filters).unwrap();
        let query = query.map(|q| parse_query(q).unwrap());
        let request = SearchRequest {
            after: None,
            query: query.as_ref(),
            filters: &validate_filters(env.coll.schema(), &filters).unwrap(),
            k: 50,
            payload: PayloadMode::None,
        };
        let hits = env.snapshot().search(&request, None).unwrap();
        hits.into_iter()
            .map(|h| (h.id, h.path, h.line, h.score))
            .collect()
    };
    let text = run(Some("event"), &[]);
    let filtered = run(None, &["/status>=404"]);
    assert_eq!((text.len(), filtered.len()), (36, 24));
    assert!(text.iter().all(|h| h.3 == text[0].3), "all scores must tie");
    let expected: Vec<(&str, u64)> = ["a.jsonl", "b.jsonl", "c.jsonl"]
        .into_iter()
        .flat_map(|p| (1..=12).map(move |l| (p, l)))
        .collect();
    let order: Vec<(&str, u64)> = text.iter().map(|h| (h.1.as_str(), h.2)).collect();
    assert_eq!(order, expected);
    let contents = env.contents();

    let report = env.coll.compact().unwrap();
    assert_eq!((report.segments_before, report.segments_after), (3, 1));
    assert_eq!(report.payload_files_rewritten, 0, "nothing was dead");

    assert_eq!(run(Some("event"), &[]), text);
    assert_eq!(run(None, &["/status>=404"]), filtered);
    assert_eq!(env.contents(), contents);
    assert_resolves(&env.snapshot(), &contents.0);
    let after = env.coll.status().unwrap();
    assert_eq!(after.segments, 1);
    assert_eq!(after.live_records, before.live_records);
    assert_eq!(after.snapshot_update_id, before.snapshot_update_id);

    // Nothing left to do.
    let report = env.coll.compact().unwrap();
    assert_eq!((report.segments_before, report.segments_after), (1, 1));
    assert_eq!(report.deleted_docs_purged, 0);
}

#[test]
fn replaced_files_leave_dead_blocks_that_compaction_reclaims() {
    let env = Env::new();
    let mut old_ids = Vec::new();
    for generation in 0..4 {
        if generation > 0 {
            old_ids.extend(
                env.contents()
                    .0
                    .into_keys()
                    .filter(|id| jld_core::id::decode(id).unwrap().path == "a.jsonl"),
            );
        }
        env.write("a.jsonl", generation, 3000);
        env.write(&format!("keep-{generation}.jsonl"), 100 + generation, 50);
        env.update();
    }
    let before = env.coll.status().unwrap();
    let contents = env.contents();
    assert_eq!(old_ids.len(), 9000);
    assert_eq!(before.payload_files, 4);
    // Deletes are purged by the post-update merge as soon as they are committed; the
    // payload blocks of the replaced generations stay until `compact` reclaims them.
    assert_eq!(before.deleted_docs, 0);
    assert_eq!(before.deleted_fraction, 0.0);
    assert!(before.payload_dead_bytes > 0);

    let report = env.coll.compact().unwrap();
    // Deletes were already purged by the post-update merges; `compact` reclaims payload.
    assert_eq!(report.deleted_docs_purged, 0);
    assert_eq!(report.payload_files_rewritten, 3);
    assert!(report.payload_bytes_reclaimed > 0);

    let after = env.coll.status().unwrap();
    assert_eq!((after.deleted_docs, after.deleted_fraction), (0, 0.0));
    assert_eq!(after.payload_dead_bytes, 0);
    assert_eq!(after.payload_live_bytes, before.payload_live_bytes);
    assert_eq!(after.payload_files, 4);
    let freed = before.disk.payload_bytes - after.disk.payload_bytes;
    assert_eq!(report.payload_bytes_reclaimed, freed);
    // Everything but the three 2-byte pointer files.
    assert_eq!(freed, before.payload_dead_bytes - 6);

    let snap = env.snapshot();
    assert_eq!(env.contents(), contents);
    assert_resolves(&snap, &contents.0);
    for id in &old_ids {
        assert_eq!(snap.get(id).unwrap(), None);
    }

    // Updates and further compactions build on compacted files.
    env.write("a.jsonl", 9, 3000);
    fs::remove_file(env.dir.path().join("logs/keep-1.jsonl")).unwrap();
    env.update();
    assert!(
        !env.names("payload")
            .iter()
            .any(|n| n.starts_with("p-000000000002")),
        "an update must drop compacted generations of unreferenced files too: {:?}",
        env.names("payload")
    );
    let contents = env.contents();
    assert_eq!(contents.0.len(), 3150);
    env.coll.compact().unwrap();
    assert_eq!(env.contents(), contents);
    assert_eq!(env.coll.status().unwrap().payload_dead_bytes, 0);
}

#[test]
fn strays_of_an_interrupted_compaction_are_ignored_then_removed() {
    let env = Env::churned();
    let contents = env.contents();
    let stray_segment = format!("{}.store", "ab".repeat(16));
    let payload_strays = [
        "p-000000000001.dat.tmp",
        "p-000000000001.current.tmp",
        "p-000000000001.7.dat",
        "p-000000000001.7.idx",
    ];
    for name in payload_strays {
        fs::write(env.sub("payload").join(name), b"garbage").unwrap();
    }
    fs::write(env.sub("manifests").join("m-000000000999.json"), b"{}").unwrap();
    fs::write(env.sub("index").join(".tmpAbC123"), b"garbage").unwrap();
    // Not tracked by Tantivy, so never removed; it must not get in the way either.
    fs::write(env.sub("index").join(&stray_segment), b"garbage").unwrap();

    assert_eq!(env.contents(), contents);
    assert_resolves(&env.snapshot(), &contents.0);

    env.coll.compact().unwrap();
    let names = env.names("payload");
    assert!(
        payload_strays.iter().all(|s| !names.iter().any(|n| n == s)),
        "{names:?}"
    );
    assert!(!env.names("index").contains(&".tmpAbC123".into()));
    assert_eq!(
        env.names("manifests"),
        ["m-000000000003.json", "m-000000000004.json"]
    );
    assert_eq!(env.contents(), contents);
    env.coll.compact().unwrap();
    assert_eq!(env.contents(), contents);
}

/// Not a test by itself: see [`Env::compact_in_child`].
#[test]
#[ignore = "run as a child process by other tests"]
fn child_compacts() {
    let Some(cache) = std::env::var_os("JLD_TEST_CACHE") else {
        return;
    };
    let coll = Collection::open(Path::new(&cache), [7; 16]).unwrap();
    if let Err(e) = coll.compact() {
        eprintln!("{e}");
        std::process::exit(4);
    }
}

#[test]
fn failure_or_kill_before_the_payload_switch_is_recoverable() {
    for (failpoint, code, message) in [
        ("error@payload_switch", 4, "injected failure"),
        ("abort@payload_switch", 99, "failpoint abort"),
    ] {
        let env = Env::churned();
        let contents = env.contents();
        let (status, stderr) = env.compact_in_child(failpoint);
        assert_eq!(status, code, "{stderr}");
        assert!(stderr.contains(message), "{stderr}");

        // The merge was published, the payload was not.
        let status = env.coll.status().unwrap();
        assert_eq!((status.segments, status.deleted_docs), (1, 0));
        assert!(status.payload_dead_bytes > 0);
        let staged = env
            .names("payload")
            .contains(&"p-000000000001.1.dat".into());
        assert_eq!(staged, code == 99, "only a kill leaves the staged pair");
        assert_eq!(env.contents(), contents);
        assert_resolves(&env.snapshot(), &contents.0);

        let report = env.coll.compact().unwrap();
        assert_eq!(report.payload_files_rewritten, 3);
        assert_eq!(env.coll.status().unwrap().payload_dead_bytes, 0);
        assert_eq!(env.contents(), contents);
        assert_resolves(&env.snapshot(), &contents.0);
    }
}

#[test]
fn unwritable_payload_directory_fails_cleanly() {
    let env = Env::churned();
    let contents = env.contents();
    {
        let _ro = ReadOnly::new(env.sub("payload"));
        let e = env.coll.compact().unwrap_err();
        assert!(matches!(e, EngineError::Io(_)), "{e:?}");
        assert_eq!(env.contents(), contents);
        assert_resolves(&env.snapshot(), &contents.0);
    }
    env.coll.compact().unwrap();
    assert_eq!(env.coll.status().unwrap().payload_dead_bytes, 0);
    assert_eq!(env.contents(), contents);
}

#[test]
fn unwritable_index_directory_keeps_the_old_segments() {
    let env = Env::churned();
    let contents = env.contents();
    let before = env.coll.status().unwrap();
    assert!(before.segments > 1);
    {
        let _ro = ReadOnly::new(env.sub("index"));
        let e = env.coll.compact().unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Io, "{e:?}");
        let after = env.coll.status().unwrap();
        assert_eq!(after, before);
        assert_eq!(env.contents(), contents);
        assert_resolves(&env.snapshot(), &contents.0);
    }
    env.coll.compact().unwrap();
    assert_eq!(env.coll.status().unwrap().segments, 1);
    assert_eq!(env.contents(), contents);
}

#[test]
fn pinned_readers_survive_compaction() {
    let env = Env::churned();
    let expected = env.contents();
    // One snapshot of this commit, and one of the commit before an update whose deletions
    // the compaction makes final. Neither has fetched any payload yet.
    let older = env.snapshot();
    env.write("a.jsonl", 50, 3000);
    env.update();
    let same = env.snapshot();
    let current = env.contents();

    let report = env.coll.compact().unwrap();
    assert!(report.payload_files_rewritten > 0);
    assert!(!env.names("payload").contains(&"p-000000000001.dat".into()));

    assert_resolves(&same, &current.0);
    assert_eq!(contents(&env.coll, &same), current);
    assert_resolves(&older, &expected.0);
    assert_eq!(contents(&env.coll, &older), expected);
}

#[test]
fn readers_opening_during_compaction_always_see_the_snapshot() {
    let env = Env::churned();
    let expected = env.contents().0;
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        let readers: Vec<_> = (0..3)
            .map(|_| {
                s.spawn(|| {
                    while !done.load(std::sync::atomic::Ordering::Relaxed) {
                        let snap = env.snapshot();
                        assert_eq!(snap.num_docs(), expected.len() as u64);
                        for (id, record) in expected.iter().step_by(97) {
                            assert_eq!(snap.get(id).unwrap().as_ref(), Some(record));
                        }
                    }
                })
            })
            .collect();
        let result = env.coll.compact();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        for r in readers {
            r.join().unwrap();
        }
        assert_eq!(result.unwrap().payload_files_rewritten, 3);
    });
}

#[test]
fn compaction_takes_the_writer_lock_and_accepts_an_empty_collection() {
    let env = Env::new();
    env.coll.compact().unwrap();
    assert_eq!(env.coll.status().unwrap().deleted_fraction, 0.0);

    env.write("a.jsonl", 1, 10);
    env.update();
    fs::remove_file(env.dir.path().join("logs/a.jsonl")).unwrap();
    env.update();
    env.coll.compact().unwrap();
    assert_eq!(env.snapshot().num_docs(), 0);

    let lock = fs::File::create(env.coll.dir().join("writer.lock")).unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    assert!(matches!(env.coll.compact(), Err(EngineError::Locked)));
}
