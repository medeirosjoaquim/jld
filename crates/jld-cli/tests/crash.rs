//! Exercise the real writer's publication boundary without unwinding on abort.
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

/// These tests spawn child processes. A `fork()` copies this process's descriptor table,
/// so a sibling test's in-flight `flock`ed writer lock would be duplicated into the child
/// and outlive the sibling's `update`, making its *next* update fail with `Locked` until
/// the child `exec`s. Serializing the spawning tests removes the overlap.
static CRASH_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

const OLD: &str = r#"{"message": "original", "service":"api"}"#;
const OTHER: &str = r#"{"message":"original","service":"web"}"#;
const NEW: &str = r#"{"message": "incoming", "service":"api"}"#;
const UPDATE: &[&str] = &["update", "-c", "x"];

struct Fixture(TempDir);

impl Fixture {
    fn new() -> Self {
        let f = Self(tempfile::tempdir().unwrap());
        let root = f.0.path().join("logs");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("app.jsonl"), format!("{OLD}\n")).unwrap();
        fs::write(root.join("web.jsonl"), format!("{OTHER}\n")).unwrap();
        fs::write(
            f.0.path().join("schema.toml"),
            r#"
text = [{path = "/message"}]
keyword = ["/service"]
"#,
        )
        .unwrap();
        f.ok(&[
            "collection",
            "add",
            "x",
            "./logs",
            "--schema",
            "schema.toml",
        ]);
        f.ok(UPDATE);
        f
    }

    #[track_caller]
    fn run(&self, args: &[&str], point: Option<&str>, code: i32) -> String {
        let base = self.0.path();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_jld"));
        cmd.current_dir(base)
            .args(args)
            .env("XDG_CONFIG_HOME", base.join("config"))
            .env("XDG_CACHE_HOME", base.join("cache"))
            .env_remove("JLD_FAILPOINT");
        if let Some(point) = point {
            cmd.env("JLD_FAILPOINT", point);
        }
        let output = cmd.output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{cmd:?}: {output:?}");
        if let Some(name) = point.and_then(|p| p.strip_prefix("error@")) {
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(name),
                "{output:?}"
            );
        }
        String::from_utf8(output.stdout).unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        self.run(args, None, 0)
    }

    fn grow(&self, invalid: bool) {
        let extra = if invalid { "broken\n" } else { "" };
        fs::write(
            self.0.path().join("logs/app.jsonl"),
            format!("{OLD}\n{NEW}\n{extra}{NEW}\n"),
        )
        .unwrap();
    }

    fn old_hits(&self) -> String {
        assert_eq!(self.ok(&["count", "-c", "x"]), "2\n");
        assert_eq!(self.ok(&["search", "-c", "x", "incoming", "--ids"]), "");
        let hits = self.ok(&["search", "-c", "x", "original", "--jsonl"]);
        assert_eq!(hits.lines().count(), 2);
        hits
    }

    fn check_old(&self, hits: &str) {
        assert_eq!(self.old_hits(), hits);
        for line in hits.lines() {
            let hit: Value = serde_json::from_str(line).unwrap();
            let raw = match hit["path"].as_str().unwrap() {
                "app.jsonl" => OLD,
                "web.jsonl" => OTHER,
                path => panic!("unexpected path {path}"),
            };
            assert_eq!(
                self.ok(&["get", "-c", "x", hit["id"].as_str().unwrap()]),
                format!("{raw}\n")
            );
        }
    }

    fn check_new(&self) {
        assert_eq!(self.ok(&["count", "-c", "x"]), "4\n");
        let ids = self.ok(&[
            "search",
            "-c",
            "x",
            "incoming",
            "--where",
            r#"/service="api""#,
            "--ids",
        ]);
        let ids: BTreeSet<_> = ids.lines().collect();
        assert_eq!(ids.len(), 2);
        for id in ids {
            assert_eq!(self.ok(&["get", "-c", "x", id]), format!("{NEW}\n"));
        }
        assert_eq!(
            self.ok(&["search", "-c", "x", "original", "--raw"])
                .lines()
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([OLD, OTHER])
        );
    }

    fn generation(&self) -> PathBuf {
        let dir = fs::read_dir(self.0.path().join("cache/jld"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.join("CURRENT").is_file())
            .unwrap();
        dir.join(fs::read_to_string(dir.join("CURRENT")).unwrap().trim())
    }

    // Only the active manifest and its predecessor are retained. The unchanged
    // file still uses update 1's payload even after the mutable file is replaced.
    fn stray(&self, current: u64) -> BTreeSet<String> {
        let status: Value =
            serde_json::from_str(&self.ok(&["status", "-c", "x", "--json"])).unwrap();
        assert_eq!(status["snapshot_update_id"], current);
        let generation = self.generation();
        let manifest = format!("manifests/m-{current:012}.json");
        let m: Value =
            serde_json::from_slice(&fs::read(generation.join(&manifest)).unwrap()).unwrap();
        let mut expected =
            BTreeSet::from([manifest, format!("manifests/m-{:012}.json", current - 1)]);
        for id in m["payload_updates"].as_array().unwrap() {
            for ext in ["dat", "idx"] {
                expected.insert(format!("payload/p-{:012}.{ext}", id.as_u64().unwrap()));
            }
        }
        let mut actual = BTreeSet::new();
        for sub in ["manifests", "payload"] {
            for entry in fs::read_dir(generation.join(sub)).unwrap() {
                actual.insert(format!(
                    "{sub}/{}",
                    entry.unwrap().file_name().to_str().unwrap()
                ));
            }
        }
        assert!(expected.is_subset(&actual), "{expected:?} vs {actual:?}");
        &actual - &expected
    }

    fn recover(&self, committed: bool, skipped: bool) {
        // A retry can reuse the interrupted update's filenames. Also exercise
        // cleanup of files that cannot be overwritten by this retry.
        let generation = self.generation();
        for name in [
            "manifests/m-000000000099.tmp",
            "manifests/m-000000000099.json",
            "payload/p-000000000099.dat.tmp",
            "payload/p-000000000099.idx.tmp",
            "payload/p-000000000099.dat",
            "payload/p-000000000099.idx",
        ] {
            fs::write(generation.join(name), []).unwrap();
        }
        let out = self.run(
            &["update", "-c", "x", "--json"],
            None,
            if skipped { 5 } else { 0 },
        );
        let report: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(report["records_live"], 4);
        assert_eq!(report["records_indexed"], if committed { 0 } else { 3 });
        assert_eq!(report["skipped_lines"], u64::from(skipped));
        self.check_new();
        assert_eq!(
            self.stray(report["update_id"].as_u64().unwrap()),
            BTreeSet::new()
        );
    }
}

fn before_commit(point: &str, code: i32, invalid: bool) {
    let f = Fixture::new();
    let hits = f.old_hits();
    f.grow(invalid);
    if invalid {
        // Strict parsing rolls back before payload.finish(). Without strict,
        // abort wins over exit 5, which is only reported after a successful retry.
        f.run(&["update", "-c", "x", "--strict"], Some(point), 4);
        f.check_old(&hits);
        assert_eq!(f.stray(1), BTreeSet::new());
    }
    f.run(UPDATE, Some(point), code);
    eprintln!("{point} invalid={invalid}: {:?}", f.stray(1));
    f.check_old(&hits);
    f.recover(false, invalid);
}

#[test]
fn abort_after_payload() {
    let _serial = CRASH_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    before_commit("abort@after_payload", 99, false);
}

#[test]
fn abort_after_manifest() {
    let _serial = CRASH_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    before_commit("abort@after_manifest", 99, false);
}

#[test]
fn error_after_manifest() {
    let _serial = CRASH_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    before_commit("error@after_manifest", 4, false);
}

#[test]
fn strict_failure_precedes_payload_abort() {
    let _serial = CRASH_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    before_commit("abort@after_payload", 99, true);
}

#[test]
fn abort_after_commit() {
    let _serial = CRASH_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::new();
    f.grow(false);
    f.run(UPDATE, Some("abort@after_commit"), 99);
    eprintln!("abort@after_commit: {:?}", f.stray(2));
    f.check_new();
    f.recover(true, false);
}
