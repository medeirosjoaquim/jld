//! Random SIGKILLs complement the precise publication boundaries in crash.rs.
#![cfg(unix)]

use rand::{RngExt, SeedableRng, rngs::StdRng, seq::SliceRandom};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

const UPDATE: &[&str] = &["update", "-c", "x", "--json"];
const FILES: usize = 20;
const LINES: usize = 20_000;

struct Fixture(TempDir);

impl Fixture {
    fn command(&self, args: &[&str]) -> Command {
        let base = self.0.path();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_jld"));
        cmd.current_dir(base)
            .args(args)
            .env("HOME", base)
            .env("XDG_CONFIG_HOME", base.join("config"))
            .env("XDG_CACHE_HOME", base.join("cache"))
            .env_remove("JLD_FAILPOINT");
        cmd
    }

    fn run(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        let expected = if args[0] == "update" {
            let report: Value =
                serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{args:?}: {out:?}"));
            assert_eq!(report["committed"], true);
            if report["skipped_lines"].as_u64().unwrap() > 0 {
                5
            } else {
                0
            }
        } else {
            0
        };
        assert_eq!(out.status.code(), Some(expected), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn path(&self, file: usize) -> PathBuf {
        self.0.path().join(format!("logs/{file}.jsonl"))
    }

    fn new() -> Self {
        let f = Self(tempfile::tempdir().unwrap());
        fs::create_dir(f.0.path().join("logs")).unwrap();
        fs::write(
            f.0.path().join("schema.toml"),
            r#"text = [{path="/message"}]
integer = ["/status"]
"#,
        )
        .unwrap();
        for file in 0..FILES {
            write_rows(File::create(f.path(file)).unwrap(), file, LINES, false);
        }
        f.run(&[
            "collection",
            "add",
            "x",
            "./logs",
            "--schema",
            "schema.toml",
        ]);
        f
    }

    fn mutate(&self, rng: &mut StdRng) {
        // File zero holds the stable ID.
        let mut files: Vec<_> = (1..FILES).collect();
        files.shuffle(rng);
        for (i, &file) in files.iter().take(8).enumerate() {
            let path = self.path(file);
            match i {
                0..=1 => write_rows(
                    OpenOptions::new().append(true).open(path).unwrap(),
                    file,
                    1000,
                    true,
                ),
                2..=5 => {
                    if i >= 4 {
                        fs::rename(&path, path.with_extension("old")).unwrap();
                    }
                    write_rows(File::create(path).unwrap(), file, LINES, true);
                }
                _ => fs::remove_file(path).unwrap(),
            }
        }
    }

    fn hits(&self) -> usize {
        self.run(&["search", "-c", "x", "probe", "--ids", "-k", "1000"])
            .lines()
            .count()
    }

    fn generation(&self) -> PathBuf {
        let base = self.0.path();
        let dir = [base.join("cache/jld"), base.join("Library/Caches/jld")]
            .into_iter()
            .find(|p| p.is_dir())
            .unwrap();
        let root = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.join("CURRENT").is_file())
            .unwrap();
        root.join(fs::read_to_string(root.join("CURRENT")).unwrap().trim())
    }

    fn snapshot(&self) -> u64 {
        let status: Value =
            serde_json::from_str(&self.run(&["status", "-c", "x", "--json"])).unwrap();
        status["snapshot_update_id"].as_u64().unwrap()
    }
}

fn write_rows(file: File, number: usize, rows: usize, changed: bool) {
    let mut out = BufWriter::with_capacity(256 * 1024, file);
    let padding = "p".repeat(960);
    for row in 0..rows {
        if row == 1 {
            writeln!(out, "broken").unwrap();
        } else if row == 2 {
            writeln!(out).unwrap();
        } else {
            let message = if number == 0 && row == 3 {
                "anchor"
            } else if row % (if changed { 500 } else { 1000 }) == 0 {
                "probe"
            } else if changed {
                "incoming"
            } else {
                "original"
            };
            let cr = if row % 3 == 0 { "\r" } else { "" };
            writeln!(out, r#"{{"message":"{message}","status":{},"file":{number},"row":{row},"pad":"{padding}"}}{cr}"#, 200 + row % 300).unwrap();
        }
    }
    out.flush().unwrap();
}

fn check_cleanup(dir: &Path, current: u64) {
    let active = format!("manifests/m-{current:012}.json");
    let manifest: Value = serde_json::from_slice(&fs::read(dir.join(&active)).unwrap()).unwrap();
    // The writer intentionally retains one previous manifest.
    let mut expected = BTreeSet::from([active, format!("manifests/m-{:012}.json", current - 1)]);
    for id in manifest["payload_updates"].as_array().unwrap() {
        for ext in ["dat", "idx"] {
            expected.insert(format!("payload/p-{:012}.{ext}", id.as_u64().unwrap()));
        }
    }
    for sub in ["", "index", "manifests", "payload"] {
        for entry in fs::read_dir(dir.join(sub)).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(!name.ends_with(".tmp"), "leftover {sub}/{name}");
            if matches!(sub, "manifests" | "payload") {
                assert!(
                    expected.remove(&format!("{sub}/{name}")),
                    "unexpected {sub}/{name}"
                );
            }
        }
    }
    assert!(expected.is_empty(), "missing {expected:?}");
}

fn iteration(rng: &mut StdRng, label: &str, retry_ms: &mut Option<u64>) -> bool {
    let start = Instant::now();
    let f = Fixture::new();
    let initial = Instant::now();
    f.run(UPDATE);
    // Mutable mode indexes six complete files again, including both appends.
    // After the first kill, use the measured clean retry of the same workload.
    let estimate = retry_ms
        .unwrap_or(initial.elapsed().as_millis() as u64 * 6 / FILES as u64)
        .max(50);
    let dir = f.generation();
    let before = f.hits();
    assert_eq!(before, 400);
    let ids = f.run(&["search", "-c", "x", "anchor", "--ids"]);
    let get = ["get", "-c", "x", ids.trim()];
    let original = f.run(&get);
    assert!(original.contains("anchor"));
    f.mutate(rng);
    let delay = rng.random_range(50..=estimate);
    eprintln!("{label} delay={delay}/{estimate}ms");
    let mut child = f.command(UPDATE).stdout(Stdio::null()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(delay));
    child.kill().unwrap();
    let status = child.wait().unwrap();
    let killed = status.signal() == Some(9);
    assert!(killed || status.code() == Some(5), "{status}");
    let snapshot = f.snapshot();
    let phase = if !killed {
        "finished"
    } else if snapshot == 2 {
        "committed"
    } else if dir.join("manifests/m-000000000002.json").exists() {
        "manifest"
    } else if dir.join("payload/p-000000000002.idx").exists() {
        "payload"
    } else {
        "before-payload-finish"
    };
    let observed = f.hits();
    assert_eq!(original, f.run(&get));
    let retry = Instant::now();
    f.run(UPDATE);
    if snapshot == 1 {
        *retry_ms = Some(retry.elapsed().as_millis() as u64);
    }
    let after = f.hits();
    // Two deletions (-40), four denser replacements (+80), two appends (+4).
    assert_eq!(after, 444);
    assert!(
        observed == before || observed == after,
        "partial snapshot: {observed}"
    );
    assert_eq!(snapshot, if observed == before { 1 } else { 2 });
    f.run(&["update", "-c", "x", "--verify", "--json"]);
    check_cleanup(&dir, f.snapshot());
    eprintln!(
        "{label} delay={delay}/{estimate}ms phase={phase} hits={observed} ok {:?}",
        start.elapsed()
    );
    killed
}

#[test]
#[ignore = "large fixture and randomized SIGKILL loop"]
fn crash_stress() {
    let seconds = std::env::var("JLD_STRESS_SECS").map_or(600, |v| v.parse().unwrap());
    let seed = std::env::var("JLD_STRESS_SEED").map_or_else(
        |_| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64
        },
        |v| v.parse().unwrap(),
    );
    let mut rng = StdRng::seed_from_u64(seed);
    let start = Instant::now();
    let mut retry_ms = None;
    let mut kills = 0;
    let mut iterations = 0;
    while start.elapsed() < Duration::from_secs(seconds) {
        iterations += 1;
        let label = format!("seed={seed} iteration={iterations}");
        eprintln!("{label} starting");
        kills += usize::from(iteration(&mut rng, &label, &mut retry_ms));
    }
    eprintln!("seed={seed} iterations={iterations} kills={kills}");
    assert!(kills > 0);
}
