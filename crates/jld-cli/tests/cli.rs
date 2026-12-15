//! Drives the real `jld` binary with isolated XDG directories.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

const SCHEMA: &str = r#"
include = ["**/*.jsonl", "**/*.ndjson"]
mode = "mutable"
text = [{ path = "/message", boost = 2.0 }]
keyword = ["/service", "/trace"]
integer = ["/ts", "/status"]
boolean = []
"#;
const LINE1: &str =
    r#"{"ts":1735689600,"service":"api","status":504,"message":"Upstream timeout","trace":"a-42"}"#;
const LINE2: &str = r#"{"ts":1735689601,"service":"web","status":200,"message":"Recovered after timeout","trace":"a-43"}"#;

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

    #[track_caller]
    fn ok(self) -> Self {
        self.code(0)
    }
}

impl Env {
    /// Empty environment containing `./logs/` and `./logs.toml`.
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("logs")).unwrap();
        fs::write(dir.path().join("logs.toml"), SCHEMA).unwrap();
        Env { dir }
    }

    /// Collection `logs` holding `content` in `app.jsonl`, not yet indexed.
    fn with(content: &str) -> Env {
        let env = Env::new();
        env.write("app.jsonl", content);
        env.jld(&[
            "collection",
            "add",
            "logs",
            "./logs",
            "--schema",
            "logs.toml",
        ])
        .ok();
        env
    }

    /// The two records of the spec example, indexed.
    fn example() -> Env {
        let env = Env::with(&format!("{LINE1}\n{LINE2}\n"));
        env.jld(&["update", "-c", "logs"]).ok();
        env
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn write(&self, name: &str, content: &str) {
        fs::write(self.path("logs").join(name), content).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_jld"));
        c.args(args)
            .current_dir(self.dir.path())
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_CACHE_HOME", self.path("cache"));
        c
    }

    fn jld(&self, args: &[&str]) -> Output {
        let o = self.command(args).output().unwrap();
        Output {
            code: o.status.code().unwrap(),
            out: String::from_utf8(o.stdout).unwrap(),
            err: String::from_utf8(o.stderr).unwrap(),
        }
    }
}

#[test]
fn spec_workflow() {
    let env = Env::new();
    env.write("app.jsonl", &format!("{LINE1}\n{LINE2}\n"));
    env.jld(&[
        "collection",
        "add",
        "logs",
        "./logs",
        "--schema",
        "logs.toml",
    ])
    .ok();

    let r = env.jld(&["update", "-c", "logs"]).ok();
    assert_eq!(r.out, "");
    assert!(
        r.err.starts_with(
            "update 1: files 1 (1 added, 0 unchanged), records 2 live (+2), 0 skipped lines, "
        ),
        "{}",
        r.err
    );

    let r = env
        .jld(&[
            "search",
            "-c",
            "logs",
            "timeout",
            "--where",
            r#"/service="api""#,
            "--where",
            "/status>=500",
            "--jsonl",
        ])
        .ok();
    let hits: Vec<Value> = r
        .out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(hits.len(), 1);
    assert_eq!(
        (&hits[0]["path"], &hits[0]["line"]),
        (&"app.jsonl".into(), &1.into())
    );

    let r = env
        .jld(&[
            "search",
            "-c",
            "logs",
            "--where",
            r#"/trace="a-42""#,
            "--raw",
        ])
        .ok();
    assert_eq!(r.out, format!("{LINE1}\n"));

    let r = env
        .jld(&[
            "search",
            "-c",
            "logs",
            "\"upstream timeout\"",
            "--ids",
            "-k",
            "10",
        ])
        .ok();
    assert_eq!(r.out.lines().count(), 1);
    let id = r.out.trim_end();
    assert_eq!(hits[0]["id"], id);
    assert_eq!(
        env.jld(&["get", "-c", "logs", id]).ok().out,
        format!("{LINE1}\n")
    );

    assert_eq!(
        env.jld(&["count", "-c", "logs", "--where", "/status>=500"])
            .ok()
            .out,
        "1\n"
    );

    let r = env.jld(&["status", "-c", "logs"]).ok();
    assert!(r.out.contains("live records: 2\n"), "{}", r.out);
    assert!(r.out.contains("mode: mutable\n"), "{}", r.out);

    let r = env.jld(&["update", "-c", "logs", "--json"]).ok();
    let report: Value = serde_json::from_str(&r.out).unwrap();
    assert_eq!(
        (&report["records_indexed"], &report["records_live"]),
        (&0.into(), &2.into())
    );

    let r = env.jld(&["update", "-c", "logs", "--verify"]).ok();
    assert!(r.err.contains("1 verified"), "{}", r.err);
    let r = env.jld(&["rebuild", "-c", "logs"]).ok();
    assert!(r.err.starts_with("rebuild "), "{}", r.err);
    assert!(r.err.contains("records 2 live"), "{}", r.err);
}

#[test]
fn default_output_and_explain() {
    let env = Env::example();
    let r = env
        .jld(&["search", "-c", "logs", "--where", "/status>=0"])
        .ok();
    assert_eq!(
        r.out,
        format!("app.jsonl:1  0.000  {LINE1}\napp.jsonl:2  0.000  {LINE2}\n")
    );
    assert_eq!(r.err, "");

    let r = env
        .jld(&["search", "-c", "logs", "upstream", "--ids", "--explain"])
        .ok();
    assert_eq!(r.out.lines().count(), 1);
    let explain: Value = serde_json::from_str(&r.err).unwrap();
    assert_eq!(explain["payload_blocks_fetched"], 0);
    assert_eq!(explain["candidates"], 1);

    let r = env
        .jld(&["search", "-c", "logs", "timeout", "-k", "1"])
        .ok();
    let fields: Vec<&str> = r.out.trim_end().splitn(3, "  ").collect();
    assert_eq!((fields[0], fields[2]), ("app.jsonl:1", LINE1));
    let (_, decimals) = fields[1].split_once('.').unwrap();
    assert_eq!(decimals.len(), 3);
    assert!(fields[1].parse::<f64>().unwrap() > 0.0);
}

#[test]
fn jsonl_splices_the_original_record() {
    let odd = r#"{ "x":1.0e3, "y":-0,"big":12345678901234567890,"message":"odd numbers" }"#;
    // CRLF: the delimiter is not part of the record.
    let env = Env::with(&format!("{LINE1}\r\n{odd}\r\n"));
    env.jld(&["update", "-c", "logs"]).ok();

    let r = env.jld(&["search", "-c", "logs", "odd", "--jsonl"]).ok();
    assert!(
        r.out.ends_with(&format!(",\"record\":{odd}}}\n")),
        "{}",
        r.out
    );
    assert_eq!(
        env.jld(&["search", "-c", "logs", "odd", "--raw"]).ok().out,
        format!("{odd}\n")
    );

    let r = env
        .jld(&["search", "-c", "logs", "upstream", "--jsonl"])
        .ok();
    let hit: Value = serde_json::from_str(r.out.trim_end()).unwrap();
    let keys: Vec<&String> = hit.as_object().unwrap().keys().collect();
    assert_eq!(keys.len(), 6);
    assert!(
        ["id", "path", "line", "offset", "score", "record"]
            .iter()
            .all(|k| hit.get(k).is_some())
    );
    assert_eq!(hit["record"], serde_json::from_str::<Value>(LINE1).unwrap());
    assert!(hit["score"].as_f64().unwrap() > 0.0);
    assert_eq!(hit["offset"], 0);
}

#[test]
fn usage_errors_exit_2() {
    let env = Env::example();
    for args in [
        &["search", "-c", "logs", "--where", "/status >>> 5"][..],
        &["search", "-c", "logs", "--where", "/nope=1"],
        &["search", "-c", "logs", "--where", r#"/service>"a""#],
        &["search", "-c", "logs", "\"unclosed"],
        &["search", "-c", "logs"],
        &["search", "-c", "logs", "  "],
        &["count", "-c", "logs", "--where", "/nope=1"],
        &["collection", "add", "logs", "./logs"],
        &["collection", "add", "../evil", "./logs"],
        &[
            "collection",
            "add",
            "other",
            "./logs",
            "--schema",
            "missing.toml",
        ],
    ] {
        let r = env.jld(args).code(2);
        assert_eq!(r.out, "");
        assert!(r.err.starts_with("jld: error: "), "{args:?}: {}", r.err);
    }
    // Rejected by clap itself.
    for args in [
        &["search", "-c", "logs", "timeout", "-k", "0"][..],
        &["search", "-c", "logs", "timeout", "-k", "1001"],
        &["search", "-c", "logs", "timeout", "--ids", "--raw"],
        &["search", "-c", "logs", "timeout", "--ids", "--jsonl"],
        &["search", "-c", "logs", "timeout", "--raw", "--jsonl"],
        &["search", "timeout"],
        &["nonsense"],
        &[],
    ] {
        env.jld(args).code(2);
    }
    env.jld(&["search", "-c", "logs", "timeout", "-k", "1000"])
        .ok();

    fs::write(env.path("bad.toml"), "keyword = [\"no-slash\"]\n").unwrap();
    env.jld(&[
        "collection",
        "add",
        "other",
        "./logs",
        "--schema",
        "bad.toml",
    ])
    .code(2);
    env.jld(&["rebuild", "-c", "logs", "--schema", "bad.toml"])
        .code(2);
    assert_eq!(env.jld(&["count", "-c", "logs"]).ok().out, "2\n");
}

#[test]
fn missing_things_exit_3_and_empty_results_exit_0() {
    let env = Env::example();
    let r = env.jld(&["get", "-c", "logs", "bogus"]).code(3);
    assert_eq!(r.out, "");
    assert!(r.err.starts_with("jld: error: "), "{}", r.err);
    env.jld(&["search", "-c", "nope", "timeout"]).code(3);
    env.jld(&["update", "-c", "nope"]).code(3);

    // Replacing the file invalidates a previously valid ID.
    let id = env
        .jld(&["search", "-c", "logs", "upstream", "--ids"])
        .ok()
        .out;
    env.write("app.jsonl", &format!("{LINE2}\n"));
    env.jld(&["update", "-c", "logs"]).ok();
    env.jld(&["get", "-c", "logs", id.trim_end()]).code(3);

    for mode in [&[][..], &["--ids"], &["--raw"], &["--jsonl"]] {
        let r = env
            .jld(&[&["search", "-c", "logs", "absent"], mode].concat())
            .ok();
        assert_eq!((r.out.as_str(), r.err.as_str()), ("", ""));
    }
}

#[test]
fn ingestion_failures_exit_4() {
    let env = Env::with(&format!("{LINE1}\nnot json\n"));
    env.jld(&["update", "-c", "logs", "--strict"]).code(4);
    assert_eq!(env.jld(&["count", "-c", "logs"]).ok().out, "0\n");
    env.jld(&["collection", "add", "other", "./missing"])
        .code(4);
    env.jld(&["collection", "add", "other", "./logs.toml"])
        .code(4);

    fs::remove_dir_all(env.path("logs")).unwrap();
    env.jld(&["update", "-c", "logs"]).code(4);
}

#[test]
fn corrupt_index_is_not_reported_as_missing() {
    let env = Env::example();
    let uuid = env
        .jld(&["collection", "list"])
        .ok()
        .out
        .split('\t')
        .nth(2)
        .unwrap()
        .to_string();
    fs::write(
        env.path("cache/jld").join(uuid).join("CURRENT"),
        "garbage\n",
    )
    .unwrap();
    let r = env.jld(&["search", "-c", "logs", "timeout"]).code(4);
    assert!(r.err.contains("corruption"), "{}", r.err);
    // The listing survives a broken collection.
    let r = env.jld(&["collection", "list"]).ok();
    assert!(r.out.ends_with("\t-\t-\n"), "{}", r.out);
    assert!(r.err.contains("warning: logs: "), "{}", r.err);
}

#[test]
fn skipped_lines_exit_5() {
    let env = Env::with(&format!("{LINE1}\nnot json\n{LINE2}\n"));
    let r = env.jld(&["update", "-c", "logs"]).code(5);
    assert!(
        r.err.contains("records 2 live (+2), 1 skipped line, "),
        "{}",
        r.err
    );
    assert!(
        r.err
            .contains(&format!("\napp.jsonl:2:{}: ", LINE1.len() + 1)),
        "{}",
        r.err
    );

    let r = env.jld(&["rebuild", "-c", "logs", "--json"]).code(5);
    let report: Value = serde_json::from_str(&r.out).unwrap();
    assert_eq!(report["skipped_lines"], 1);
    assert_eq!(report["error_reports"][0]["line"], 2);

    let r = env.jld(&["status", "-c", "logs", "--json"]).ok();
    let status: Value = serde_json::from_str(&r.out).unwrap();
    assert_eq!(
        (&status["skipped_lines"], &status["live_records"]),
        (&1.into(), &2.into())
    );
}

#[test]
fn preview_is_one_safe_capped_line() {
    // JSON forbids raw C0 controls inside strings but allows tabs between tokens, and DEL
    // and C1 controls anywhere in a string.
    // Separate words: one 500-character term would exceed the analyzer's limit.
    let long = "é ".repeat(250);
    let env = Env::with(&format!(
        "{{\t\"message\":\"needle \\n \\u001b \u{7f} \u{9b}31m {long}\"}}\n"
    ));
    env.jld(&["update", "-c", "logs"]).ok();
    let r = env.jld(&["search", "-c", "logs", "needle"]).ok();
    let line = r.out.strip_suffix('\n').unwrap();
    assert!(!line.chars().any(char::is_control), "{line:?}");
    let preview = line.splitn(3, "  ").nth(2).unwrap();
    assert!(
        preview.starts_with(r#"{\t"message":"needle \n \u001b \x7f \x9b31m é"#),
        "{preview}"
    );
    let body = preview.strip_suffix('…').unwrap();
    assert_eq!(body.chars().count(), 240);
}

#[test]
fn collection_lifecycle() {
    let env = Env::example();
    env.jld(&["collection", "add", "alpha", "./logs"]).ok();
    let list = env.jld(&["collection", "list"]).ok().out;
    let rows: Vec<Vec<&str>> = list.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(rows.len(), 2);
    let root = fs::canonicalize(env.path("logs")).unwrap();
    let uuid = rows[1][2];
    assert_eq!((rows[0][0], rows[0][3], rows[0][4]), ("alpha", "0", "0"));
    assert_eq!(rows[1], ["logs", root.to_str().unwrap(), uuid, "1", "2"]);

    let show = env.jld(&["collection", "show", "logs"]).ok().out;
    for needle in [
        "name: logs\n",
        "keyword fields: /service, /trace\n",
        "live records: 2\n",
        uuid,
    ] {
        assert!(show.contains(needle), "{needle}: {show}");
    }

    env.jld(&["collection", "rename", "logs", "alpha"]).code(2);
    env.jld(&["collection", "rename", "logs", "a/b"]).code(2);
    env.jld(&["collection", "rename", "nope", "x"]).code(3);
    let id = env
        .jld(&["search", "-c", "logs", "upstream", "--ids"])
        .ok()
        .out;
    env.jld(&["collection", "rename", "logs", "events"]).ok();
    env.jld(&["collection", "show", "logs"]).code(3);
    assert!(
        env.jld(&["collection", "show", "events"])
            .ok()
            .out
            .starts_with("name: events\n")
    );
    assert_eq!(
        env.jld(&["get", "-c", "events", id.trim_end()]).ok().out,
        format!("{LINE1}\n")
    );
    assert!(env.path("config/jld/schemas/events.toml").exists());
    assert!(!env.path("config/jld/schemas/logs.toml").exists());

    // Every command also accepts the UUID, including those that need the root.
    assert_eq!(env.jld(&["count", "-c", uuid]).ok().out, "2\n");
    env.jld(&["update", "-c", uuid]).ok();

    env.jld(&["collection", "remove", "events"]).ok();
    env.jld(&["collection", "remove", "events"]).code(3);
    env.jld(&["search", "-c", "events", "timeout"]).code(3);
    assert!(!env.path("cache/jld").join(uuid).exists());
    assert!(env.path("logs/app.jsonl").exists());
    assert_eq!(env.jld(&["collection", "list"]).ok().out.lines().count(), 1);
}

#[test]
fn rebuild_replaces_the_schema() {
    let env = Env::example();
    fs::write(env.path("new.toml"), "keyword = [\"/message\"]\n").unwrap();
    env.jld(&["rebuild", "-c", "logs", "--schema", "new.toml"])
        .ok();
    assert_eq!(
        env.jld(&[
            "count",
            "-c",
            "logs",
            "--where",
            r#"/message="Upstream timeout""#
        ])
        .ok()
        .out,
        "1\n"
    );
    env.jld(&["count", "-c", "logs", "--where", "/status=504"])
        .code(2);
    let copy = fs::read_to_string(env.path("config/jld/schemas/logs.toml")).unwrap();
    assert!(copy.contains("/message"), "{copy}");
}

#[test]
fn compact_lifecycle() {
    let env = Env::example();
    env.write("other.jsonl", "{\"message\":\"stays\"}\n");
    env.jld(&["update", "-c", "logs"]).ok();
    env.write("app.jsonl", &format!("{LINE2}\n"));
    env.jld(&["update", "-c", "logs"]).ok();

    let status = || -> Value {
        serde_json::from_str(&env.jld(&["status", "-c", "logs", "--json"]).ok().out).unwrap()
    };
    let ids = || {
        env.jld(&["search", "-c", "logs", "timeout", "--ids"])
            .ok()
            .out
    };
    let before = ids();
    assert_eq!(status()["segments"], 2);

    let r = env.jld(&["compact", "-c", "logs"]).ok();
    assert_eq!(r.out, "");
    assert!(
        r.err
            .starts_with("compact: segments 2 → 1 (0 deleted docs purged), payload 0 files"),
        "{}",
        r.err
    );
    assert_eq!(ids(), before);
    assert_eq!(status()["segments"], 1);
    assert_eq!(status()["deleted_docs"], 0);

    let text = env.jld(&["status", "-c", "logs"]).ok().out;
    for line in [
        "deleted docs: 0\n",
        "deleted fraction: 0.0%\n",
        "payload dead bytes: 0 B\n",
        "payload files: 2\n",
    ] {
        assert!(text.contains(line), "{line:?} not in {text}");
    }

    let r = env.jld(&["compact", "-c", "logs", "--json"]).ok();
    let report: Value = serde_json::from_str(&r.out).unwrap();
    assert_eq!(report["segments_after"], 1);
    assert_eq!(report["payload_files_rewritten"], 0);

    env.jld(&["compact", "-c", "nope"]).code(3);
}
