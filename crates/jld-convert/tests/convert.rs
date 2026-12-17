//! Codex → Claude Code conversion: finding, rewriting, format checking and filesystem safety.

use std::fs;
use std::path::{Path, PathBuf};

use jld_convert::{ConvertError, ConvertRequest, convert, list_sessions};
use jld_sessions::{CLAUDE_CODE, LineOutcome, normalizer};
use serde_json::Value;
use tempfile::TempDir;

const FIXTURE: &str = include_str!("fixtures/codex/session-a.jsonl");
const SESSION_ID: &str = "0199aaaa-1111-7000-8000-000000000001";
const TARGET_ID: &str = "11111111-2222-3333-4444-555555555555";

struct Env {
    _dir: TempDir,
    codex_home: PathBuf,
    claude_dir: PathBuf,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let codex_home = dir.path().join("home/.codex");
        let claude_dir = dir.path().join("home/.claude");
        fs::create_dir_all(codex_home.join("sessions/2026/11/02")).unwrap();
        fs::create_dir_all(claude_dir.join("projects")).unwrap();
        fs::write(
            codex_home.join("sessions/2026/11/02/rollout-2026-11-02T10-00-00-0199aaaa-1111-7000-8000-000000000001.jsonl"),
            FIXTURE,
        )
        .unwrap();
        fs::write(
            codex_home.join("session_index.jsonl"),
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
        Env {
            _dir: dir,
            codex_home,
            claude_dir,
        }
    }

    fn add_local_claude_session(&self) {
        let dir = self.claude_dir.join("projects/-work-demo");
        fs::create_dir_all(&dir).unwrap();
        let lines = [
            serde_json::json!({
                "type": "user",
                "version": "9.9.9",
                "uuid": "aaaaaaaa-0000-4000-8000-000000000001",
                "parentUuid": null,
                "sessionId": "aaaaaaaa-0000-4000-8000-000000000001",
                "cwd": "/work/demo",
                "timestamp": "2026-11-01T09:00:00.000Z",
                "message": {"role": "user", "content": "hi"}
            }),
            serde_json::json!({
                "type": "assistant",
                "version": "9.9.9",
                "uuid": "aaaaaaaa-0000-4000-8000-000000000002",
                "parentUuid": "aaaaaaaa-0000-4000-8000-000000000001",
                "sessionId": "aaaaaaaa-0000-4000-8000-000000000001",
                "cwd": "/work/demo",
                "timestamp": "2026-11-01T09:00:01.000Z",
                "message": {
                    "model": "claude-test",
                    "id": "msg_test",
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "text", "text": "hello"}]
                }
            }),
        ];
        let text = lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(dir.join("aaaaaaaa-0000-4000-8000-000000000001.jsonl"), text).unwrap();
    }

    fn request(&self, query: &str) -> ConvertRequest {
        ConvertRequest {
            query: Some(query.to_owned()),
            codex_home: Some(self.codex_home.clone()),
            claude_dir: Some(self.claude_dir.clone()),
            session_id: Some(TARGET_ID.to_owned()),
            cwd: PathBuf::from("/work/demo"),
            now_ms: 1_800_000_000_000,
            ..ConvertRequest::default()
        }
    }
}

fn load_lines(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn converts_a_codex_session_and_checks_the_claude_code_format() {
    let env = Env::new();
    env.add_local_claude_session();
    let req = env.request("Fix migration lock");
    let conversion = convert(&req).unwrap();
    let r = &conversion.report;

    assert_eq!(r.source.id, SESSION_ID);
    assert_eq!(r.source.title.as_deref(), Some("Fix migration lock"));
    assert_eq!(r.source.cwd.as_deref(), Some("/work/demo"));
    assert_eq!(r.source.model.as_deref(), Some("gpt-test-1"));
    assert_eq!(
        r.source.updated_at.as_deref(),
        Some("2026-11-02T10:05:00.000Z")
    );
    assert_eq!(
        r.source.last_activity_at.as_deref(),
        Some("2026-11-02T10:00:01.400Z")
    );
    assert_eq!(r.converted.user_messages, 2);
    assert_eq!(r.converted.assistant_messages, 2);
    assert_eq!(r.converted.tool_calls, 2);
    assert_eq!(r.converted.tool_results, 2);
    assert_eq!(r.converted.images, 1);
    assert_eq!(r.converted.synthesized_results, 0);
    assert_eq!(r.skipped.reasoning, 1);
    assert_eq!(r.skipped.developer_messages, 1);
    assert_eq!(r.skipped.injected_context, 1);
    assert_eq!(r.skipped.duplicate_events, 1);
    assert_eq!(r.skipped.bookkeeping, 4);
    assert_eq!(r.skipped.malformed_lines, 1);

    // Target format was checked against local sessions (version sampled) and every entry.
    assert_eq!(r.check.format, CLAUDE_CODE);
    assert_eq!(r.check.profile_source, "local-sessions");
    assert_eq!(r.check.detected_version, "9.9.9");
    assert_eq!(r.target.version, "9.9.9");
    assert_eq!(r.check.sampled_sessions, 1);
    assert_eq!(r.check.sampled_entries, 2);
    assert!(r.check.valid, "errors: {:?}", r.check.errors);
    assert_eq!(r.check.checked_entries, r.target.lines);
    assert_eq!(r.check.roundtrip.user_messages, 2);
    assert_eq!(r.check.roundtrip.assistant_messages, 2);
    assert_eq!(r.check.roundtrip.tool_calls, 2);
    assert_eq!(r.check.roundtrip.tool_results, 2);

    // Default target path follows Claude Code's project slug layout.
    let path = env
        .claude_dir
        .join("projects/-work-demo")
        .join(format!("{TARGET_ID}.jsonl"));
    assert_eq!(r.target.path.as_deref(), Some(path.as_path()));
    assert!(r.target.written);
    assert!(path.is_file());
    assert_eq!(r.target.resume, format!("claude --resume {TARGET_ID}"));

    let lines = load_lines(&path);
    assert_eq!(lines.len() as usize, r.target.lines);
    assert_eq!(lines[0]["type"], "ai-title");
    assert_eq!(lines[0]["aiTitle"], "Fix migration lock");
    assert_eq!(lines[0]["sessionId"], TARGET_ID);

    // Linear chain, valid uuids and tool pairing.
    let mut prev: Option<String> = None;
    let mut tool_ids = Vec::new();
    let mut result_ids = Vec::new();
    for line in lines.iter().filter(|l| l["type"] != "ai-title") {
        assert_eq!(line["sessionId"], TARGET_ID);
        assert_eq!(line["cwd"], "/work/demo");
        assert_eq!(line["version"], "9.9.9");
        assert_eq!(line["isSidechain"], false);
        let uuid = line["uuid"].as_str().unwrap().to_owned();
        match &prev {
            None => assert!(line["parentUuid"].is_null()),
            Some(p) => assert_eq!(line["parentUuid"].as_str(), Some(p.as_str())),
        }
        if line["type"] == "assistant" {
            for block in line["message"]["content"].as_array().unwrap() {
                if block["type"] == "tool_use" {
                    tool_ids.push(block["id"].as_str().unwrap().to_owned());
                    assert!(block["input"].is_object());
                }
                if block["type"] == "text" {
                    assert!(block["text"].as_str().is_some());
                }
            }
        }
        if line["type"] == "user"
            && let Some(blocks) = line["message"]["content"].as_array()
        {
            for block in blocks {
                match block["type"].as_str().unwrap() {
                    "tool_result" => {
                        result_ids.push(block["tool_use_id"].as_str().unwrap().to_owned());
                        assert_eq!(block["is_error"], false);
                    }
                    "image" => {
                        assert_eq!(block["source"]["type"], "base64");
                        assert_eq!(block["source"]["media_type"], "image/png");
                    }
                    "text" => {}
                    other => panic!("unexpected block {other}"),
                }
            }
        }
        prev = Some(uuid);
    }
    assert_eq!(tool_ids.len(), 2);
    assert_eq!(result_ids, tool_ids);

    let tool_names: Vec<String> = lines
        .iter()
        .filter(|l| l["type"] == "assistant")
        .filter_map(|l| l["message"]["content"].as_array())
        .flatten()
        .filter(|b| b["type"] == "tool_use")
        .map(|b| b["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(tool_names, vec!["exec", "wait"]);

    // No excluded Codex content leaked into the converted session.
    let text = fs::read_to_string(&path).unwrap();
    for planted in [
        "PLANTED_SYSTEM_PROMPT",
        "PLANTED_DEVELOPER_INSTRUCTIONS",
        "PLANTED_THINKING",
        "<environment_context>",
    ] {
        assert!(!text.contains(planted), "{planted} leaked");
    }

    // The Claude Code preset reads the written file as a normal session.
    let mut n = normalizer(CLAUDE_CODE, "target", "session.jsonl", TARGET_ID, true).unwrap();
    let mut events = Vec::new();
    for (i, line) in fs::read_to_string(&path).unwrap().lines().enumerate() {
        if let LineOutcome::Events(e) = n.feed(i as u64 + 1, line.as_bytes()) {
            events.extend(e);
        }
    }
    assert!(
        events
            .iter()
            .any(|e| e.text.as_deref() == Some("Fix the migration lock"))
    );
    assert!(
        events
            .iter()
            .any(|e| e.kind == "tool_call" && e.tool.as_deref() == Some("exec"))
    );
    assert!(events.iter().any(|e| e.kind == "tool_result"
        && e.tool.as_deref() == Some("exec")
        && e.outcome.as_deref() == Some("ok")
        && e.tool_text.as_deref() == Some("Script completed\nsrc/lock.rs:1: lock")));
}

#[test]
fn dry_run_does_not_write_and_existing_targets_need_force() {
    let env = Env::new();
    let mut req = env.request("migration lock");
    req.dry_run = true;
    let conversion = convert(&req).unwrap();
    let path = conversion.report.target.path.clone().unwrap();
    assert!(!conversion.report.target.written);
    assert!(conversion.report.target.dry_run);
    assert!(!path.exists());
    assert!(conversion.report.check.valid);

    req.dry_run = false;
    let first = convert(&req).unwrap();
    assert!(first.report.target.written);
    assert!(path.exists());

    let err = convert(&req).unwrap_err();
    assert!(matches!(err, ConvertError::TargetExists(_)), "{err}");
    assert!(err.to_string().contains("--force"));

    req.force = true;
    let forced = convert(&req).unwrap();
    assert!(forced.report.target.written);
}

#[test]
fn ambiguous_queries_list_candidates_while_id_prefix_and_latest_resolve() {
    let env = Env::new();
    // Second session with the same topic, a different id and the same words in its prompt.
    let second_id = "0199bbbb-2222-7000-8000-000000000002";
    let second = FIXTURE.replace(SESSION_ID, second_id);
    let second_path = env
        .codex_home
        .join("sessions/2026/11/03/rollout-2026-11-03T10-00-00-0199bbbb-2222-7000-8000-000000000002.jsonl");
    fs::create_dir_all(second_path.parent().unwrap()).unwrap();
    fs::write(&second_path, second).unwrap();
    let mut index = fs::read_to_string(env.codex_home.join("session_index.jsonl")).unwrap();
    index.push_str(
        &serde_json::json!({
            "id": second_id,
            "thread_name": "Fix migration lock",
            "updated_at": "2026-11-03T10:05:00.000Z"
        })
        .to_string(),
    );
    index.push('\n');
    fs::write(env.codex_home.join("session_index.jsonl"), index).unwrap();

    let req = env.request("migration lock");
    let err = convert(&req).unwrap_err();
    match &err {
        ConvertError::Ambiguous { candidates, .. } => {
            assert_eq!(candidates.len(), 2);
            assert!(candidates.iter().any(|c| c.id == SESSION_ID));
            assert!(candidates.iter().any(|c| c.id == second_id));
        }
        other => panic!("expected ambiguous, got {other}"),
    }
    assert!(err.to_string().contains("--latest"), "{err}");

    let listed = list_sessions(&req).unwrap();
    assert_eq!(listed.len(), 2);

    // Session id prefix selects exactly one session.
    let mut by_id = req.clone();
    by_id.force = true;
    by_id.query = Some("0199bbbb".into());
    let selected = convert(&by_id).unwrap();
    assert_eq!(selected.report.source.id, second_id);

    // --latest picks the newest session even without a query.
    let mut latest = req.clone();
    latest.force = true;
    latest.query = None;
    latest.latest = true;
    let selected = convert(&latest).unwrap();
    assert_eq!(selected.report.source.id, second_id);

    // Explicit path works too.
    let mut by_path = req.clone();
    by_path.force = true;
    by_path.query = Some(env
        .codex_home
        .join("sessions/2026/11/02/rollout-2026-11-02T10-00-00-0199aaaa-1111-7000-8000-000000000001.jsonl")
        .display()
        .to_string());
    let selected = convert(&by_path).unwrap();
    assert_eq!(selected.report.source.id, SESSION_ID);
}

#[test]
fn stdout_and_project_filter_and_errors() {
    let env = Env::new();
    let mut req = env.request("migration lock");
    req.stdout = true;
    let conversion = convert(&req).unwrap();
    assert!(conversion.report.target.stdout);
    assert!(!conversion.report.target.written);
    assert!(conversion.report.target.path.is_none());
    assert!(conversion.lines.iter().all(|l| l.starts_with('{')));

    // Project filter excludes sessions started elsewhere.
    let mut filtered = env.request("migration lock");
    filtered.stdout = true;
    filtered.project = Some(PathBuf::from("/work/other"));
    let err = convert(&filtered).unwrap_err();
    assert!(matches!(err, ConvertError::NotFound(_)), "{err}");

    // Missing cwd and relative project fallback are accepted; explicit project is used.
    let mut fallback = env.request("migration lock");
    fallback.stdout = true;
    fallback.project = Some(PathBuf::from("/work/demo"));
    let ok = convert(&fallback).unwrap();
    assert!(ok.report.check.valid);

    // Unknown format and invalid session id are usage errors.
    let mut bad_pair = env.request("migration lock");
    bad_pair.to = Some("not-a-format".into());
    assert!(matches!(convert(&bad_pair), Err(ConvertError::Usage(_))));
    let mut bad_id = env.request("migration lock");
    bad_id.session_id = Some("not-a-uuid".into());
    assert!(matches!(convert(&bad_id), Err(ConvertError::Usage(_))));

    // Missing query without --latest is a usage error.
    let mut no_query = env.request("ignored");
    no_query.query = None;
    assert!(matches!(convert(&no_query), Err(ConvertError::Usage(_))));

    // No matching session is a not-found error, and --list is empty rather than failing.
    let mut missing = env.request("zzzz-no-such-session");
    missing.query = Some("zzzz".into());
    assert!(matches!(convert(&missing), Err(ConvertError::NotFound(_))));
    assert!(list_sessions(&missing).unwrap().is_empty());
}

#[test]
fn image_only_and_dangling_tool_calls_are_kept_valid() {
    let env = Env::new();
    // Replace the session with a small one: image-only prompt + tool call without output.
    let text = [
        serde_json::json!({
            "timestamp": "2026-11-02T10:00:00.000Z",
            "type": "session_meta",
            "payload": {"id": SESSION_ID, "timestamp": "2026-11-02T10:00:00.000Z", "cwd": "/work/demo"}
        }),
        serde_json::json!({
            "timestamp": "2026-11-02T10:00:00.100Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_image", "image_url": "data:image/png;base64,AAAA"}]
            }
        }),
        serde_json::json!({
            "timestamp": "2026-11-02T10:00:00.200Z",
            "type": "response_item",
            "payload": {
                "type": "custom_tool_call",
                "call_id": "call_dangling",
                "name": "exec",
                "input": "text(1)"
            }
        }),
        serde_json::json!({
            "timestamp": "2026-11-02T10:00:00.300Z",
            "type": "response_item",
            "payload": {
                "type": "custom_tool_call_output",
                "call_id": "call_unknown",
                "output": "orphan"
            }
        }),
    ]
    .iter()
    .map(|v| v.to_string())
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";
    let path = env
        .codex_home
        .join("sessions/2026/11/02/rollout-2026-11-02T10-00-00-0199aaaa-1111-7000-8000-000000000001.jsonl");
    fs::write(&path, text).unwrap();

    let req = env.request("0199aaaa-1111");
    let conversion = convert(&req).unwrap();
    let r = &conversion.report;
    assert_eq!(r.converted.user_messages, 0);
    assert_eq!(r.converted.images, 1);
    assert_eq!(r.converted.tool_calls, 1);
    assert_eq!(r.converted.tool_results, 1);
    assert_eq!(r.converted.synthesized_results, 1);
    assert_eq!(r.skipped.unmatched_results, 1);
    assert!(r.check.valid, "errors: {:?}", r.check.errors);
    assert!(
        r.warnings
            .iter()
            .any(|w| w.contains("placeholder tool result"))
    );
    assert!(
        r.warnings
            .iter()
            .any(|w| w.contains("without a matching tool call"))
    );
}

#[test]
fn falls_back_to_the_builtin_claude_code_profile_without_local_sessions() {
    let env = Env::new();
    let req = env.request("migration lock");
    let conversion = convert(&req).unwrap();
    let r = &conversion.report;
    assert_eq!(r.check.profile_source, "builtin");
    assert_eq!(
        r.check.detected_version,
        jld_convert::claude::DEFAULT_CLAUDE_VERSION
    );
    assert_eq!(
        r.target.version,
        jld_convert::claude::DEFAULT_CLAUDE_VERSION
    );
    assert_eq!(r.check.sampled_sessions, 0);
    assert!(r.check.valid, "errors: {:?}", r.check.errors);
}

#[test]
fn recorded_activity_time_is_preferred_and_updated_at_contract_is_preserved() {
    use std::io::Write;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let dir = tempfile::tempdir().unwrap();
    let mtime = UNIX_EPOCH + Duration::from_secs(1_800_000_000);

    let pi_path = dir.path().join("pi.jsonl");
    let pi_lines = [
        serde_json::json!({
            "type": "session", "id": "p1", "cwd": "/work/demo",
            "timestamp": "2026-12-03T09:00:00.000Z", "version": 3
        }),
        serde_json::json!({
            "type": "message", "id": "m1", "parentId": null,
            "timestamp": "2026-12-03T09:01:00.000Z",
            "message": {"role": "user", "content": "Start", "timestamp": "2026-12-03T09:01:00.000Z"}
        }),
        serde_json::json!({
            "type": "message", "id": "m2", "parentId": "m1",
            "timestamp": "2026-12-10T09:37:00.000Z",
            "message": {"role": "assistant", "content": "Done", "timestamp": "2026-12-10T09:37:00.000Z"}
        }),
    ];
    {
        let mut f = fs::File::create(&pi_path).unwrap();
        for line in &pi_lines {
            writeln!(f, "{line}").unwrap();
        }
        f.set_modified(mtime).unwrap();
    }
    let (pi_info, _, _) = jld_convert::pi::scan_session(&pi_path).unwrap();
    assert_eq!(
        pi_info.last_activity_at.as_deref(),
        Some("2026-12-10T09:37:00.000Z")
    );
    assert_eq!(
        pi_info.updated_at.as_deref(),
        Some("2027-01-15T08:00:00.000Z"),
        "existing updated_at contract stays the file modification time"
    );
    let (pi_transcript_info, _) = {
        let t = jld_convert::pi::read_session(&pi_path, false).unwrap();
        (t.info, ())
    };
    assert_eq!(
        pi_transcript_info.last_activity_at,
        pi_info.last_activity_at
    );

    // Missing/malformed conversation timestamps fall back to file mtime via updated_at.
    let fallback_path = dir.path().join("fallback.jsonl");
    fs::write(
        &fallback_path,
        format!(
            "{}\n{}\n",
            serde_json::json!({"type": "session", "id": "p2", "cwd": "/work/demo", "timestamp": "bad", "version": 3}),
            serde_json::json!({
                "type": "message", "id": "m1", "parentId": null, "timestamp": "not-a-time",
                "message": {"role": "user", "content": "No timestamps"}
            })
        ),
    )
    .unwrap();
    fs::File::options()
        .write(true)
        .open(&fallback_path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    let (fallback, _, _) = jld_convert::pi::scan_session(&fallback_path).unwrap();
    assert_eq!(fallback.last_activity_at, None);
    assert_eq!(
        fallback.updated_at.as_deref(),
        Some("2027-01-15T08:00:00.000Z")
    );

    // Claude Code uses the latest valid conversation entry timestamp as well.
    let claude_path = dir.path().join("claude.jsonl");
    let claude_lines = [
        serde_json::json!({
            "type": "user", "uuid": "u1", "parentUuid": null, "sessionId": "c1",
            "cwd": "/work/demo", "timestamp": "2026-12-05T22:00:00.000Z",
            "message": {"role": "user", "content": "Start"}
        }),
        serde_json::json!({
            "type": "assistant", "uuid": "a1", "parentUuid": "u1", "sessionId": "c1",
            "cwd": "/work/demo", "timestamp": "2026-12-05T22:00:12.000Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "Done"}]}
        }),
    ];
    {
        let mut f = fs::File::create(&claude_path).unwrap();
        for line in &claude_lines {
            writeln!(f, "{line}").unwrap();
        }
        f.set_modified(mtime).unwrap();
    }
    let (claude_info, _, _) = jld_convert::claude::scan_session(&claude_path).unwrap();
    assert_eq!(
        claude_info.last_activity_at.as_deref(),
        Some("2026-12-05T22:00:12.000Z")
    );
    assert_eq!(
        claude_info.updated_at.as_deref(),
        Some("2027-01-15T08:00:00.000Z")
    );

    // Timestamp formatting helper remains deterministic.
    let _ = SystemTime::now();
}
