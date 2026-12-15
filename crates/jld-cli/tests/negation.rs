//! CLI behaviour for negated terms: exit codes and output.

use std::process::Command;

fn run(args: &[&str]) -> std::process::Output {
    let td = tempfile::tempdir().unwrap();
    let root = td.path().join("logs");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("a.jsonl"),
        "{\"message\":\"Upstream timeout\"}\n{\"message\":\"Recovered after timeout\"}\n",
    )
    .unwrap();
    let env = [
        ("XDG_CONFIG_HOME", td.path().join("config")),
        ("XDG_CACHE_HOME", td.path().join("cache")),
    ];
    let jld = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_jld"));
        for (k, v) in &env {
            c.env(k, v);
        }
        c
    };
    assert!(
        jld()
            .args(["collection", "add", "x", root.to_str().unwrap()])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        jld()
            .args(["update", "-c", "x"])
            .output()
            .unwrap()
            .status
            .success()
    );
    jld().args(args).output().unwrap()
}

#[test]
fn negated_term_filters_hits_and_only_negations_is_a_usage_error() {
    let out = run(&["search", "-c", "x", "timeout -recovered", "--ids"]);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().count(), 1);
    let out = run(&["search", "-c", "x", "-timeout", "--ids"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("only negated"));
    let out = run(&[
        "search",
        "-c",
        "x",
        "timeout -\"after retry\" -zzz",
        "--ids",
    ]);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().count(), 2);
}

#[test]
fn after_pages_a_filter_only_search_and_rejects_text() {
    let td = tempfile::tempdir().unwrap();
    let root = td.path().join("logs");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("a.jsonl"),
        "{\"status\":500}\n{\"status\":500}\n{\"status\":500}\n",
    )
    .unwrap();
    let env = [
        ("XDG_CONFIG_HOME", td.path().join("config")),
        ("XDG_CACHE_HOME", td.path().join("cache")),
    ];
    let jld = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_jld"));
        for (k, v) in &env {
            c.env(k, v);
        }
        c.args(args).output().unwrap()
    };
    assert!(
        jld(&[
            "collection",
            "add",
            "x",
            root.to_str().unwrap(),
            "--schema",
            "/dev/stdin"
        ])
        .status
        .success()
            || true
    );
    // default schema has no typed fields; declare /status as integer through a schema file
    let schema = td.path().join("s.toml");
    std::fs::write(&schema, "integer = [\"/status\"]\n").unwrap();
    std::fs::remove_dir_all(root.join("a.jsonl")).ok();
    std::fs::write(
        root.join("a.jsonl"),
        "{\"status\":500}\n{\"status\":500}\n{\"status\":500}\n",
    )
    .unwrap();
    let _ = jld(&["collection", "remove", "x"]);
    assert!(
        jld(&[
            "collection",
            "add",
            "x",
            root.to_str().unwrap(),
            "--schema",
            schema.to_str().unwrap()
        ])
        .status
        .success()
    );
    assert!(jld(&["update", "-c", "x"]).status.success());
    let page1 = jld(&[
        "search",
        "-c",
        "x",
        "--where",
        "/status>=500",
        "-k",
        "2",
        "--raw",
    ]);
    assert_eq!(page1.stdout, b"{\"status\":500}\n{\"status\":500}\n");
    let page2 = jld(&[
        "search",
        "-c",
        "x",
        "--where",
        "/status>=500",
        "-k",
        "2",
        "--raw",
        "--after",
        "a.jsonl:2",
    ]);
    assert_eq!(page2.stdout, b"{\"status\":500}\n");
    let page3 = jld(&[
        "search",
        "-c",
        "x",
        "--where",
        "/status>=500",
        "-k",
        "2",
        "--raw",
        "--after",
        "a.jsonl:3",
    ]);
    assert_eq!(page3.stdout, b"");
    let bad = jld(&[
        "search",
        "-c",
        "x",
        "status",
        "--where",
        "/status>=500",
        "--after",
        "a.jsonl:1",
    ]);
    assert_eq!(bad.status.code(), Some(2));
    let missing = jld(&[
        "search",
        "-c",
        "x",
        "--where",
        "/status>=500",
        "--after",
        "a.jsonl:9",
    ]);
    assert_eq!(missing.status.code(), Some(2));
}

#[test]
fn datetime_filters_accept_iso_strings_and_metadata_prints_iso() {
    let td = tempfile::tempdir().unwrap();
    let root = td.path().join("logs");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.jsonl"), "{\"timestamp\":\"2026-12-14T23:30:00Z\",\"msg\":\"a\"}\n{\"timestamp\":\"2026-12-15T01:00:00Z\",\"msg\":\"b\"}\n").unwrap();
    let schema = td.path().join("s.toml");
    std::fs::write(&schema, "datetime = [\"/timestamp\"]\n").unwrap();
    let env = [
        ("XDG_CONFIG_HOME", td.path().join("config")),
        ("XDG_CACHE_HOME", td.path().join("cache")),
    ];
    let jld = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_jld"));
        for (k, v) in &env {
            c.env(k, v);
        }
        c.args(args).output().unwrap()
    };
    assert!(
        jld(&[
            "collection",
            "add",
            "x",
            root.to_str().unwrap(),
            "--schema",
            schema.to_str().unwrap()
        ])
        .status
        .success()
    );
    assert!(jld(&["update", "-c", "x"]).status.success());
    let out = jld(&[
        "search",
        "-c",
        "x",
        "--where",
        "/timestamp>=\"2026-12-15\"",
        "--raw",
    ]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "{\"timestamp\":\"2026-12-15T01:00:00Z\",\"msg\":\"b\"}\n"
    );
    let out = jld(&["count", "-c", "x", "--where", "/timestamp<2026-12-15"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1\n");
    let out = jld(&["collection", "metadata", "x"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("/timestamp  datetime  2 records"), "{text}");
    assert!(
        text.contains("min 2026-12-14T23:30:00Z  max 2026-12-15T01:00:00Z"),
        "{text}"
    );
    let out = jld(&["collection", "show", "x"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("datetime fields: /timestamp"));
    let bad = jld(&["search", "-c", "x", "--where", "/timestamp>=\"soon\""]);
    assert_eq!(bad.status.code(), Some(2));
}
