//! Drives the real `jld` binary through the session commands (`recall`, `context`,
//! `project`, `demo`) with isolated XDG directories and no terminal on stdin.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use tempfile::TempDir;

struct Env {
    dir: TempDir,
}

struct Output {
    code: i32,
    out: String,
    err: String,
}

impl Output {
    #[track_caller]
    fn code(self, expected: i32) -> Self {
        assert_eq!(
            self.code, expected,
            "stdout: {}\nstderr: {}",
            self.out, self.err
        );
        self
    }
}

impl Env {
    /// A demo under `./demo` (two synthetic projects); `./elsewhere` is an unrelated directory.
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let demo = jld_recall::demo::generate(&dir.path().join("demo")).unwrap();
        fs::create_dir_all(dir.path().join("elsewhere")).unwrap();
        fs::write(
            dir.path().join("demo-root"),
            demo.project.display().to_string(),
        )
        .unwrap();
        Env { dir }
    }

    fn demo_project(&self) -> PathBuf {
        PathBuf::from(
            fs::read_to_string(self.dir.path().join("demo-root"))
                .unwrap()
                .trim(),
        )
    }

    fn jld_in(&self, cwd: &std::path::Path, args: &[&str]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_jld"));
        c.args(args)
            .current_dir(cwd)
            .env("XDG_CONFIG_HOME", self.dir.path().join("config"))
            .env("XDG_CACHE_HOME", self.dir.path().join("cache"))
            .env("HOME", self.dir.path().join("home"));
        let o = c.output().unwrap();
        Output {
            code: o.status.code().unwrap(),
            out: String::from_utf8(o.stdout).unwrap(),
            err: String::from_utf8(o.stderr).unwrap(),
        }
    }

    fn jld(&self, args: &[&str]) -> Output {
        self.jld_in(self.dir.path(), args)
    }
}

#[test]
fn recall_without_approval_fails_with_a_copyable_setup_command() {
    let env = Env::new();
    let project = env.demo_project();
    let o = env
        .jld(&[
            "recall",
            "migration lock",
            "--project",
            project.to_str().unwrap(),
        ])
        .code(2);
    assert!(o.err.contains("jld project add --project"), "{}", o.err);
    assert!(
        !env.dir.path().join("cache/jld/projects").exists(),
        "declining creates no index"
    );
}

#[test]
fn demo_round_trip_approve_search_open_verify_and_forget() {
    let env = Env::new();
    let demo_dir = env.dir.path().join("demo");
    let project = env.demo_project();

    // Noninteractive approval: explicit sources only, no personal history involved.
    env.jld(&["demo", "--yes", "--dir", demo_dir.to_str().unwrap()])
        .code(0);
    let o = env
        .jld(&["demo", "--yes", "--dir", demo_dir.to_str().unwrap()])
        .code(0);
    assert!(o.out.contains("matching sessions"), "{}", o.out);
    assert!(o.out.contains("jld context jldref1."), "{}", o.out);
    assert!(o.err.contains("checking sources") || o.err.is_empty());

    // JSON mode: stdout is only the report; diagnostics stay on stderr.
    let o = env
        .jld(&[
            "recall",
            "migration lock",
            "--project",
            project.to_str().unwrap(),
            "--json",
        ])
        .code(0);
    let report: serde_json::Value =
        serde_json::from_str(&o.out).expect("stdout is one JSON document");
    assert_eq!(report["version"], 1);
    assert_eq!(report["project"]["name"], "shop");
    assert!(report["sessions"].is_array() && !report["sessions"].as_array().unwrap().is_empty());
    assert!(
        report["notices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("malformed"))
    );
    let reference = report["sessions"][0]["best"]["reference"]
        .as_str()
        .unwrap()
        .to_owned();

    // Scope: the other `shop` and the symlink target never appear, through the CLI too.
    let o = env
        .jld(&[
            "recall",
            "rolled back",
            "--project",
            project.to_str().unwrap(),
            "--json",
        ])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert_eq!(report["status"], "no_matches");

    // Open the exchange and verify it.
    let o = env
        .jld(&["context", &reference, "--before", "1", "--after", "2"])
        .code(0);
    assert!(o.out.contains("reference is current"), "{}", o.out);
    assert!(o.out.contains(">"), "the centre turn is marked");
    assert!(o.out.contains("Project   shop"));

    // A newly appended turn shows up on the next recall.
    env.jld(&[
        "demo",
        "--yes",
        "--dir",
        demo_dir.to_str().unwrap(),
        "--append-turn",
    ])
    .code(0);
    let o = env
        .jld(&[
            "recall",
            "Confirmed",
            "--project",
            project.to_str().unwrap(),
        ])
        .code(0);
    assert!(
        o.out
            .contains("Confirmed: the next December run also passed"),
        "{}",
        o.out
    );

    // Forget: everything managed goes away and approval is required again.
    env.jld(&[
        "project",
        "forget",
        "--project",
        project.to_str().unwrap(),
        "--yes",
    ])
    .code(0);
    let cache = env.dir.path().join("cache/jld/projects");
    assert!(!cache.exists() || fs::read_dir(&cache).unwrap().next().is_none());
    env.jld(&[
        "recall",
        "migration lock",
        "--project",
        project.to_str().unwrap(),
    ])
    .code(2);
    let o = env.jld(&["project", "list"]).code(0);
    assert!(o.out.trim().is_empty(), "{}", o.out);
    // Originals untouched: the demo files still hold their content.
    assert!(
        fs::read_to_string(demo_dir.join("external/outside.jsonl"))
            .unwrap()
            .contains("EXTERNAL")
    );
}

#[test]
fn interactive_actions_refuse_without_a_terminal_or_yes() {
    let env = Env::new();
    let project = env.demo_project();
    let demo_dir = env.dir.path().join("demo");
    env.jld(&["demo", "--yes", "--dir", demo_dir.to_str().unwrap()])
        .code(0);
    let o = env
        .jld(&["project", "forget", "--project", project.to_str().unwrap()])
        .code(0);
    assert!(o.err.contains("cancelled"), "{}", o.err);
    let still = env.jld(&["project", "list"]).code(0);
    assert!(still.out.contains("shop"), "still approved");
    let o = env
        .jld(&[
            "project",
            "remove",
            "pi",
            "--project",
            project.to_str().unwrap(),
        ])
        .code(2);
    assert!(o.err.contains("--yes"));
}

#[test]
fn project_commands_manage_sources() {
    let env = Env::new();
    let project = env.demo_project();
    let demo_dir = env.dir.path().join("demo");
    env.jld(&[
        "project",
        "add",
        "--project",
        project.to_str().unwrap(),
        "--source",
        demo_dir.join("sessions/pi").to_str().unwrap(),
        "--format",
        "pi",
        "--source",
        demo_dir.join("sessions/claude-code").to_str().unwrap(),
        "--format",
        "claude-code",
        "--no-discover",
        "--budget",
        "1M",
        "--cutoff",
        "2026-12-01",
    ])
    .code(0);
    let o = env
        .jld(&[
            "recall",
            "migration lock",
            "--project",
            project.to_str().unwrap(),
            "--limit",
            "2",
        ])
        .code(0);
    assert!(o.out.contains("2 matching sessions"), "{}", o.out);
    let o = env
        .jld(&["project", "show", "--project", project.to_str().unwrap()])
        .code(0);
    assert!(
        o.out.contains("Budget    1.0 MiB") && o.out.contains("Cutoff    2026-12-01"),
        "{}",
        o.out
    );
    env.jld(&[
        "project",
        "disable",
        "claude-code",
        "--project",
        project.to_str().unwrap(),
    ])
    .code(0);
    let o = env
        .jld(&[
            "recall",
            "migration lock",
            "--project",
            project.to_str().unwrap(),
            "--json",
        ])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert!(
        report["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["source"] == "pi")
    );
    assert!(
        report["notices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("disabled"))
    );
    env.jld(&[
        "project",
        "enable",
        "claude-code",
        "--project",
        project.to_str().unwrap(),
    ])
    .code(0);
    env.jld(&[
        "project",
        "disable",
        "nope",
        "--project",
        project.to_str().unwrap(),
    ])
    .code(2);
    env.jld(&["project", "add", "--project", project.to_str().unwrap()])
        .code(2);
}

#[test]
fn recall_runs_from_the_project_directory_by_default() {
    let env = Env::new();
    let demo_dir = env.dir.path().join("demo");
    let project = env.demo_project();
    env.jld(&["demo", "--yes", "--dir", demo_dir.to_str().unwrap()])
        .code(0);
    let o = env
        .jld_in(&project, &["recall", "migration lock", "--limit", "1"])
        .code(0);
    assert!(o.out.contains("Project   shop"));
    let o = env
        .jld_in(
            &env.dir.path().join("elsewhere"),
            &["recall", "migration lock"],
        )
        .code(2);
    assert!(o.err.contains("not approved"));
}
