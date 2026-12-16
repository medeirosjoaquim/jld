//! General directory/schema-driven conversion tests: Claude Code ↔ pi, generic inferred
//! schemas, Codex destination, and destination inference errors.

use std::fs;
use std::path::PathBuf;

use jld_convert::{ConvertError, ConvertRequest, convert};
use serde_json::{Value, json};
use tempfile::TempDir;

const TARGET_ID: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

fn write_jsonl(path: &std::path::Path, values: &[Value]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = values
        .iter()
        .map(|v| serde_json::to_string(v).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(path, text).unwrap();
}

fn read_lines(path: &std::path::Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

struct Env {
    dir: TempDir,
}

impl Env {
    fn new() -> Env {
        Env {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn req(&self, source: PathBuf, dest: PathBuf, query: &str) -> ConvertRequest {
        ConvertRequest {
            query: Some(query.to_owned()),
            source_dir: Some(source),
            dest_dir: Some(dest),
            session_id: Some(TARGET_ID.to_owned()),
            cwd: PathBuf::from("/work/demo"),
            now_ms: 1_900_000_000_000,
            ..ConvertRequest::default()
        }
    }
}

fn claude_session(title: &str) -> Vec<Value> {
    vec![
        json!({"type":"ai-title","aiTitle":title,"sessionId":"c1"}),
        json!({
            "parentUuid": null, "isSidechain": false, "type": "user",
            "message": {"role":"user","content":"Run the migration"},
            "uuid": "u0", "timestamp": "2026-12-10T10:00:00.000Z",
            "cwd": "/work/demo", "sessionId": "c1", "version": "2.9.9"
        }),
        json!({
            "parentUuid": "u0", "isSidechain": false, "type": "assistant",
            "message": {
                "role":"assistant",
                "content":[
                    {"type":"thinking","thinking":"PLANTED_THINKING"},
                    {"type":"text","text":"Running it now."},
                    {"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"echo hi"}}
                ],
                "model":"claude-sonnet-4"
            },
            "uuid": "u1", "timestamp": "2026-12-10T10:00:01.000Z",
            "cwd": "/work/demo", "sessionId": "c1", "version": "2.9.9"
        }),
        json!({
            "parentUuid": "u1", "isSidechain": false, "type": "user",
            "message": {"role":"user","content":[
                {"type":"tool_result","tool_use_id":"toolu_1","content":"hi","is_error":false}
            ]},
            "uuid": "u2", "timestamp": "2026-12-10T10:00:02.000Z",
            "cwd": "/work/demo", "sessionId": "c1", "version": "2.9.9"
        }),
        json!({
            "parentUuid": "u2", "isSidechain": false, "type": "assistant",
            "message": {"role":"assistant","content":[{"type":"text","text":"Done."}],"model":"claude-sonnet-4"},
            "uuid": "u3", "timestamp": "2026-12-10T10:00:03.000Z",
            "cwd": "/work/demo", "sessionId": "c1", "version": "2.9.9"
        }),
    ]
}

fn pi_sample_session() -> Vec<Value> {
    vec![
        json!({"type":"session","version":3,"id":"old-pi","timestamp":"2026-11-01T09:00:00.000Z","cwd":"/work/other"}),
        json!({"type":"model_change","id":"mc1","parentId":null,"timestamp":"2026-11-01T09:00:00.100Z","provider":"zai","modelId":"glm-test"}),
        json!({"type":"thinking_level_change","id":"tl1","parentId":"mc1","timestamp":"2026-11-01T09:00:00.200Z","thinkingLevel":"high"}),
        json!({
            "type":"message","id":"m1","parentId":"tl1","timestamp":"2026-11-01T09:00:01.000Z",
            "message":{"role":"user","content":[{"type":"text","text":"old pi message"}],"timestamp":1793523601000u64}
        }),
    ]
}

#[test]
fn claude_code_directory_to_pi_directory_inferred() {
    let env = Env::new();
    let src = env.dir.path().join("claude-projects");
    write_jsonl(
        &src.join("-work-demo/c1.jsonl"),
        &claude_session("Migration lock"),
    );
    let dest = env.dir.path().join("pi-sessions");
    // Existing pi session teaches the destination schema, version, layout and active model.
    write_jsonl(&dest.join("--work-other--/old.jsonl"), &pi_sample_session());

    let req = env.req(src.clone(), dest.clone(), "Migration lock");
    let conversion = convert(&req).unwrap();
    let r = &conversion.report;
    assert_eq!(r.from, "claude-code");
    assert_eq!(r.to, "pi");
    assert_eq!(r.source_schema.format, "claude-code");
    assert_eq!(r.source_schema.source, "inferred");
    assert_eq!(r.target_schema.format, "pi");
    assert_eq!(r.target_schema.source, "inferred");
    assert_eq!(r.source.title.as_deref(), Some("Migration lock"));
    assert_eq!(r.converted.user_messages, 1);
    assert_eq!(r.converted.assistant_messages, 2);
    assert_eq!(r.converted.tool_calls, 1);
    assert_eq!(r.converted.tool_results, 1);
    assert_eq!(r.skipped.reasoning, 1);
    assert!(
        r.check.valid,
        "errors: {:?} {:?}",
        r.check.errors, r.check.roundtrip
    );
    assert_eq!(r.check.format, "pi");
    assert_eq!(r.check.detected_version, "3");
    assert_eq!(r.check.profile_source, "local-sessions");

    let path = dest
        .join("--work-demo--")
        .join(format!("2026-12-10T10-00-00-000Z_{TARGET_ID}.jsonl"));
    assert_eq!(r.target.path.as_deref(), Some(path.as_path()));
    assert!(path.is_file());
    assert_eq!(r.target.version, "3");

    let lines = read_lines(&path);
    assert_eq!(lines[0]["type"], "session");
    assert_eq!(lines[0]["id"], TARGET_ID);
    assert_eq!(lines[0]["cwd"], "/work/demo");
    assert_eq!(lines[0]["version"], 3);

    let messages: Vec<&Value> = lines.iter().filter(|l| l["type"] == "message").collect();
    let roles: Vec<&str> = messages
        .iter()
        .map(|l| l["message"]["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        vec!["user", "assistant", "assistant", "toolResult", "assistant"]
    );
    assert_eq!(
        messages[0]["message"]["content"][0]["text"],
        "Run the migration"
    );

    let tool_call = &messages[2]["message"]["content"][0];
    assert_eq!(tool_call["type"], "toolCall");
    assert_eq!(tool_call["name"], "bash");
    assert_eq!(tool_call["arguments"]["command"], "echo hi");
    let result = &messages[3]["message"];
    assert_eq!(result["toolCallId"], tool_call["id"]);
    assert_eq!(result["toolName"], "bash");
    assert_eq!(result["isError"], false);
    assert_eq!(result["content"][0]["text"], "hi");

    // The last model_change points pi at the model observed in the destination.
    let last_model = lines.iter().rfind(|l| l["type"] == "model_change").unwrap();
    assert_eq!(last_model["provider"], "zai");
    assert_eq!(last_model["modelId"], "glm-test");

    // Parent chain is linear and unique.
    let mut ids = std::collections::HashSet::new();
    let mut prev: Option<String> = None;
    for line in &lines[1..] {
        let id = line["id"].as_str().unwrap().to_owned();
        assert!(ids.insert(id.clone()), "duplicate id {id}");
        match &prev {
            None => assert!(line["parentId"].is_null()),
            Some(p) => assert_eq!(line["parentId"].as_str(), Some(p.as_str())),
        }
        prev = Some(id);
    }

    // No hidden reasoning or sample content leaked.
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("PLANTED_THINKING"));
    assert!(!text.contains("old pi message"));
}

#[test]
fn pi_directory_to_claude_code_directory_inferred() {
    let env = Env::new();
    let src = env.dir.path().join("pi-sessions");
    write_jsonl(
        &src.join("--work-demo--/2026-12-10T10-00-00-000Z_p1.jsonl"),
        &[
            json!({"type":"session","version":3,"id":"p1","timestamp":"2026-12-10T10:00:00.000Z","cwd":"/work/demo"}),
            json!({"type":"model_change","id":"mc1","parentId":null,"timestamp":"2026-12-10T10:00:00.100Z","provider":"zai","modelId":"glm-5"}),
            json!({"type":"message","id":"m1","parentId":"mc1","timestamp":"2026-12-10T10:00:01.000Z",
                "message":{"role":"user","content":[{"type":"text","text":"Why did the migration lock time out?"}],"timestamp":1796896801000u64}}),
            json!({"type":"message","id":"m2","parentId":"m1","timestamp":"2026-12-10T10:00:02.000Z",
                "message":{"role":"assistant","content":[
                    {"type":"thinking","thinking":"PLANTED_THINKING"},
                    {"type":"text","text":"Checking."},
                    {"type":"toolCall","id":"call1","name":"bash","arguments":{"command":"rg lock"}}
                ],"provider":"zai","model":"glm-5","timestamp":1796896802000u64}}),
            json!({"type":"message","id":"m3","parentId":"m2","timestamp":"2026-12-10T10:00:03.000Z",
                "message":{"role":"toolResult","toolCallId":"call1","toolName":"bash","isError":true,
                    "content":[{"type":"text","text":"error: locked"}],"timestamp":1796896803000u64}}),
            json!({"type":"message","id":"m4","parentId":"m3","timestamp":"2026-12-10T10:00:04.000Z",
                "message":{"role":"assistant","content":[{"type":"text","text":"The backfill held the lock."}],"provider":"zai","model":"glm-5","timestamp":1796896804000u64}}),
        ],
    );
    let dest = env.dir.path().join("claude-projects");
    // Existing Claude Code session under another project teaches target format/version/slug layout.
    write_jsonl(
        &dest.join("-work-other/sample.jsonl"),
        &claude_session("Old sample"),
    );

    let req = env.req(src, dest.clone(), "migration lock");
    let conversion = convert(&req).unwrap();
    let r = &conversion.report;
    assert_eq!(r.from, "pi");
    assert_eq!(r.to, "claude-code");
    assert_eq!(r.source_schema.format, "pi");
    assert_eq!(r.target_schema.format, "claude-code");
    assert_eq!(r.converted.user_messages, 1);
    assert_eq!(r.converted.assistant_messages, 2);
    assert_eq!(r.converted.tool_calls, 1);
    assert_eq!(r.converted.tool_results, 1);
    assert_eq!(r.skipped.reasoning, 1);
    assert!(
        r.check.valid,
        "errors: {:?} {:?}",
        r.check.errors, r.check.roundtrip
    );
    assert_eq!(r.check.format, "claude-code");
    assert_eq!(r.check.detected_version, "2.9.9");

    let path = dest.join("-work-demo").join(format!("{TARGET_ID}.jsonl"));
    assert_eq!(r.target.path.as_deref(), Some(path.as_path()));
    assert!(path.is_file());
    let lines = read_lines(&path);
    assert_eq!(lines[0]["type"], "ai-title");
    assert_eq!(lines[0]["aiTitle"], "Why did the migration lock time out?");
    let assistant: Vec<&Value> = lines.iter().filter(|l| l["type"] == "assistant").collect();
    let tool_use = assistant
        .iter()
        .flat_map(|l| l["message"]["content"].as_array().unwrap())
        .find(|b| b["type"] == "tool_use")
        .unwrap();
    assert_eq!(tool_use["name"], "Bash");
    assert_eq!(tool_use["input"]["command"], "rg lock");
    let result = lines
        .iter()
        .filter_map(|l| l.get("message"))
        .filter_map(|m| m.get("content"))
        .filter_map(Value::as_array)
        .flatten()
        .find(|b| b["type"] == "tool_result")
        .unwrap();
    assert_eq!(result["is_error"], true);
    assert_eq!(result["content"], "error: locked");
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("PLANTED_THINKING"));
}

fn custom_source() -> Vec<Value> {
    vec![
        json!({"type":"session","id":"s1","cwd":"/work/demo","timestamp":"2026-12-01T10:00:00Z"}),
        json!({"type":"msg","role":"user","id":"e1","parent":null,"time":"2026-12-01T10:00:01Z","content":"Fix the thing"}),
        json!({"type":"msg","role":"assistant","id":"e2","parent":"e1","time":"2026-12-01T10:00:02Z","content":[
            {"type":"text","text":"Checking."},
            {"type":"tool_call","id":"callA","name":"shell","arguments":{"command":"ls"}}
        ]}),
        json!({"type":"msg","role":"user","id":"e3","parent":"e2","time":"2026-12-01T10:00:03Z","content":[
            {"type":"tool_result","tool_use_id":"callA","output":"a.txt","is_error":false}
        ]}),
        json!({"type":"msg","role":"assistant","id":"e4","parent":"e3","time":"2026-12-01T10:00:04Z","content":[
            {"type":"text","text":"Done."}
        ]}),
    ]
}

fn custom_destination() -> Vec<Value> {
    vec![
        json!({"kind":"chat","role":"user","uid":"u-old1","replyTo":null,"created":1600000000000i64,"body":"old"}),
        json!({"kind":"chat","role":"assistant","uid":"a-old1","replyTo":"u-old1","created":1600000001000i64,"body":[
            {"type":"text","text":"old reply"},
            {"type":"tool_use","id":"t0","name":"shell","input":{"command":"pwd"}}
        ]}),
        json!({"kind":"chat","role":"user","uid":"u-old2","replyTo":"a-old1","created":1600000002000i64,"body":[
            {"type":"tool_result","tool_use_id":"t0","content":"/old","is_error":false}
        ]}),
    ]
}

#[test]
fn unknown_jsonl_schemas_are_inferred_and_adapted() {
    let env = Env::new();
    let src = env.dir.path().join("custom-source");
    write_jsonl(&src.join("s1.jsonl"), &custom_source());
    let dest = env.dir.path().join("custom-dest");
    write_jsonl(&dest.join("old.jsonl"), &custom_destination());

    let req = env.req(src, dest.clone(), "Fix the thing");
    let conversion = convert(&req).unwrap();
    let r = &conversion.report;
    assert_eq!(r.from, "inferred");
    assert_eq!(r.to, "inferred");
    assert_eq!(r.source_schema.format, "inferred");
    assert_eq!(r.target_schema.format, "inferred");
    assert!(r.source_schema.markers.iter().any(|m| m.contains("/role")));
    assert!(r.target_schema.markers.iter().any(|m| m.contains("/body")));
    assert_eq!(r.converted.user_messages, 1);
    assert_eq!(r.converted.assistant_messages, 2);
    assert_eq!(r.converted.tool_calls, 1);
    assert_eq!(r.converted.tool_results, 1);
    assert!(
        r.check.valid,
        "errors: {:?} {:?}",
        r.check.errors, r.check.roundtrip
    );

    let path = dest.join(format!("{TARGET_ID}.jsonl"));
    assert_eq!(r.target.path.as_deref(), Some(path.as_path()));
    assert!(path.is_file());
    let lines = read_lines(&path);
    assert_eq!(lines.len(), 5);
    for line in &lines {
        assert_eq!(line["kind"], "chat");
        assert!(line["uid"].is_string());
        assert!(line["created"].as_i64().unwrap() > 1_700_000_000_000);
    }
    // Field names from the destination schema are used, values come from the source.
    assert_eq!(lines[0]["role"], "user");
    assert_eq!(lines[0]["body"], "Fix the thing");
    assert_eq!(lines[0]["replyTo"], Value::Null);
    assert_eq!(lines[1]["role"], "assistant");
    assert_eq!(lines[1]["body"][0]["text"], "Checking.");
    assert_eq!(lines[1]["replyTo"], lines[0]["uid"]);
    assert_eq!(lines[2]["body"][0]["type"], "tool_use");
    assert_eq!(lines[2]["body"][0]["id"], "callA");
    assert_eq!(lines[2]["body"][0]["input"]["command"], "ls");
    assert_eq!(lines[3]["body"][0]["type"], "tool_result");
    assert_eq!(lines[3]["body"][0]["tool_use_id"], "callA");
    assert_eq!(lines[3]["body"][0]["content"], "a.txt");
    assert_eq!(lines[4]["body"][0]["text"], "Done.");

    // Nothing from the destination sample record leaked into the converted session.
    let text = fs::read_to_string(&path).unwrap();
    for planted in ["u-old1", "a-old1", "old reply", "1600000000000"] {
        assert!(!text.contains(planted), "{planted} leaked");
    }
}

#[test]
fn claude_to_codex_destination_inferred() {
    let env = Env::new();
    let src = env.dir.path().join("claude-projects");
    write_jsonl(
        &src.join("-work-demo/c1.jsonl"),
        &claude_session("Migration lock"),
    );
    let dest = env.dir.path().join("codex-sessions");
    let fixture = include_str!("fixtures/codex/session-a.jsonl");
    fs::create_dir_all(dest.join("2026/11/02")).unwrap();
    fs::write(
        dest.join(
            "2026/11/02/rollout-2026-11-02T10-00-00-0199aaaa-1111-7000-8000-000000000001.jsonl",
        ),
        fixture,
    )
    .unwrap();
    let req = env.req(src, dest.clone(), "Migration lock");
    let conversion = convert(&req).unwrap();
    let r = &conversion.report;
    assert_eq!(r.from, "claude-code");
    assert_eq!(r.to, "codex");
    assert!(
        r.check.valid,
        "errors: {:?} {:?}",
        r.check.errors, r.check.roundtrip
    );
    let path = dest
        .join("2026/12/10/rollout-2026-12-10T10-00-00-aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee.jsonl");
    assert_eq!(r.target.path.as_deref(), Some(path.as_path()));
    assert!(path.is_file());
    let transcript = jld_convert::codex::read_session(&path).unwrap();
    assert_eq!(transcript.info.id, TARGET_ID);
    assert_eq!(transcript.info.cwd.as_deref(), Some("/work/demo"));
    assert_eq!(transcript.info.model.as_deref(), Some("claude-sonnet-4"));
    assert!(transcript.items.iter().any(|i| matches!(
        &i.kind,
        jld_convert::ir::ItemKind::Assistant { text } if text == "Done."
    )));
}

#[test]
fn destination_without_sessions_needs_an_explicit_format() {
    let env = Env::new();
    let src = env.dir.path().join("claude-projects");
    write_jsonl(
        &src.join("-work-demo/c1.jsonl"),
        &claude_session("Migration lock"),
    );
    let dest = env.dir.path().join("empty-dest");
    fs::create_dir_all(&dest).unwrap();

    let req = env.req(src, dest.clone(), "Migration lock");
    let err = convert(&req).unwrap_err();
    assert!(matches!(err, ConvertError::Usage(_)), "{err}");
    assert!(err.to_string().contains("cannot infer"), "{err}");

    // With an explicit target format an empty/nonexistent directory can still be used.
    let mut req = env.req(
        env.dir.path().join("claude-projects"),
        dest.clone(),
        "Migration lock",
    );
    req.to = Some("claude-code".into());
    let conversion = convert(&req).unwrap();
    assert_eq!(conversion.report.to, "claude-code");
    assert!(dest.join(format!("{TARGET_ID}.jsonl")).is_file());
}
