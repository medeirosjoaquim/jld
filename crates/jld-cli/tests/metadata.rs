//! `collection metadata`, `get PATH:LINE` and `multi-get`, through the real binary.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};
use tempfile::TempDir;

const SCHEMA: &str = r#"
text = [{ path = "/message", boost = 2.0 }]
keyword = ["/trace", "/service"]
integer = ["/status"]
boolean = ["/ok"]
"#;

struct Env {
    dir: TempDir,
}

impl Env {
    /// `app.jsonl`: 5 records on lines 1, 3, 5, 6 and 7; line 2 is blank, line 4 invalid.
    /// `sub/b.jsonl`: one record.
    fn new() -> Env {
        let env = Env {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(env.path("logs/sub")).unwrap();
        fs::write(env.path("logs.toml"), SCHEMA).unwrap();
        let app = [
            &record(1),
            "",
            &record(3),
            "not json",
            &record(5),
            &record(6),
            &record(7),
        ];
        fs::write(env.path("logs/app.jsonl"), app.join("\n") + "\n").unwrap();
        fs::write(env.path("logs/sub/b.jsonl"), record(10) + "\n").unwrap();
        env.jld(
            &[
                "collection",
                "add",
                "logs",
                "./logs",
                "--schema",
                "logs.toml",
            ],
            0,
        );
        env.jld(&["update", "-c", "logs"], 5);
        env
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    /// `(stdout, stderr)` of a run that must end with `code`.
    #[track_caller]
    fn jld(&self, args: &[&str], code: i32) -> (String, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_jld"))
            .args(args)
            .current_dir(self.dir.path())
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .output()
            .unwrap();
        let out = String::from_utf8(o.stdout).unwrap();
        let err = String::from_utf8(o.stderr).unwrap();
        assert_eq!(o.status.code(), Some(code), "stdout: {out}\nstderr: {err}");
        (out, err)
    }

    #[track_caller]
    fn multi_get(&self, args: &[&str]) -> (String, String) {
        self.jld(&[&["multi-get", "-c", "logs"], args].concat(), 0)
    }
}

/// Record `i`: the service is skewed to `api`, the trace only exists up to 6.
fn record(i: u32) -> String {
    let service = if i < 6 { "api" } else { "a, b" };
    let status = if i == 3 { 504 } else { 200 };
    let ok = i == 1;
    let trace = match i {
        1..=3 => r#","trace":"42""#,
        4..=6 => r#","trace":"t""#,
        _ => "",
    };
    format!(
        r#"{{"service":"{service}","status":{status},"ok":{ok},"message":"Timeout {i}"{trace}}}"#
    )
}

#[test]
fn metadata_blocks() {
    let env = Env::new();
    let (out, err) = env.jld(&["collection", "metadata", "logs"], 0);
    let expected = r#"records 6 in 2 files

/service  keyword  6 records  2 distinct
  "a, b"  3
  api     3

/trace  keyword  4 records  2 distinct
  "42"  2
  t     2

/status  integer  6 records  2 distinct  min 200  max 504
  200 (5)  504 (1)

/ok  boolean  6 records
  true 1  false 5

/message  text (boost 2.0)  6 records  7 distinct terms
  timeout (6)  1 (1)  10 (1)  3 (1)  5 (1)  6 (1)  7 (1)
"#;
    assert_eq!((out.as_str(), err.as_str()), (expected, ""));

    let (out, _) = env.jld(&["collection", "metadata", "logs", "--limit", "1"], 0);
    assert!(
        out.contains("\n  \"a, b\"  3\n  … 1 more value (see --limit)\n"),
        "{out}"
    );
}

#[test]
fn metadata_json_and_errors() {
    let env = Env::new();
    let (out, _) = env.jld(&["collection", "metadata", "logs", "--json"], 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["records"], 6);
    assert_eq!(v["keyword"][1]["pointer"], "/service");
    assert_eq!(
        v["keyword"][1]["top_values"],
        json!([["a, b", 3], ["api", 3]])
    );
    assert_eq!(
        (&v["integer"][0]["min"], &v["integer"][0]["max"]),
        (&json!(200), &json!(504))
    );
    assert_eq!(v["boolean"][0]["true_docs"], 1);

    for limit in ["0", "1001"] {
        env.jld(&["collection", "metadata", "logs", "--limit", limit], 2);
    }
    env.jld(&["collection", "metadata", "nope"], 3);
}

#[test]
fn get_by_line() {
    let env = Env::new();
    let get = |spec: &str, code| env.jld(&["get", "-c", "logs", spec], code);
    assert_eq!(get("app.jsonl:3", 0).0, record(3) + "\n");
    assert_eq!(get("sub/b.jsonl:1", 0).0, record(10) + "\n");
    let raw = env.jld(&["get", "-c", "logs", "app.jsonl:3", "--raw"], 0).0;
    assert_eq!(raw, record(3) + "\n");
    // Blank, invalid, out of range, unknown file, not a position at all.
    for spec in [
        "app.jsonl:2",
        "app.jsonl:4",
        "app.jsonl:0",
        "app.jsonl:99",
        "x.jsonl:1",
        "x",
    ] {
        let (out, err) = get(spec, 3);
        assert_eq!(out, "");
        assert!(err.contains(spec), "{err}");
    }
}

#[test]
fn multi_get_specs() {
    let env = Env::new();
    let ids = env
        .jld(
            &["search", "-c", "logs", "--where", "/status=504", "--ids"],
            0,
        )
        .0;
    let id = ids.trim_end();
    let line = |i: u32| format!("app.jsonl:{i}\t{}\n", record(i));
    let other = format!("sub/b.jsonl:1\t{}\n", record(10));

    // Every kind of spec, both separators, output in the order asked for.
    let (out, err) = env.multi_get(&[&format!("{id},app.jsonl:1"), "app.jsonl:4:2", "sub/*"]);
    assert_eq!(
        out,
        [line(3), line(1), line(5), line(6), other.clone()].concat()
    );
    assert_eq!(err, "");

    // --lines applies where no COUNT is given, per file.
    let (out, _) = env.multi_get(&["**/*.jsonl", "--lines", "2"]);
    assert_eq!(out, [line(1), line(3), other].concat());
    let (out, _) = env.multi_get(&["app.jsonl:5:", "--lines", "2"]);
    assert_eq!(out, [line(5), line(6)].concat());

    let (out, _) = env.multi_get(&["app.jsonl:1,app.jsonl:3", "--raw"]);
    assert_eq!(out, record(1) + "\n" + &record(3) + "\n");

    let (out, _) = env.multi_get(&["app.jsonl:3", "--jsonl"]);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        (&v["id"], &v["line"], &v["score"]),
        (&json!(id), &json!(3), &Value::Null)
    );
    assert_eq!(v["record"]["status"], 504);

    // Misses are reported one by one and do not fail the command.
    let (out, err) = env.multi_get(&["app.jsonl:2,nope.jsonl:1,app.jsonl:1,z*,app.jsonl:50:5"]);
    assert_eq!(out, line(1));
    assert_eq!(
        err,
        "not found: app.jsonl:2\nnot found: nope.jsonl:1\nnot found: z*\nnot found: app.jsonl:50:5\n"
    );
}

#[test]
fn multi_get_max_bytes() {
    let env = Env::new();
    let ids = env
        .jld(
            &["search", "-c", "logs", "--where", "/status=504", "--ids"],
            0,
        )
        .0;
    let (out, err) = env.multi_get(&[
        "**/*.jsonl",
        "app.jsonl:1",
        ids.trim_end(),
        "--raw",
        "--max-bytes",
        "200",
    ]);
    // The glob skips app.jsonl (over the cap) but reads the small file it also matches;
    // an explicit `PATH:LINE` and an ID are always read regardless of the cap.
    assert_eq!(
        out,
        record(10) + "\n" + &record(1) + "\n" + &record(3) + "\n"
    );
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(
        err.starts_with("jld: warning: skipped app.jsonl: "),
        "{err}"
    );
}

#[test]
fn multi_get_usage_errors() {
    let env = Env::new();
    for args in [
        &[][..],
        &[","],
        &["app.jsonl:1:1001"],
        &["app.jsonl:1:0"],
        &["app.jsonl", "--lines", "1001"],
        &["app.jsonl", "--raw", "--jsonl"],
        &["*["],
    ] {
        let (out, _) = env.jld(&[&["multi-get", "-c", "logs"], args].concat(), 2);
        assert_eq!(out, "");
    }
}
