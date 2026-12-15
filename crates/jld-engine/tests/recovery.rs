//! Recovery and snapshot isolation fixtures from JLD.SPEC.MD §5.
use std::fs;
use std::path::PathBuf;
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use jld_core::query::parse_query;
use jld_core::schema::Schema;
use jld_engine::{
    Collection, EngineError, Hit, PayloadMode, SearchRequest, Snapshot, UpdateOptions,
};

const FIRST: &str = r#"{"message":"shared first"}"#;
const SECOND: &str = r#"{"message":"shared second"}"#;
const LATEST: &str = r#"{"message":"shared latest"}"#;

fn fixture() -> (tempfile::TempDir, PathBuf, Collection) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("logs");
    fs::create_dir(&root).unwrap();
    // Include rotated logs explicitly. The default glob ends at .jsonl.
    let schema = Schema::from_toml(r#"include = ["**/*.jsonl*"]"#).unwrap();
    let coll = Collection::create(&dir.path().join("cache"), [1; 16], &schema).unwrap();
    (dir, root, coll)
}

fn search(snap: &Snapshot, term: &str) -> Vec<Hit> {
    let q = parse_query(term).unwrap();
    snap.search(
        &SearchRequest {
            after: None,
            query: Some(&q),
            filters: &[],
            k: 10,
            payload: PayloadMode::None,
        },
        None,
    )
    .unwrap()
}

fn check_original(coll: &Collection, id: &str) {
    let snap = coll.snapshot().unwrap();
    assert_eq!(snap.manifest().update_id, 1);
    assert_eq!(snap.count(&[]).unwrap(), 1);
    assert_eq!(snap.get(id).unwrap().unwrap(), FIRST.as_bytes());
}

#[cfg(unix)]
#[test]
fn incomplete_traversal_preserves_indexed_subdirectory() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, root, coll) = fixture();
    let sub = root.join("nested");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("app.jsonl"), FIRST).unwrap();
    let opts = UpdateOptions::default();
    coll.update(&root, &opts).unwrap();
    let id = &search(&coll.snapshot().unwrap(), "first")[0].id;

    fs::set_permissions(&sub, fs::Permissions::from_mode(0o000)).unwrap();
    // Privileged processes may still be able to traverse mode 000.
    let denied = fs::read_dir(&sub).is_err();
    let result = coll.update(&root, &opts);
    fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
    if denied {
        assert!(
            matches!(result, Err(EngineError::Traversal(_))),
            "{result:?}"
        );
        check_original(&coll, id);
    } else {
        eprintln!("mode 000 did not deny traversal under this account");
        result.unwrap();
    }
    assert_eq!(coll.update(&root, &opts).unwrap().records_live, 1);
}

#[test]
fn root_replaced_by_plain_file() {
    let (dir, root, coll) = fixture();
    fs::write(root.join("app.jsonl"), FIRST).unwrap();
    let opts = UpdateOptions::default();
    coll.update(&root, &opts).unwrap();
    let id = &search(&coll.snapshot().unwrap(), "first")[0].id;
    fs::rename(&root, dir.path().join("moved")).unwrap();
    fs::write(&root, "unavailable").unwrap();
    assert!(matches!(
        coll.update(&root, &opts),
        Err(EngineError::Traversal(_))
    ));
    check_original(&coll, id);
}

#[test]
fn rotation_keeps_both_paths_and_retires_old_ids() {
    let (_dir, root, coll) = fixture();
    let app = root.join("app.jsonl");
    let opts = UpdateOptions::default();
    fs::write(&app, format!("{FIRST}\n{SECOND}\n")).unwrap();
    coll.update(&root, &opts).unwrap();
    let old = search(&coll.snapshot().unwrap(), "shared");
    assert_eq!(old.len(), 2);
    fs::rename(&app, root.join("app.jsonl.1")).unwrap();
    fs::write(&app, LATEST).unwrap();
    assert_eq!(coll.update(&root, &opts).unwrap().records_live, 3);
    let snap = coll.snapshot().unwrap();
    assert_eq!(snap.count(&[]).unwrap(), 3);
    for hit in old {
        assert_eq!(snap.get(&hit.id).unwrap(), None);
    }
    let mut records: Vec<_> = search(&snap, "shared")
        .into_iter()
        .map(|h| {
            let bytes = snap.get(&h.id).unwrap().unwrap();
            (h.path, h.line, bytes)
        })
        .collect();
    records.sort();
    assert_eq!(
        records,
        vec![
            ("app.jsonl".into(), 1, LATEST.as_bytes().to_vec()),
            ("app.jsonl.1".into(), 1, FIRST.as_bytes().to_vec()),
            ("app.jsonl.1".into(), 2, SECOND.as_bytes().to_vec()),
        ]
    );
}

#[test]
fn shrink_removes_truncated_records() {
    let (_dir, root, coll) = fixture();
    let app = root.join("app.jsonl");
    let opts = UpdateOptions::default();
    fs::write(&app, format!("{FIRST}\n{SECOND}\n{SECOND}\n")).unwrap();
    coll.update(&root, &opts).unwrap();
    let removed = search(&coll.snapshot().unwrap(), "second");
    assert_eq!(removed.len(), 2);
    fs::OpenOptions::new()
        .write(true)
        .open(app)
        .unwrap()
        .set_len(FIRST.len() as u64 + 1)
        .unwrap();
    assert_eq!(coll.update(&root, &opts).unwrap().records_live, 1);
    let snap = coll.snapshot().unwrap();
    assert_eq!(snap.count(&[]).unwrap(), 1);
    let hits = search(&snap, "shared");
    assert_eq!(hits.len(), 1);
    assert_eq!(snap.get(&hits[0].id).unwrap().unwrap(), FIRST.as_bytes());
    for hit in removed {
        assert_eq!(snap.get(&hit.id).unwrap(), None);
    }
}

#[test]
fn concurrent_searches_during_replacement() {
    const OLD: u64 = 20_000;
    const NEW: u64 = 21_000;
    let (_dir, root, coll) = fixture();
    let app = root.join("app.jsonl");
    let opts = UpdateOptions::default();
    fs::write(
        &app,
        format!(
            "{FIRST}\n{}",
            format!("{SECOND}\n").repeat(OLD as usize - 1)
        ),
    )
    .unwrap();
    coll.update(&root, &opts).unwrap();
    let pinned = coll.snapshot().unwrap();
    let id = &search(&pinned, "first")[0].id;
    fs::write(&app, format!("{LATEST}\n").repeat(NEW as usize)).unwrap();

    let start = Barrier::new(6);
    let done = AtomicBool::new(false);
    let check_pinned = || {
        let hits = search(&pinned, "first");
        assert_eq!(hits.len(), 1);
        assert_eq!(&hits[0].id, id);
        assert_eq!(pinned.count(&[]).unwrap(), OLD);
        assert_eq!(pinned.get(id).unwrap().unwrap(), FIRST.as_bytes());
    };
    thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                start.wait();
                while !done.load(Ordering::Acquire) {
                    check_pinned();
                }
                check_pinned();
            });
        }
        s.spawn(|| {
            start.wait();
            loop {
                let finished = done.load(Ordering::Acquire);
                let snap = coll.snapshot().unwrap();
                let count = snap.count(&[]).unwrap();
                assert_eq!(
                    snap.manifest().live_records,
                    count,
                    "manifest update {} ({} files), reader sees {} docs in {} segments",
                    snap.manifest().update_id,
                    snap.manifest().files.len(),
                    snap.num_docs(),
                    snap.num_segments()
                );
                let bytes = snap.get(id).unwrap();
                match count {
                    OLD => assert_eq!(bytes.unwrap(), FIRST.as_bytes()),
                    NEW => assert_eq!(bytes, None),
                    _ => panic!("partial snapshot with {count} records"),
                }
                if finished {
                    assert_eq!(count, NEW);
                    break;
                }
            }
        });
        start.wait();
        let update = coll.update(&root, &opts);
        let fresh = coll.snapshot();
        done.store(true, Ordering::Release);
        assert_eq!(update.unwrap().records_live, NEW);
        let fresh = fresh.unwrap();
        assert_eq!(fresh.count(&[]).unwrap(), NEW);
        assert_eq!(fresh.get(id).unwrap(), None);
        let latest = search(&fresh, "latest");
        assert_eq!(
            fresh.get(&latest[0].id).unwrap().unwrap(),
            LATEST.as_bytes()
        );
    });
}

#[test]
fn pinned_first_get_after_replacement() {
    let (_dir, root, coll) = fixture();
    let app = root.join("app.jsonl");
    let opts = UpdateOptions::default();
    fs::write(&app, FIRST).unwrap();
    coll.update(&root, &opts).unwrap();
    let pinned = coll.snapshot().unwrap();
    // An IDs-only search must not be required to warm up the payload store.
    let id = &search(&pinned, "first")[0].id;
    fs::write(&app, LATEST).unwrap();
    coll.update(&root, &opts).unwrap();
    assert_eq!(pinned.get(id).unwrap().unwrap(), FIRST.as_bytes());
}

#[test]
fn error_after_commit() {
    // The failpoint is set for this thread only, so parallel tests are unaffected and no
    // forked re-entry is needed (a fork would duplicate sibling threads' flocked lock
    // descriptors into the child and make their next `update` fail with `Locked`).
    let (_dir, root, coll) = fixture();
    let app = root.join("app.jsonl");
    let opts = UpdateOptions::default();
    fs::write(&app, FIRST).unwrap();
    coll.update(&root, &opts).unwrap();
    let id = search(&coll.snapshot().unwrap(), "first")[0].id.clone();
    fs::write(&app, format!("{FIRST}\n{SECOND}\n")).unwrap();
    jld_engine::set_thread_failpoint(Some("error@after_commit".into()));
    let err = coll.update(&root, &opts).unwrap_err();
    jld_engine::set_thread_failpoint(None);
    assert!(
        matches!(err, EngineError::Other(ref msg) if msg.contains("after_commit")),
        "{err}"
    );
    // The commit is durable even though the update reported a failure afterwards.
    let snap = coll.snapshot().unwrap();
    assert_eq!(snap.count(&[]).unwrap(), 2);
    let hits = search(&snap, "second");
    assert_eq!(snap.get(&hits[0].id).unwrap().unwrap(), SECOND.as_bytes());
    assert_eq!(
        snap.get(&id).unwrap(),
        None,
        "the replaced generation's id is gone"
    );
    // The next update is a no-op and cleans the staging garbage the dead GC left behind.
    let report = coll.update(&root, &opts).unwrap();
    assert_eq!(report.records_indexed, 0);
    assert_eq!(report.records_live, 2);
}
