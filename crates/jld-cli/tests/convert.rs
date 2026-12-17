//! Drives `jld convert` with isolated HOME / CODEX_HOME / CLAUDE_CONFIG_DIR.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use tempfile::TempDir;

const FIXTURE: &str = include_str!("../../jld-convert/tests/fixtures/codex/session-a.jsonl");
const SESSION_ID: &str = "0199aaaa-1111-7000-8000-000000000001";
const TARGET_ID: &str = "22222222-3333-4444-5555-666666666666";

struct Env {
    dir: TempDir,
    home: PathBuf,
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
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let codex = home.join(".codex");
        let claude = home.join(".claude");
        fs::create_dir_all(codex.join("sessions/2026/11/02")).unwrap();
        fs::create_dir_all(claude.join("projects/-work-demo")).unwrap();
        fs::write(
            codex.join(format!(
                "sessions/2026/11/02/rollout-2026-11-02T10-00-00-{SESSION_ID}.jsonl"
            )),
            FIXTURE,
        )
        .unwrap();
        fs::write(
            codex.join("session_index.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "id": SESSION_ID,
                    "thread_name": "Fix migration lock",
                    "updated_at": "2026-11-02T10:05:00.000Z"
                })
            ),
        )
        .unwrap();
        // A local Claude Code session lets the converter sample the installed format version.
        fs::write(
            claude.join("projects/-work-demo/aaaaaaaa-0000-4000-8000-000000000001.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "user",
                    "version": "2.9.9",
                    "message": {"role": "user", "content": "hi"},
                    "sessionId": "aaaaaaaa-0000-4000-8000-000000000001"
                })
            ),
        )
        .unwrap();
        Env { dir, home }
    }

    fn jld(&self, args: &[&str]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_jld"));
        c.args(args)
            .current_dir(self.dir.path())
            .env("HOME", &self.home)
            .env("CODEX_HOME", self.home.join(".codex"))
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env("PI_CODING_AGENT_DIR", self.home.join(".pi/agent"))
            .env("XDG_CONFIG_HOME", self.dir.path().join("config"))
            .env("XDG_CACHE_HOME", self.dir.path().join("cache"));
        let o = c.output().unwrap();
        Output {
            code: o.status.code().unwrap(),
            out: String::from_utf8(o.stdout).unwrap(),
            err: String::from_utf8(o.stderr).unwrap(),
        }
    }
}

#[test]
fn convert_json_writes_a_checked_claude_code_session() {
    let env = Env::new();
    let o = env
        .jld(&[
            "convert",
            "migration lock",
            "--session-id",
            TARGET_ID,
            "--json",
        ])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert_eq!(report["from"], "codex");
    assert_eq!(report["to"], "claude-code");
    assert_eq!(report["source"]["id"], SESSION_ID);
    assert_eq!(report["source"]["title"], "Fix migration lock");
    assert_eq!(report["target"]["written"], true);
    assert_eq!(report["target"]["session_id"], TARGET_ID);
    assert_eq!(report["check"]["valid"], true);
    assert_eq!(report["check"]["profile_source"], "local-sessions");
    assert_eq!(report["check"]["detected_version"], "2.9.9");
    assert_eq!(report["check"]["roundtrip"]["tool_calls"], 2);
    assert_eq!(report["converted"]["user_messages"], 2);
    assert_eq!(report["converted"]["tool_results"], 2);

    let path = env
        .home
        .join(".claude/projects/-work-demo")
        .join(format!("{TARGET_ID}.jsonl"));
    assert_eq!(report["target"]["path"], path.display().to_string());
    assert!(path.is_file());
    let text = fs::read_to_string(&path).unwrap();
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["type"], "ai-title");
    assert!(lines.iter().any(|l| l["type"] == "assistant"));
    assert!(
        lines.iter().any(
            |l| l["type"] == "user" && l["message"]["content"] == "Apply the chunked backfill."
        )
    );
    assert!(!text.contains("PLANTED_THINKING"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn list_dry_run_stdout_and_out_dir() {
    let env = Env::new();
    let o = env.jld(&["convert", "--list", "--json"]).code(0);
    let list: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert!(list.is_array());
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], SESSION_ID);

    let o = env
        .jld(&[
            "convert",
            "migration lock",
            "--session-id",
            TARGET_ID,
            "--dry-run",
        ])
        .code(0);
    assert!(o.out.contains("Would     write"), "{}", o.out);
    assert!(o.out.contains("claude-code 2.9.9"), "{}", o.out);
    assert!(o.out.contains("valid"), "{}", o.out);
    assert!(
        !env.home
            .join(".claude/projects/-work-demo")
            .join(format!("{TARGET_ID}.jsonl"))
            .exists()
    );

    let o = env
        .jld(&[
            "convert",
            "migration lock",
            "--session-id",
            TARGET_ID,
            "--stdout",
        ])
        .code(0);
    let lines: Vec<serde_json::Value> = o
        .out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(lines.len() > 5);
    assert!(lines.iter().all(|l| l["type"].is_string()));
    assert!(o.err.contains("converted"), "{}", o.err);
    assert!(
        !env.home
            .join(".claude/projects/-work-demo")
            .join(format!("{TARGET_ID}.jsonl"))
            .exists()
    );

    let out_dir = env.dir.path().join("converted");
    let o = env
        .jld(&[
            "convert",
            "migration lock",
            "--session-id",
            TARGET_ID,
            "--out",
            out_dir.to_str().unwrap(),
        ])
        .code(0);
    assert!(o.out.contains("Wrote"), "{}", o.out);
    assert!(out_dir.join(format!("{TARGET_ID}.jsonl")).is_file());
}

#[test]
fn convert_errors_have_clear_messages_and_exit_codes() {
    let env = Env::new();
    let o = env
        .jld(&["convert", "migration lock", "--to", "not-a-format"])
        .code(2);
    assert!(o.err.contains("unknown session format"), "{}", o.err);

    let o = env
        .jld(&["convert", "migration lock", "--session-id", "nope"])
        .code(2);
    assert!(o.err.contains("not a valid UUID"), "{}", o.err);

    let o = env.jld(&["convert", "zzzz-nothing"]).code(3);
    assert!(o.err.contains("no session"), "{}", o.err);

    env.jld(&["convert", "migration lock", "--session-id", TARGET_ID])
        .code(0);
    let o = env
        .jld(&["convert", "migration lock", "--session-id", TARGET_ID])
        .code(2);
    assert!(o.err.contains("--force"), "{}", o.err);
}

fn write_jsonl(path: &std::path::Path, values: &[serde_json::Value]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = values
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(path, text).unwrap();
}

#[test]
fn directory_driven_conversion_claude_code_to_pi() {
    let env = Env::new();
    let src = env.dir.path().join("claude-src");
    write_jsonl(
        &src.join("-work-demo/c1.jsonl"),
        &[
            serde_json::json!({"type":"ai-title","aiTitle":"Migration lock","sessionId":"c1"}),
            serde_json::json!({
                "parentUuid":null,"isSidechain":false,"type":"user",
                "message":{"role":"user","content":"Run the migration"},
                "uuid":"u0","timestamp":"2026-12-10T10:00:00.000Z",
                "cwd":"/work/demo","sessionId":"c1","version":"2.9.9"
            }),
            serde_json::json!({
                "parentUuid":"u0","isSidechain":false,"type":"assistant",
                "message":{"role":"assistant","content":[{"type":"text","text":"Running it now."}],"model":"claude-sonnet-4"},
                "uuid":"u1","timestamp":"2026-12-10T10:00:01.000Z",
                "cwd":"/work/demo","sessionId":"c1","version":"2.9.9"
            }),
        ],
    );
    let dest = env.dir.path().join("pi-src");
    write_jsonl(
        &dest.join("--work-other--/old.jsonl"),
        &[
            serde_json::json!({"type":"session","version":3,"id":"old","timestamp":"2026-11-01T09:00:00.000Z","cwd":"/work/other"}),
            serde_json::json!({"type":"model_change","id":"mc1","parentId":null,"timestamp":"2026-11-01T09:00:00.100Z","provider":"zai","modelId":"glm-test"}),
            serde_json::json!({
                "type":"message","id":"m1","parentId":"mc1","timestamp":"2026-11-01T09:00:01.000Z",
                "message":{"role":"user","content":[{"type":"text","text":"old"}],"timestamp":1793523601000u64}
            }),
        ],
    );

    let o = env
        .jld(&[
            "convert",
            "--source",
            src.to_str().unwrap(),
            "--dest",
            dest.to_str().unwrap(),
            "Migration lock",
            "--session-id",
            TARGET_ID,
            "--json",
        ])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert_eq!(report["from"], "claude-code");
    assert_eq!(report["to"], "pi");
    assert_eq!(report["source_schema"]["format"], "claude-code");
    assert_eq!(report["target_schema"]["format"], "pi");
    assert_eq!(report["check"]["valid"], true);
    assert_eq!(report["converted"]["user_messages"], 1);
    let path = dest
        .join("--work-demo--")
        .join(format!("2026-12-10T10-00-00-000Z_{TARGET_ID}.jsonl"));
    assert_eq!(report["target"]["path"], path.display().to_string());
    assert!(path.is_file());
    let lines: Vec<serde_json::Value> = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["type"], "session");
    assert!(lines.iter().any(|l| l["message"]["role"] == "assistant"));

    // Aliases --from-dir / --to-dir list and dry-run the same source/destination schemas.
    let o = env
        .jld(&[
            "convert",
            "--from-dir",
            src.to_str().unwrap(),
            "--list",
            "--json",
        ])
        .code(0);
    let list: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], "c1");

    let o = env
        .jld(&[
            "convert",
            "--from-dir",
            src.to_str().unwrap(),
            "--to-dir",
            dest.to_str().unwrap(),
            "Migration lock",
            "--session-id",
            TARGET_ID,
            "--dry-run",
        ])
        .code(0);
    assert!(o.out.contains("Schema    source claude-code"), "{}", o.out);
    assert!(o.out.contains("target pi"), "{}", o.out);
    assert!(o.out.contains("Would     write"), "{}", o.out);
}

#[test]
fn migrate_command_copies_codex_session_to_pi_and_claude_code() {
    let env = Env::new();
    let pi_id = "77777777-8888-4999-8aaa-bbbbbbbbbbbb";
    let o = env
        .jld(&[
            "migrate",
            "migration lock",
            "--from",
            "codex",
            "--to",
            "pi",
            "--session-id",
            pi_id,
            "--json",
        ])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert_eq!(report["from"], "codex");
    assert_eq!(report["to"], "pi");
    assert_eq!(report["target"]["written"], true);
    assert_eq!(report["check"]["valid"], true);
    let pi_path = env
        .home
        .join(".pi/agent/sessions/--work-demo--")
        .join(format!("2026-11-02T10-00-00-000Z_{pi_id}.jsonl"));
    assert_eq!(report["target"]["path"], pi_path.display().to_string());
    assert!(pi_path.is_file());

    let claude_id = "88888888-9999-4aaa-8bbb-cccccccccccc";
    let o = env
        .jld(&[
            "migrate",
            "migration lock",
            "--from",
            "codex",
            "--to",
            "claude-code",
            "--session-id",
            claude_id,
            "--json",
        ])
        .code(0);
    let report: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert_eq!(report["from"], "codex");
    assert_eq!(report["to"], "claude-code");
    let claude_path = env
        .home
        .join(".claude/projects/-work-demo")
        .join(format!("{claude_id}.jsonl"));
    assert_eq!(report["target"]["path"], claude_path.display().to_string());
    assert!(claude_path.is_file());
    let lines: Vec<serde_json::Value> = fs::read_to_string(&claude_path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines[0]["type"], "ai-title");
}
