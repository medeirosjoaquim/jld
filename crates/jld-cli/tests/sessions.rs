//! Drives the real `jld` binary through the session commands (`recall`, `context`,
//! `project`, `demo`) with isolated XDG directories and no terminal on stdin.

use std::fs;
use std::path::{Path, PathBuf};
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
    assert!(o.out.contains("jld context @"), "{}", o.out);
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

// ---------------------------------------------------------------------------
// Milestone 1 · evidence ranking, short context commands and recall boundaries
// ---------------------------------------------------------------------------

fn short_open_command(out: &str) -> String {
    out.lines()
        .find_map(|l| {
            let t = l.trim();
            t.strip_prefix("Open")
                .map(str::trim)
                .filter(|c| c.starts_with("jld context @"))
        })
        .unwrap_or_else(|| panic!("no short context command in output:\n{out}"))
        .to_owned()
}

#[test]
fn demo_ranks_the_confirmed_exchange_first_and_one_short_command_reveals_it() {
    let env = Env::new();
    let demo_dir = env.dir.path().join("demo");
    let project = env.demo_project();
    env.jld(&["demo", "--yes", "--dir", demo_dir.to_str().unwrap()])
        .code(0);

    let o = env
        .jld_in(&project, &["recall", "migration lock", "--json"])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    let sessions = report["sessions"].as_array().unwrap();
    assert_eq!(sessions[0]["session"], "s3", "{}", o.out);
    assert_eq!(sessions[0]["best"]["entry"], "s3m5", "{}", o.out);
    assert!(
        sessions[0]["best"]["excerpt"]
            .as_str()
            .unwrap()
            .contains("Migration completed in 4 minutes")
    );
    assert!(
        sessions
            .iter()
            .any(|s| s["session"] == "s5"
                && s["best"]["excerpt"].as_str().unwrap().contains("billing")),
        "the billing session stays discoverable"
    );
    let full_reference = sessions[0]["best"]["reference"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(full_reference.starts_with("jldref1."));
    let short_id = sessions[0]["best"]["short_id"].as_str().unwrap().to_owned();
    assert!(short_id.starts_with('@') && short_id.len() >= 7);

    // Human output: one short, copyable command per result; no long reference printed.
    let o = env.jld_in(&project, &["recall", "migration lock"]).code(0);
    assert!(!o.out.contains("jldref1."), "{}", o.out);
    assert!(!o.out.contains("Reference"), "{}", o.out);
    let opens: Vec<_> = o
        .out
        .lines()
        .filter(|l| l.trim_start().starts_with("Open"))
        .collect();
    assert_eq!(opens.len(), sessions.len(), "{}", o.out);
    assert!(
        o.out.contains("Nearby") && o.out.contains("Great, ship it."),
        "the confirming turn is shown separately as context:\n{}",
        o.out
    );
    let command = short_open_command(&o.out);
    let args: Vec<&str> = command.split_whitespace().skip(1).collect();
    assert_eq!(args[0], "context");
    assert!(args[1].starts_with('@'));

    // The copied command works in a fresh process from the project directory and reveals
    // the chunked backfill, the four-minute completion and the user's confirmation.
    let o = env.jld_in(&project, &args).code(0);
    assert!(o.out.contains("chunked backfill"), "{}", o.out);
    assert!(o.out.contains("4 minutes"), "{}", o.out);
    assert!(o.out.contains("Great, ship it."), "{}", o.out);
    assert!(o.out.contains('>'), "{}", o.out);

    // Old full references still resolve.
    let o = env.jld(&["context", &full_reference]).code(0);
    assert!(o.out.contains("reference is current"), "{}", o.out);
    assert!(o.out.contains("Project   shop"), "{}", o.out);

    // The billing session is still found for its own query.
    let o = env
        .jld_in(&project, &["recall", "billing migration", "--json"])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert_eq!(report["sessions"][0]["session"], "s5", "{}", o.out);
}

#[test]
fn short_ids_are_scoped_to_project_and_snapshot_and_revoked_with_the_project() {
    let env = Env::new();
    let demo_dir = env.dir.path().join("demo");
    let project = env.demo_project();
    env.jld(&["demo", "--yes", "--dir", demo_dir.to_str().unwrap()])
        .code(0);
    let o = env
        .jld_in(&project, &["recall", "migration lock", "--json"])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    let short = report["sessions"][0]["best"]["short_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let full = report["sessions"][0]["best"]["reference"]
        .as_str()
        .unwrap()
        .to_owned();

    // Project isolation: another approved project and an unapproved directory reject it.
    let other_project = demo_dir.join("other/shop");
    let pi_source = demo_dir.join("sessions/pi");
    env.jld(&[
        "project",
        "add",
        "--project",
        other_project.to_str().unwrap(),
        "--source",
        pi_source.to_str().unwrap(),
        "--format",
        "pi",
        "--no-discover",
    ])
    .code(0);
    env.jld(&[
        "recall",
        "migration lock",
        "--project",
        other_project.to_str().unwrap(),
        "--json",
    ])
    .code(0);
    let o = env
        .jld(&[
            "context",
            &short,
            "--project",
            other_project.to_str().unwrap(),
        ])
        .code(3);
    assert!(
        o.err.contains("not found") || o.err.contains("no event"),
        "{}",
        o.err
    );
    let elsewhere = env.dir.path().join("elsewhere");
    let o = env.jld_in(&elsewhere, &["context", &short]).code(3);
    assert!(
        o.err.contains("not approved") || o.err.contains("forgotten"),
        "{}",
        o.err
    );

    // Refresh: after an append the snapshot moves and the old short ID is stale.
    env.jld(&[
        "demo",
        "--yes",
        "--dir",
        demo_dir.to_str().unwrap(),
        "--append-turn",
    ])
    .code(0);
    let o = env.jld_in(&project, &["context", &short]).code(3);
    assert!(
        o.err.contains("stale") || o.err.contains("snapshot"),
        "{}",
        o.err
    );
    assert!(o.err.contains("jld recall"), "{}", o.err);
    // The old full reference is still a verified same-event lookup, never a different turn.
    let o = env.jld_in(&project, &["context", &full]).code(0);
    assert!(
        o.out.contains("same event") || o.out.contains("reference is current"),
        "{}",
        o.out
    );
    assert!(o.out.contains("Migration completed"), "{}", o.out);

    // Project forget revokes short IDs with an actionable message.
    env.jld(&[
        "project",
        "forget",
        "--project",
        project.to_str().unwrap(),
        "--yes",
    ])
    .code(0);
    let o = env.jld_in(&project, &["context", &short]).code(3);
    assert!(
        o.err.contains("not approved") || o.err.contains("forgotten"),
        "{}",
        o.err
    );
    assert!(
        o.err.contains("jld project add") || o.err.contains("jld recall"),
        "{}",
        o.err
    );
}

#[test]
fn short_id_collisions_are_rejected_as_ambiguous_never_guessed() {
    let env = Env::new();
    let project = env.dir.path().join("work/app");
    fs::create_dir_all(&project).unwrap();
    let source = env.dir.path().join("sessions/pi");
    let slug = jld_sessions::pi::session_dir_slug(&project.to_string_lossy());
    let dir = source.join(&slug);
    fs::create_dir_all(&dir).unwrap();
    let mut lines = vec![format!(
        "{{\"type\":\"session\",\"id\":\"bulk\",\"cwd\":\"{}\",\"timestamp\":1700000000000}}",
        project.display()
    )];
    for i in 0..1000 {
        lines.push(format!(
            "{{\"type\":\"message\",\"id\":\"m{i}\",\"parentId\":{},\"timestamp\":{},\"message\":{{\"role\":\"assistant\",\"content\":\"collisionprobe item {i}\"}}}}",
            if i == 0 { "null".to_owned() } else { format!("\"m{}\"", i - 1) },
            1700000000000i64 + i
        ));
    }
    fs::write(dir.join("bulk.jsonl"), lines.join("\n") + "\n").unwrap();
    env.jld(&[
        "project",
        "add",
        "--project",
        project.to_str().unwrap(),
        "--source",
        source.to_str().unwrap(),
        "--format",
        "pi",
        "--no-discover",
    ])
    .code(0);
    let o = env
        .jld_in(
            &project,
            &[
                "recall",
                "collisionprobe",
                "--ungrouped",
                "-k",
                "1000",
                "--json",
            ],
        )
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    let events = report["events"].as_array().unwrap();
    assert_eq!(events.len(), 1000);
    // Two distinct events sharing the first four hex characters of their short digest
    // exist with overwhelming probability; find the prefix explicitly.
    let mut prefixes = std::collections::BTreeMap::<String, String>::new();
    let mut collision = None;
    for e in events {
        let reference = e["reference"].as_str().unwrap();
        let digest = jld_recall::short::digest(reference);
        let p = digest[..4].to_owned();
        if let Some(first) = prefixes.get(&p) {
            if first != reference {
                collision = Some(p);
                break;
            }
        } else {
            prefixes.insert(p, reference.to_owned());
        }
    }
    let prefix = collision.expect("a four-hex-prefix collision in 1000 events");
    let o = env
        .jld_in(&project, &["context", &format!("@{prefix}")])
        .code(2);
    assert!(o.err.contains("ambiguous"), "{}", o.err);
    assert!(
        o.err.contains("longer") || o.err.contains("jldref1."),
        "{}",
        o.err
    );

    // Every printed short ID still resolves uniquely to its own event.
    let short = events[0]["short_id"].as_str().unwrap();
    let excerpt = events[0]["excerpt"].as_str().unwrap();
    let o = env.jld_in(&project, &["context", short]).code(0);
    assert!(o.out.contains(excerpt), "{}", o.out);
    assert!(o.out.contains(short), "{}", o.out);
}

fn pi_session_line(session: &str, project: &Path, timestamp: i64) -> String {
    format!(
        "{{\"type\":\"session\",\"id\":{},\"cwd\":{},\"timestamp\":{},\"version\":3}}",
        serde_json::to_string(session).unwrap(),
        serde_json::to_string(&project.to_string_lossy()).unwrap(),
        timestamp
    )
}

fn pi_message_line(
    id: &str,
    parent: Option<&str>,
    timestamp: i64,
    role: &str,
    text: Option<&str>,
    tool_call: Option<(&str, &str)>,
) -> String {
    let content = if let Some((call_id, tool)) = tool_call {
        let mut blocks = Vec::new();
        if let Some(t) = text {
            blocks.push(serde_json::json!({"type": "text", "text": t}));
        }
        blocks.push(serde_json::json!({"type": "toolCall", "id": call_id, "name": tool, "arguments": {"command": "true"}}));
        serde_json::Value::Array(blocks)
    } else if let Some(t) = text {
        serde_json::json!(t)
    } else {
        serde_json::json!([])
    };
    serde_json::json!({
        "type": "message",
        "id": id,
        "parentId": parent,
        "timestamp": timestamp,
        "message": {"role": role, "content": content, "timestamp": timestamp}
    })
    .to_string()
}

fn pi_tool_result_line(
    id: &str,
    parent: &str,
    timestamp: i64,
    call_id: &str,
    tool: &str,
    is_error: bool,
    text: &str,
) -> String {
    serde_json::json!({
        "type": "message",
        "id": id,
        "parentId": parent,
        "timestamp": timestamp,
        "message": {
            "role": "toolResult",
            "toolCallId": call_id,
            "toolName": tool,
            "isError": is_error,
            "content": [{"type": "text", "text": text}],
            "timestamp": timestamp
        }
    })
    .to_string()
}

#[test]
fn independent_fixtures_rank_confirmed_outcomes_over_latest_failures_and_unrelated_success() {
    let env = Env::new();
    let project = env.dir.path().join("work/observatory");
    fs::create_dir_all(&project).unwrap();
    let source = env.dir.path().join("sessions/pi");
    let slug = jld_sessions::pi::session_dir_slug(&project.to_string_lossy());
    let dir = source.join(&slug);
    fs::create_dir_all(&dir).unwrap();
    let base = 1_733_000_000_000i64;

    // Older session: a confirmed successful outcome.
    let older = [
        pi_session_line("resolved-star", &project, base),
        pi_message_line(
            "a1",
            None,
            base,
            "user",
            Some("The widget queue stalled after the deploy."),
            None,
        ),
        pi_message_line(
            "a2",
            Some("a1"),
            base + 1,
            "assistant",
            Some("I will inspect the trajectory workers."),
            Some(("ca1", "bash")),
        ),
        pi_tool_result_line(
            "a3",
            "a2",
            base + 2,
            "ca1",
            "bash",
            false,
            "workers healthy",
        ),
        pi_message_line(
            "a4",
            Some("a3"),
            base + 3,
            "assistant",
            Some("The widget queue is fixed by draining the spool."),
            None,
        ),
        pi_message_line(
            "a5",
            Some("a4"),
            base + 4,
            "user",
            Some("Thanks, that solved it."),
            None,
        ),
    ];
    fs::write(dir.join("01-resolved.jsonl"), older.join("\n") + "\n").unwrap();

    // Latest session: repeated failures and an abandoned attempt.
    let mut latest = vec![
        pi_session_line("failed-star", &project, base + 100_000),
        pi_message_line(
            "f1",
            None,
            base + 100_000,
            "user",
            Some("Widget queue stalled again today."),
            None,
        ),
    ];
    let mut parent = "f1".to_owned();
    for i in 0..4 {
        let call = format!("cf{}", i);
        let tc = format!("f{}", 2 + i * 2);
        let tr = format!("f{}", 3 + i * 2);
        latest.push(pi_message_line(
            &tc,
            Some(&parent),
            base + 100_001 + i * 2,
            "assistant",
            Some("The widget queue stalled; retrying the same trottle fix."),
            Some((&call, "bash")),
        ));
        latest.push(pi_tool_result_line(
            &tr,
            &tc,
            base + 100_002 + i * 2,
            &call,
            "bash",
            true,
            "widget queue stalled error",
        ));
        parent = tr;
    }
    latest.push(pi_message_line(
        "f10",
        Some(&parent),
        base + 100_020,
        "assistant",
        Some("Widget queue stalled repeatedly; parking it."),
        None,
    ));
    latest.push(pi_message_line(
        "f11",
        Some("f10"),
        base + 100_021,
        "user",
        Some("Okay, revisit later."),
        None,
    ));
    fs::write(dir.join("03-failed.jsonl"), latest.join("\n") + "\n").unwrap();

    // A session where a tool succeeded on an unrelated task after a passing mention.
    let unrelated = [
        pi_session_line("unrelated-star", &project, base + 50_000),
        pi_message_line(
            "u1",
            None,
            base + 50_000,
            "user",
            Some("Widget queue note: the stall is mentioned in a ticket."),
            None,
        ),
        pi_message_line(
            "u2",
            Some("u1"),
            base + 50_001,
            "assistant",
            Some("Checking the ticket formatting tool."),
            Some(("cu1", "format")),
        ),
        pi_tool_result_line(
            "u3",
            "u2",
            base + 50_002,
            "cu1",
            "format",
            false,
            "formatted 3 files",
        ),
        pi_message_line(
            "u4",
            Some("u3"),
            base + 50_003,
            "assistant",
            Some("Formatting finished."),
            None,
        ),
    ];
    fs::write(dir.join("02-unrelated.jsonl"), unrelated.join("\n") + "\n").unwrap();

    // Branching session: an older conflicting failure branch and a later confirmed success.
    let branched = [
        pi_session_line("branch-star", &project, base + 200_000),
        pi_message_line(
            "b0",
            None,
            base + 200_000,
            "user",
            Some("The sync deadlock returned after restart."),
            None,
        ),
        pi_message_line(
            "b1",
            Some("b0"),
            base + 200_001,
            "assistant",
            Some("Deadlock branch: revert the sync instead."),
            Some(("cb1", "bash")),
        ),
        pi_tool_result_line(
            "b2",
            "b1",
            base + 200_002,
            "cb1",
            "bash",
            true,
            "deadlock persists",
        ),
        pi_message_line(
            "b3",
            Some("b2"),
            base + 200_003,
            "assistant",
            Some("Conflicting branch says roll back the sync deadlock change."),
            None,
        ),
        pi_message_line(
            "b4",
            Some("b0"),
            base + 200_004,
            "assistant",
            Some("I will split the sync batches to break the deadlock."),
            Some(("cb2", "bash")),
        ),
        pi_tool_result_line(
            "b5",
            "b4",
            base + 200_005,
            "cb2",
            "bash",
            false,
            "sync finished",
        ),
        pi_message_line(
            "b6",
            Some("b5"),
            base + 200_006,
            "assistant",
            Some("The sync completed with no deadlock."),
            None,
        ),
        pi_message_line(
            "b7",
            Some("b6"),
            base + 200_007,
            "user",
            Some("Confirmed, that fixed the sync deadlock."),
            None,
        ),
    ];
    fs::write(dir.join("04-branch.jsonl"), branched.join("\n") + "\n").unwrap();

    env.jld(&[
        "project",
        "add",
        "--project",
        project.to_str().unwrap(),
        "--source",
        source.to_str().unwrap(),
        "--format",
        "pi",
        "--no-discover",
    ])
    .code(0);

    let o = env
        .jld_in(&project, &["recall", "widget queue", "--json"])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    let sessions = report["sessions"].as_array().unwrap();
    assert_eq!(sessions[0]["session"], "resolved-star", "{}", o.out);
    assert!(
        sessions.iter().any(|s| s["session"] == "unrelated-star"),
        "top-five contains the unrelated success"
    );
    assert!(
        sessions.iter().any(|s| s["session"] == "failed-star"),
        "top-five contains the failed latest session"
    );
    assert!(
        sessions[0]["best"]["short_id"].as_str().is_some(),
        "results carry short IDs"
    );

    let o = env
        .jld_in(&project, &["recall", "sync deadlock", "--json"])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    let session = &report["sessions"][0];
    assert_eq!(session["session"], "branch-star", "{}", o.out);
    let reference = session["best"]["reference"].as_str().unwrap();
    let short = session["best"]["short_id"].as_str().unwrap();
    let o = env.jld_in(&project, &["context", short]).code(0);
    assert!(
        o.out.contains("sync completed with no deadlock"),
        "{}",
        o.out
    );
    assert!(o.out.contains("Confirmed, that fixed"), "{}", o.out);
    assert!(
        !o.out.contains("Conflicting branch"),
        "a sibling branch leaked into context:\n{}",
        o.out
    );
    assert!(o.out.contains("@"), "{}", o.out);
    // Full references still resolve for API users.
    let o = env.jld_in(&project, &["context", reference]).code(0);
    assert!(
        o.out.contains("sync completed with no deadlock"),
        "{}",
        o.out
    );

    // An absent query is a negative result, not a false match.
    let o = env
        .jld_in(&project, &["recall", "zzz_absent_token_qq", "--json"])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert_eq!(report["status"], "no_matches", "{}", o.out);
    assert!(report["sessions"].as_array().unwrap().is_empty());

    // Phrases, exclusions, role filters and ungrouped results keep their meaning.
    let o = env
        .jld_in(&project, &["recall", "\"widget queue\" -stalled", "--json"])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    for s in report["sessions"].as_array().unwrap() {
        let best = &s["best"]["excerpt"];
        assert!(
            !best
                .as_str()
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains("stalled"),
            "excluded term leaked: {}",
            s
        );
    }
    let o = env
        .jld_in(
            &project,
            &["recall", "widget queue", "--role", "user", "--json"],
        )
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert!(
        report["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["best"]["role"] == "user"),
        "{}",
        o.out
    );
}

// ---------------------------------------------------------------------------
// L · regression tests for evidence, commands and short-ID boundaries
// ---------------------------------------------------------------------------

fn setup_custom_pi_project(env: &Env, rel: &str) -> (PathBuf, PathBuf) {
    let project = env.dir.path().join("work").join(rel);
    fs::create_dir_all(&project).unwrap();
    let source = env.dir.path().join("sessions/pi");
    let slug = jld_sessions::pi::session_dir_slug(&project.to_string_lossy());
    let dir = source.join(slug);
    fs::create_dir_all(&dir).unwrap();
    env.jld(&[
        "project",
        "add",
        "--project",
        project.to_str().unwrap(),
        "--source",
        source.to_str().unwrap(),
        "--format",
        "pi",
        "--no-discover",
    ])
    .code(0);
    (project, dir)
}

fn shell_in(env: &Env, cwd: &std::path::Path, command: &str) -> Output {
    let bin_dir = std::path::Path::new(env!("CARGO_BIN_EXE_jld"))
        .parent()
        .unwrap();
    let path = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let o = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .env("PATH", path)
        .env("XDG_CONFIG_HOME", env.dir.path().join("config"))
        .env("XDG_CACHE_HOME", env.dir.path().join("cache"))
        .env("HOME", env.dir.path().join("home"))
        .output()
        .unwrap();
    Output {
        code: o.status.code().unwrap(),
        out: String::from_utf8(o.stdout).unwrap(),
        err: String::from_utf8(o.stderr).unwrap(),
    }
}

fn command_from_output(out: &str, label: &str) -> String {
    out.lines()
        .find_map(|l| {
            let t = l.trim();
            t.strip_prefix(label)
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| panic!("no {label} command in output:\n{out}"))
}

#[test]
fn rejection_and_ambiguous_feedback_earn_no_confirmation_bonus() {
    let env = Env::new();
    let (project, dir) = setup_custom_pi_project(&env, "feedback");
    let base = 1_744_000_000_000i64;
    let query = "halyard spool";
    let make = |id: &str, ts: i64, final_user: &str| {
        [
            pi_session_line(id, &project, ts),
            pi_message_line(
                &format!("{id}m1"),
                None,
                ts,
                "user",
                Some("The halyard spool jammed after the update."),
                None,
            ),
            pi_message_line(
                &format!("{id}m2"),
                Some(&format!("{id}m1")),
                ts + 1,
                "assistant",
                Some("I will clear the halyard spool path."),
                Some(("call", "bash")),
            ),
            pi_tool_result_line(
                &format!("{id}m3"),
                &format!("{id}m2"),
                ts + 2,
                "call",
                "bash",
                false,
                "cleared",
            ),
            pi_message_line(
                &format!("{id}m4"),
                Some(&format!("{id}m3")),
                ts + 3,
                "assistant",
                Some("The halyard spool is fixed now."),
                None,
            ),
            pi_message_line(
                &format!("{id}m5"),
                Some(&format!("{id}m4")),
                ts + 4,
                "user",
                Some(final_user),
                None,
            ),
        ]
        .join("\n")
            + "\n"
    };
    fs::write(
        dir.join("verified.jsonl"),
        make("verified-feedback", base, "Great, ship it."),
    )
    .unwrap();
    fs::write(
        dir.join("rejected.jsonl"),
        make("rejected-feedback", base + 1000, "No, this still fails."),
    )
    .unwrap();
    fs::write(
        dir.join("question.jsonl"),
        make("question-feedback", base + 2000, "Does that work?"),
    )
    .unwrap();
    fs::write(
        dir.join("topic.jsonl"),
        make("topic-feedback", base + 3000, "Now update the README."),
    )
    .unwrap();
    fs::write(
        dir.join("butfail.jsonl"),
        make(
            "butfail-feedback",
            base + 4000,
            "Thanks, but it still fails.",
        ),
    )
    .unwrap();

    let o = env
        .jld_in(&project, &["recall", query, "--json", "-k", "5"])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    let sessions = report["sessions"].as_array().unwrap();
    assert_eq!(
        sessions[0]["session"], "verified-feedback",
        "a rejection or ambiguous follow-up must not outrank a confirmed fix:\n{}",
        o.out
    );
    for s in sessions {
        let id = s["session"].as_str().unwrap();
        let evidence = s["evidence"].as_str().unwrap_or("missing");
        if id == "verified-feedback" {
            assert_eq!(evidence, "confirmed", "{}", o.out);
        } else {
            assert!(
                evidence != "confirmed" && evidence != "success_reported",
                "{id} was falsely confirmed: {}",
                s
            );
        }
    }
}

#[test]
fn later_failure_and_sibling_branch_do_not_borrow_success() {
    let env = Env::new();
    let (project, dir) = setup_custom_pi_project(&env, "branches");
    let base = 1_745_000_000_000i64;
    let query = "cobalt ledger";

    // A verified fix that is older and lexically ordinary.
    let verified = [
        pi_session_line("verified-branch", &project, base),
        pi_message_line(
            "v1",
            None,
            base,
            "user",
            Some("The cobalt ledger is out of sync."),
            None,
        ),
        pi_message_line(
            "v2",
            Some("v1"),
            base + 1,
            "assistant",
            Some("I will rebuild the cobalt ledger."),
            Some(("cv", "bash")),
        ),
        pi_tool_result_line("v3", "v2", base + 2, "cv", "bash", false, "rebuilt"),
        pi_message_line(
            "v4",
            Some("v3"),
            base + 3,
            "assistant",
            Some("The cobalt ledger is fixed."),
            None,
        ),
        pi_message_line(
            "v5",
            Some("v4"),
            base + 4,
            "user",
            Some("Great, ship it."),
            None,
        ),
    ];
    fs::write(dir.join("verified.jsonl"), verified.join("\n") + "\n").unwrap();

    // Earlier success followed by a later rejection contradicts it.
    let contradicted = [
        pi_session_line("contradicted-branch", &project, base + 10_000),
        pi_message_line(
            "c1",
            None,
            base + 10_000,
            "user",
            Some("Cobalt ledger stopped updating."),
            None,
        ),
        pi_message_line(
            "c2",
            Some("c1"),
            base + 10_001,
            "assistant",
            Some("I will repair the cobalt ledger."),
            Some(("cc", "bash")),
        ),
        pi_tool_result_line("c3", "c2", base + 10_002, "cc", "bash", false, "rebuilt"),
        pi_message_line(
            "c4",
            Some("c3"),
            base + 10_003,
            "assistant",
            Some("The cobalt ledger is fixed."),
            None,
        ),
        pi_message_line(
            "c5",
            Some("c4"),
            base + 10_004,
            "user",
            Some("Great, ship it."),
            None,
        ),
        pi_message_line(
            "c6",
            Some("c5"),
            base + 10_005,
            "user",
            Some("Actually no, this still fails."),
            None,
        ),
    ];
    fs::write(
        dir.join("contradicted.jsonl"),
        contradicted.join("\n") + "\n",
    )
    .unwrap();

    // A sibling branch succeeds, while the query only matches the failing branch.
    let sibling = [
        pi_session_line("sibling-branch", &project, base + 20_000),
        pi_message_line(
            "s1",
            None,
            base + 20_000,
            "user",
            Some("Please inspect the worker issue."),
            None,
        ),
        pi_message_line(
            "s2",
            Some("s1"),
            base + 20_001,
            "assistant",
            Some("I will apply a batch fix in the clean sibling."),
            Some(("cs", "bash")),
        ),
        pi_tool_result_line("s3", "s2", base + 20_002, "cs", "bash", false, "applied"),
        pi_message_line(
            "s4",
            Some("s3"),
            base + 20_003,
            "assistant",
            Some("The sibling work completed."),
            None,
        ),
        pi_message_line(
            "s5",
            Some("s4"),
            base + 20_004,
            "user",
            Some("Confirmed, that worked."),
            None,
        ),
        pi_message_line(
            "f1",
            Some("s1"),
            base + 20_010,
            "assistant",
            Some("The cobalt ledger is still broken."),
            Some(("cf", "bash")),
        ),
        pi_tool_result_line("f2", "f1", base + 20_011, "cf", "bash", true, "error"),
        pi_message_line(
            "f3",
            Some("f2"),
            base + 20_012,
            "assistant",
            Some("The cobalt ledger remains unresolved."),
            None,
        ),
    ];
    fs::write(dir.join("sibling.jsonl"), sibling.join("\n") + "\n").unwrap();

    let o = env
        .jld_in(&project, &["recall", query, "--json", "-k", "5"])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    let sessions = report["sessions"].as_array().unwrap();
    assert_eq!(
        sessions[0]["session"], "verified-branch",
        "contradicted success or a sibling branch must not win:\n{}",
        o.out
    );
    let contradicted = sessions
        .iter()
        .find(|s| s["session"] == "contradicted-branch")
        .unwrap();
    assert_ne!(
        contradicted["evidence"], "confirmed",
        "later failure did not contradict the earlier confirmation:\n{}",
        o.out
    );
    let sibling = sessions
        .iter()
        .find(|s| s["session"] == "sibling-branch")
        .unwrap();
    assert_ne!(
        sibling["evidence"], "confirmed",
        "success was borrowed from a sibling branch:\n{}",
        o.out
    );
    let nearby = serde_json::to_string(&sibling["nearby"]).unwrap();
    assert!(
        !nearby.contains("that worked") && !nearby.contains("sibling work completed"),
        "sibling branch evidence leaked into nearby context: {nearby}"
    );

    // Context for the sibling failure shows the relevant failing branch, never the sibling success.
    let reference = sibling["best"]["reference"].as_str().unwrap();
    let o = env
        .jld_in(&project, &["context", reference, "--json"])
        .code(0);
    let ctx: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert!(
        !o.out.contains("that worked") && !o.out.contains("sibling work completed"),
        "context borrowed evidence from the sibling branch:\n{}",
        o.out
    );
    assert!(ctx["turns"].is_array());
}

#[test]
fn open_and_expand_commands_work_from_another_directory_with_spaces_and_apostrophes() {
    let env = Env::new();
    let weird = env.dir.path().join("my work's demo files");
    let demo_dir = weird.clone();
    let o = env
        .jld(&["demo", "--yes", "--dir", demo_dir.to_str().unwrap()])
        .code(0);
    let open = command_from_output(&o.out, "Open");
    assert!(
        open.contains("--project"),
        "Open from another directory must name the project: {open}\n{}",
        o.out
    );
    let o = shell_in(&env, env.dir.path(), &open).code(0);
    assert!(
        o.out.contains("chunked backfill") && o.out.contains("Great, ship it."),
        "{}",
        o.out
    );

    // Recall with an explicit project from elsewhere prints the same portable command.
    let project = demo_dir.join("work/shop");
    let o = env
        .jld(&[
            "recall",
            "migration lock",
            "--project",
            project.to_str().unwrap(),
        ])
        .code(0);
    let open = command_from_output(&o.out, "Open");
    let o = shell_in(&env, env.dir.path(), &open).code(0);
    assert!(o.out.contains("chunked backfill"), "{}", o.out);

    // Expand on a context opened from another directory also works with spaces and quotes.
    let short = open.split_whitespace().nth(2).unwrap();
    let ctx_cmd = format!(
        "jld context {} --before 1 --after 1 --project '{}'",
        short,
        project.to_str().unwrap().replace('\'', "'\\''")
    );
    let o = shell_in(&env, env.dir.path(), &ctx_cmd).code(0);
    let expand = command_from_output(&o.out, "Expand");
    assert!(
        expand.contains("--project"),
        "Expand must carry the project when needed: {expand}\n{}",
        o.out
    );
    let o = shell_in(&env, env.dir.path(), &expand).code(0);
    assert!(o.out.contains("chunked backfill"), "{}", o.out);
}

#[test]
fn a_match_near_the_end_of_a_thousand_event_session_shows_nearby_evidence() {
    let env = Env::new();
    let (project, dir) = setup_custom_pi_project(&env, "longsession");
    let base = 1_746_000_000_000i64;
    let mut lines = vec![pi_session_line("long-tail", &project, base)];
    for i in 0..995u64 {
        let parent = if i == 0 {
            None
        } else {
            Some(format!("l{}", i - 1))
        };
        lines.push(pi_message_line(
            &format!("l{i}"),
            parent.as_deref(),
            base + i as i64,
            "assistant",
            Some(&format!("filler status update number {i}")),
            None,
        ));
    }
    lines.push(pi_message_line(
        "l995",
        Some("l994"),
        base + 996,
        "user",
        Some("The rareprobe omega queue delivered duplicates."),
        None,
    ));
    lines.push(pi_message_line(
        "l996",
        Some("l995"),
        base + 997,
        "assistant",
        Some("I will repair the rareprobe omega deduper."),
        Some(("cl", "bash")),
    ));
    lines.push(pi_tool_result_line(
        "l997",
        "l996",
        base + 998,
        "cl",
        "bash",
        false,
        "repaired",
    ));
    lines.push(pi_message_line(
        "l998",
        Some("l997"),
        base + 999,
        "assistant",
        Some("The rareprobe omega queue is fixed with no duplicates."),
        None,
    ));
    lines.push(pi_message_line(
        "l999",
        Some("l998"),
        base + 1000,
        "user",
        Some("Confirmed, that fixed it."),
        None,
    ));
    fs::write(dir.join("long.jsonl"), lines.join("\n") + "\n").unwrap();

    let o = env
        .jld_in(
            &project,
            &["recall", "rareprobe omega", "--json", "-k", "5"],
        )
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    let session = &report["sessions"][0];
    assert_eq!(session["session"], "long-tail", "{}", o.out);
    assert_eq!(session["evidence"], "confirmed", "{}", o.out);
    let nearby = serde_json::to_string(&session["nearby"]).unwrap();
    assert!(
        nearby.contains("bash → ok") && nearby.contains("Confirmed, that fixed it."),
        "nearby evidence near the end was hidden by the event cap: {nearby}\n{}",
        o.out
    );
    assert!(session["best"].get("reference").is_some());
}

#[test]
fn simultaneous_recall_processes_keep_both_short_ids_resolvable() {
    let env = Env::new();
    let (project, dir) = setup_custom_pi_project(&env, "concurrent");
    let base = 1_747_000_000_000i64;
    for (query, id) in [
        ("astrolabe torch", "one-process"),
        ("bergamot wheel", "two-process"),
    ] {
        let lines = [
            pi_session_line(id, &project, base),
            pi_message_line(
                "q1",
                None,
                base,
                "user",
                Some(&format!("The {query} failed.")),
                None,
            ),
            pi_message_line(
                "q2",
                Some("q1"),
                base + 1,
                "assistant",
                Some(&format!("I will inspect the {query}.")),
                Some(("c", "bash")),
            ),
            pi_tool_result_line("q3", "q2", base + 2, "c", "bash", false, "ok"),
            pi_message_line(
                "q4",
                Some("q3"),
                base + 3,
                "assistant",
                Some(&format!("The {query} is fixed.")),
                None,
            ),
            pi_message_line(
                "q5",
                Some("q4"),
                base + 4,
                "user",
                Some("Great, ship it."),
                None,
            ),
        ];
        fs::write(dir.join(format!("{id}.jsonl")), lines.join("\n") + "\n").unwrap();
    }
    // Warm the snapshot first so the race under test is only the short-ID ledger writers.
    env.jld_in(&project, &["recall", "astrolabe torch", "--json"])
        .code(0);
    let spawn = |query: &str| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_jld"));
        c.args(["recall", query, "--json", "-k", "5"])
            .current_dir(&project)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .env("XDG_CONFIG_HOME", env.dir.path().join("config"))
            .env("XDG_CACHE_HOME", env.dir.path().join("cache"))
            .env("HOME", env.dir.path().join("home"));
        c.spawn().unwrap()
    };
    let a = spawn("astrolabe torch");
    let b = spawn("bergamot wheel");
    let a = a.wait_with_output().unwrap();
    let b = b.wait_with_output().unwrap();
    assert!(
        a.status.success() && b.status.success(),
        "a: {}\nb: {}",
        String::from_utf8_lossy(&a.stderr),
        String::from_utf8_lossy(&b.stderr)
    );
    let ra: serde_json::Value = serde_json::from_slice(&a.stdout).unwrap();
    let rb: serde_json::Value = serde_json::from_slice(&b.stdout).unwrap();
    let sa = ra["sessions"][0]["best"]["short_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let sb = rb["sessions"][0]["best"]["short_id"]
        .as_str()
        .unwrap()
        .to_owned();
    for (short, expected) in [(&sa, "one-process"), (&sb, "two-process")] {
        let o = env.jld_in(&project, &["context", short, "--json"]).code(0);
        let ctx: serde_json::Value = serde_json::from_str(&o.out).unwrap();
        assert_eq!(ctx["session"]["id"], expected, "{}", o.out);
    }
}
