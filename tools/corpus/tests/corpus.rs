use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::tempdir;

fn run(c: &mut Command) -> Output {
    let o = c.output().unwrap();
    assert!(
        o.status.success(),
        "{c:?} {}",
        String::from_utf8_lossy(&o.stderr)
    );
    o
}
fn scan(root: &Path, args: &[&str]) -> Output {
    run(Command::new(env!("CARGO_BIN_EXE_jld-ref"))
        .args(["scan", "--threads", "3", "--root"])
        .arg(root)
        .args(args))
}
fn count(root: &Path, args: &[&str]) -> u64 {
    String::from_utf8(scan(root, args).stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}
fn generate(root: &Path, n: &str, workers: &str, extra: &[&str]) -> Value {
    let out = run(Command::new(env!("CARGO_BIN_EXE_jld-gen"))
        .env("RAYON_NUM_THREADS", workers)
        .args(["--files", "5", "--json", "--records", n, "--out"])
        .arg(root)
        .args(extra));
    assert_eq!(out.stdout, fs::read(root.join("expected.json")).unwrap());
    serde_json::from_slice(&out.stdout).unwrap()
}
fn compare(a: &Path, b: &Path) -> u64 {
    let mut bytes = 0;
    for entry in fs::read_dir(a).unwrap() {
        let entry = entry.unwrap();
        let other = b.join(entry.file_name());
        if entry.path().is_dir() {
            bytes += compare(&entry.path(), &other)
        } else {
            let first = fs::read(entry.path()).unwrap();
            assert!(first == fs::read(other).unwrap());
            if entry.path().extension().unwrap() == "jsonl" {
                bytes += first.len() as u64
            }
        }
    }
    bytes
}
fn recount(root: &Path, m: &Value) {
    for (term, expected) in m["planted"].as_object().unwrap() {
        let q = if term == "needle_phrase" {
            "\"alpha beta\""
        } else {
            term
        };
        assert_eq!(
            count(root, &["--query", q]),
            expected.as_u64().unwrap(),
            "{q}"
        );
    }
    for (expr, expected) in m["filters"].as_object().unwrap() {
        let args = expr
            .split(" AND ")
            .flat_map(|p| {
                [
                    if p.starts_with('/') {
                        "--where"
                    } else {
                        "--query"
                    },
                    p,
                ]
            })
            .collect::<Vec<_>>();
        assert_eq!(count(root, &args), expected.as_u64().unwrap(), "{expr}");
    }
}
#[test]
fn deterministic_logs() {
    for n in [2000, 3000] {
        let a = tempdir().unwrap();
        let b = tempdir().unwrap();
        let m = generate(a.path(), &n.to_string(), "1", &[]);
        assert_eq!(m, generate(b.path(), &n.to_string(), "4", &[]));
        assert_eq!(compare(a.path(), b.path()), n * 1024);
        assert_eq!(m["bytes"], n * 1024);
        assert_eq!(m["planted"]["needle_rare"], 10);
        assert_eq!(m["planted"]["needle_tenth"], n / 10);
        assert_eq!(m["planted"]["needle_hundredth"], n / 100);
        assert_eq!(m["planted"]["needle_thousandth"], n / 1000);
        assert_eq!(m["planted"]["needle_phrase"], n / 100);
        assert_eq!(count(a.path(), &[]), n);
        recount(a.path(), &m);
    }
}
#[test]
fn large_payloads_preserve_expected_counts() {
    let dir = tempdir().unwrap();
    let m = generate(
        dir.path(),
        "200",
        "2",
        &["--record-bytes", "8192", "--crlf"],
    );
    assert_eq!(m["bytes"], 200 * 8192);
    let data = fs::read(dir.path().join("logs/app-0001.jsonl")).unwrap();
    for line in data.split_inclusive(|&byte| byte == b'\n') {
        assert_eq!(line.len(), 8192);
        let record: Value = serde_json::from_slice(line).unwrap();
        assert!(record["padding"].as_str().unwrap().len() > 7000);
    }
    recount(dir.path(), &m);
}

#[test]
fn malformed_fixture() {
    let dir = tempdir().unwrap();
    let m = generate(
        dir.path(),
        "1003",
        "2",
        &["--invalid-rate", "0.3", "--crlf"],
    );
    let out = scan(dir.path(), &["--stats"]);
    let stats = String::from_utf8(out.stderr).unwrap();
    for key in ["invalid_lines", "blank_lines"] {
        assert!(m[key].as_u64().unwrap() > 0);
        assert!(stats.contains(&format!("{key}={} ", m[key])));
    }
    assert_eq!(
        count(dir.path(), &[])
            + m["invalid_lines"].as_u64().unwrap()
            + m["blank_lines"].as_u64().unwrap(),
        1003
    );
    recount(dir.path(), &m);
}

#[test]
fn raw_ids_json_and_phrases() {
    let d = tempdir().unwrap();
    let root = d.path();
    let line = r#"{ "x": ["a","b"], "n":[1,5] }"#;
    fs::write(root.join("z.jsonl"), format!("\r\n{line}\r\n")).unwrap();
    fs::write(root.join("a.jsonl"), "{\"x\":\"a b\"}\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("a.jsonl"), root.join("link.jsonl")).unwrap();
    assert_eq!(
        scan(root, &["--format", "ids", "--query", "A b"]).stdout,
        b"a.jsonl:1\nz.jsonl:2\n"
    );
    assert_eq!(count(root, &["--query", "a-b"]), 1);
    assert_eq!(
        scan(
            root,
            &["--where", "/n<2", "--where", "/n>4", "--format", "raw"]
        )
        .stdout,
        format!("{line}\n").as_bytes()
    );
    let o = scan(root, &["--format", "jsonl", "--files", "z.jsonl"]);
    assert_eq!(
        String::from_utf8(o.stdout).unwrap(),
        format!("{{\"path\":\"z.jsonl\",\"line\":2,\"offset\":2,\"record\":{line}}}\n")
    );
    assert_eq!(
        count(root, &["--include", "a*.jsonl", "--query", "missing"]),
        0
    );
}
#[test]
fn exhaustive_ranking() {
    let d = tempdir().unwrap();
    let root = d.path();
    fs::write(
        root.join("s.toml"),
        r#"
 text=[{path="/a",boost=2.0},{path="/b"}]
 boolean=["/ok"]
 "#,
    )
    .unwrap();
    fs::write(
        root.join("a.jsonl"),
        "{\"a\":\"x x\",\"ok\":false}\n{\"a\":\"x\",\"b\":\"x\",\"ok\":true}\n",
    )
    .unwrap();
    fs::write(
        root.join("b.jsonl"),
        "{\"a\":\"x\",\"b\":\"x\",\"ok\":true}\n",
    )
    .unwrap();
    let out = scan(
        root,
        &[
            "--format",
            "scores",
            "--schema",
            root.join("s.toml").to_str().unwrap(),
            "--where",
            "/ok=true",
            "--query",
            "x",
            "--k",
            "1",
        ],
    );
    let s = String::from_utf8(out.stdout).unwrap();
    let (id, score) = s.trim().split_once('\t').unwrap();
    assert_eq!(id, "a.jsonl:2");
    let a = 2. * (4f64 / 3.5).ln() * 2.2 / (1. + 1.2 * (0.25 + 0.75 * 3. / 4.));
    let b = (4f64 / 2.5).ln() * 2.2 / (1. + 1.2 * (0.25 + 0.75 * 3. / 2.));
    assert!((score.parse::<f64>().unwrap() - a.max(b)).abs() < 1e-12);
    assert_eq!(
        scan(root, &["--format", "scores", "--k", "2"]).stdout,
        b"a.jsonl:1\t0\na.jsonl:2\t0\n"
    );
}

#[test]
fn filters_before_top_k_and_ordered_streams() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let strong = "{\"msg\":\"hit hit hit\",\"ok\":false}\n".repeat(10_000);
    let weak = "{\"msg\":\"one weak hit among many words\",\"ok\":true}\n";
    fs::write(root.join("a.jsonl"), &strong).unwrap();
    fs::write(root.join("b.jsonl"), weak).unwrap();
    fs::write(root.join("c.jsonl"), &strong).unwrap();
    let scores = scan(
        root,
        &[
            "--query", "hit", "--where", "/ok=true", "--format", "scores", "--k", "1",
        ],
    );
    assert!(scores.stdout.starts_with(b"b.jsonl:1\t"));
    let expected = format!("{strong}{weak}{strong}");
    for threads in ["1", "2", "4"] {
        let out = run(Command::new(env!("CARGO_BIN_EXE_jld-ref"))
            .args(["scan", "--threads", threads, "--format", "raw", "--root"])
            .arg(root));
        assert!(out.stdout == expected.as_bytes());
    }
}

#[test]
fn phrase_statistics_and_value_boundaries() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("app.jsonl"),
        concat!(
            "{\"msg\":[\"alpha\",\"beta\"]}\n",
            "{\"msg\":\"alpha beta alpha beta\"}\n",
            "{\"msg\":\"alpha\"}\n"
        ),
    )
    .unwrap();
    let out = scan(root, &["--format", "scores", "--query", "alpha-beta"]);
    let text = String::from_utf8(out.stdout).unwrap();
    let (id, score) = text.trim().split_once('\t').unwrap();
    assert_eq!(id, "app.jsonl:2");
    let expected =
        ((4f64 / 3.5).ln() + (4f64 / 2.5).ln()) * 4.4 / (2. + 1.2 * (0.25 + 0.75 * 4. * 3. / 7.));
    assert!((score.parse::<f64>().unwrap() - expected).abs() < 1e-12);
}

#[test]
fn schema_omits_only_incompatible_values() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("s.toml"), "integer=['/n']\ntext=[{path='/msg'}]").unwrap();
    fs::write(
        root.join("a.jsonl"),
        r#"{"n":[500,"500",9223372036854775808,null],"msg":["hello",true]}"#,
    )
    .unwrap();
    let schema = root.join("s.toml");
    let out = scan(
        root,
        &[
            "--schema",
            schema.to_str().unwrap(),
            "--stats",
            "--query",
            "hello",
            "--where",
            "/n=500",
            "--format",
            "scores",
        ],
    );
    assert!(out.stdout.starts_with(b"a.jsonl:1\t"));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("field_errors=3 ")
    );
}
