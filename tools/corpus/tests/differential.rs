//! Differential test (JLD.SPEC.MD §5): run the same queries through the engine and the
//! independent brute-force reference scanner (`jld-ref`, built from this package) and
//! compare the complete eligible set, the count, and the top-K ordering.
//!
//! `jld-ref` re-implements the analyzer, `--where` grammar, pointer extraction and BM25
//! from scratch, so a bug in either implementation shows up as a diff.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use jld_core::filter::{Filter, TypedFilter, parse_filters, validate_filters};
use jld_core::query::parse_query;
use jld_core::schema::Schema;
use jld_engine::{Collection, PayloadMode, Registry, SearchRequest, UpdateOptions};

const SCHEMA_TOML: &str = r#"
include = ["**/*.jsonl"]
mode = "mutable"
text = [{ path = "/message", boost = 2.0 }, { path = "/attrs/region", boost = 0.5 }]
keyword = ["/service", "/trace", "/level", "/attrs/http/method", "/attrs/http/*", "/attrs/labels/*"]
integer = ["/ts", "/status", "/attrs/latency_ms", "/attrs/attempt"]
boolean = []
"#;

const RECORDS: usize = 30_000;
const FILES: usize = 9;

#[derive(Clone)]
struct Case {
    name: String,
    query: Option<String>,
    filters: Vec<String>,
}

impl Case {
    fn new(name: &str, query: Option<&str>, filters: &[&str]) -> Case {
        Case {
            name: name.to_string(),
            query: query.map(str::to_string),
            filters: filters.iter().map(|s| s.to_string()).collect(),
        }
    }
    fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }
    fn filter_slices(&self) -> Vec<&str> {
        self.filters.iter().map(String::as_str).collect()
    }
}

macro_rules! case {
    ($name:expr, $query:expr, [$($f:expr),*]) => {
        Case::new($name, $query, &[$($f),*])
    };
}

fn cases() -> Vec<Case> {
    vec![
        case!("planted tenth", Some("needle_tenth"), []),
        case!("planted hundredth", Some("needle_hundredth"), []),
        case!("planted rare", Some("needle_rare"), []),
        case!("planted thousandth", Some("needle_thousandth"), []),
        case!("planted phrase", Some("\"needle_phrase_alpha beta\""), []),
        case!("compound term", Some("db-svc"), []),
        case!("compound path term", Some("/v1/db/requests"), []),
        case!("two clauses", Some("needle_tenth canary"), []),
        case!("second text field", Some("eu-west-1"), []),
        case!("missing term", Some("needle_absent"), []),
        case!("uppercase query", Some("NEEDLE_RARE"), []),
        case!("status range", None, ["/status>=500"]),
        case!("status eq", None, ["/status=200"]),
        case!("service keyword", None, ["/service=\"api\""]),
        case!("trace exact", None, ["/trace=\"tr-000000000042\""]),
        case!("nested keyword", None, ["/attrs/http/method=\"GET\""]),
        case!(
            "nested int range",
            None,
            ["/attrs/latency_ms>=100", "/attrs/latency_ms<250"]
        ),
        case!("ts window", None, ["/ts>=1735692600", "/ts<1735692620"]),
        case!(
            "three filters",
            None,
            ["/status>=500", "/service=\"api\"", "/level=\"error\""]
        ),
        case!(
            "text + two filters",
            Some("needle_tenth"),
            ["/status>=500", "/service=\"api\""]
        ),
        case!("rare text + filter", Some("needle_rare"), ["/status>=500"]),
        case!(
            "phrase + filter",
            Some("\"needle_phrase_alpha beta\""),
            ["/attrs/attempt>=2"]
        ),
        case!(
            "text + ts window",
            Some("timeout"),
            ["/ts>=1735692600", "/ts<1735692650"]
        ),
        case!(
            "broad text + selective filter",
            Some("needle_tenth"),
            ["/trace=\"tr-000000000042\""]
        ),
        case!(
            "negation removes a subset",
            Some("zztenth -zzhundredth"),
            []
        ),
        case!(
            "negation removes everything",
            Some("zzhundredth -zztenth"),
            []
        ),
        case!(
            "negation of a phrase",
            Some("zzthousandth -\"needle_phrase_alpha beta\""),
            []
        ),
        case!(
            "negation with a filter",
            Some("zztenth -zzhundredth"),
            ["/status>=500"]
        ),
        case!("negated rare term", Some("zzrare -zzthousandth"), []),
        case!("negation on compound term", Some("db-svc -canary"), []),
        case!("wildcard over an object", None, ["/attrs/http/*=\"GET\""]),
        case!(
            "wildcard over an array",
            None,
            ["/attrs/labels/*=\"canary\""]
        ),
        case!(
            "wildcard + exact field",
            None,
            ["/attrs/http/*=\"GET\"", "/attrs/http/method=\"GET\""]
        ),
    ]
}

fn gen_ref_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_jld-ref"))
}
fn gen_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_jld-gen"))
}

fn corpus() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let td = tempfile::tempdir().unwrap();
    let root = td.path().join("corpus");
    let st = Command::new(gen_bin())
        .args([
            "--out",
            root.to_str().unwrap(),
            "--records",
            &RECORDS.to_string(),
            "--files",
            &FILES.to_string(),
            "--seed",
            "42",
        ])
        .status()
        .unwrap();
    assert!(st.success());
    let schema_path = td.path().join("logs.toml");
    fs::write(&schema_path, SCHEMA_TOML).unwrap();
    (td, root, schema_path)
}

fn ref_ids(root: &Path, schema: Option<&Path>, c: &Case) -> BTreeSet<(String, u64)> {
    let mut cmd = Command::new(gen_ref_bin());
    cmd.args(["scan", "--root", root.to_str().unwrap(), "--format", "ids"]);
    if let Some(s) = schema {
        cmd.arg("--schema").arg(s);
    }
    if let Some(q) = c.query() {
        cmd.args(["--query", q]);
    }
    for f in &c.filters {
        cmd.args(["--where", f]);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "jld-ref failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let (p, n) = l.rsplit_once(':').unwrap();
            (p.to_string(), n.parse::<u64>().unwrap())
        })
        .collect()
}

fn ref_scores(root: &Path, schema: Option<&Path>, c: &Case, k: usize) -> Vec<((String, u64), f64)> {
    let mut cmd = Command::new(gen_ref_bin());
    cmd.args([
        "scan",
        "--root",
        root.to_str().unwrap(),
        "--format",
        "scores",
        "--k",
        &k.to_string(),
    ]);
    if let Some(s) = schema {
        cmd.arg("--schema").arg(s);
    }
    if let Some(q) = c.query() {
        cmd.args(["--query", q]);
    }
    for f in &c.filters {
        cmd.args(["--where", f]);
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let (id, s) = l.split_once('\t').unwrap();
            let (p, n) = id.rsplit_once(':').unwrap();
            (
                (p.to_string(), n.parse::<u64>().unwrap()),
                s.parse::<f64>().unwrap(),
            )
        })
        .collect()
}

fn engine_set(coll: &Collection, c: &Case) -> (BTreeSet<(String, u64)>, u64) {
    let snap = coll.snapshot().unwrap();
    let schema = coll.schema();
    let parsed: Vec<Filter> = parse_filters(c.filter_slices()).unwrap();
    let typed: Vec<TypedFilter<'_>> = validate_filters(schema, &parsed).unwrap();
    let q = jld_core::query::parse_optional_query(c.query()).unwrap();
    let count = if q.is_none() && typed.is_empty() {
        snap.count(&[]).unwrap()
    } else {
        snap.search(
            &SearchRequest {
                after: None,
                query: q.as_ref(),
                filters: &typed,
                k: usize::MAX / 2,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap()
        .len() as u64
    };
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: q.as_ref(),
                filters: &typed,
                k: 10_000_000,
                payload: PayloadMode::None,
            },
            None,
        )
        .unwrap();
    (
        hits.iter().map(|h| (h.path.clone(), h.line)).collect(),
        count,
    )
}

fn engine_top(coll: &Collection, c: &Case, k: usize) -> Vec<((String, u64), f32)> {
    let snap = coll.snapshot().unwrap();
    let parsed: Vec<Filter> = parse_filters(c.filter_slices()).unwrap();
    let typed = validate_filters(coll.schema(), &parsed).unwrap();
    let q = jld_core::query::parse_optional_query(c.query()).unwrap();
    snap.search(
        &SearchRequest {
            after: None,
            query: q.as_ref(),
            filters: &typed,
            k,
            payload: PayloadMode::None,
        },
        None,
    )
    .unwrap()
    .iter()
    .map(|h| ((h.path.clone(), h.line), h.score))
    .collect()
}

fn index(root: &Path, schema_toml: Option<&str>) -> (tempfile::TempDir, Collection) {
    let dirs = tempfile::tempdir().unwrap();
    let reg = Registry::with_dirs(dirs.path().join("config"), dirs.path().join("cache"));
    let schema = schema_toml.map(Schema::from_toml).transpose().unwrap();
    reg.add("c", root, schema.as_ref()).unwrap();
    let coll = reg.open("c").unwrap();
    let rep = coll.update(root, &UpdateOptions::default()).unwrap();
    assert_eq!(rep.skipped_lines, 0);
    assert_eq!(rep.records_live as usize, RECORDS);
    (dirs, coll)
}

/// Boundary ties in the reference (equal scores at rank k-1/k) can legitimately reorder
/// members between rank k-1 and beyond; a set mismatch is accepted when every differing
/// record has the same reference score as the last kept one.
fn boundary_tie_explains(
    expected: &[((String, u64), f64)],
    got: &HashSet<(String, u64)>,
    k: usize,
) -> bool {
    if expected.len() <= k {
        return false;
    }
    let cut = expected[k - 1].1;

    expected
        .iter()
        .take(k)
        .filter(|(id, _)| !got.contains(id))
        .chain(expected.iter().skip(k).filter(|(id, _)| got.contains(id)))
        .all(|(_, s)| (s - cut).abs() < 1e-9)
}

#[test]
fn engine_matches_reference_scanner_on_generated_corpus() {
    let (_td, root, schema_path) = corpus();
    let (_dirs, coll) = index(&root, Some(SCHEMA_TOML));
    let expected: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("expected.json")).unwrap()).unwrap();
    for (name, count) in expected["filters"].as_object().unwrap() {
        // Reference agrees with the generator's own bookkeeping. A key is `--where`
        // expressions joined by ` AND `; a bare term is a text term.
        let mut exprs: Vec<&str> = Vec::new();
        let mut terms: Vec<&str> = Vec::new();
        for part in name.split(" AND ") {
            if part.starts_with('/') || part.starts_with('"') {
                exprs.push(part);
            } else {
                terms.push(part);
            }
        }
        let query = if terms.is_empty() {
            None
        } else {
            Some(terms.join(" "))
        };
        let c = Case {
            name: name.clone(),
            query,
            filters: exprs.iter().map(|s| s.to_string()).collect(),
        };
        let r = ref_ids(&root, Some(&schema_path), &c).len();
        assert_eq!(
            r as u64,
            count.as_u64().unwrap(),
            "reference disagrees with generator for {name}"
        );
        // …and so does the engine.
        let (set, _) = engine_set(&coll, &c);
        assert_eq!(
            set.len() as u64,
            count.as_u64().unwrap(),
            "engine disagrees with generator for {name}"
        );
    }
    let mut failures = Vec::new();
    for c in &cases() {
        let (set, count) = engine_set(&coll, c);
        let rset = ref_ids(&root, Some(&schema_path), c);
        if set != rset || count != rset.len() as u64 {
            let only_engine: Vec<_> = set.difference(&rset).take(5).collect();
            let only_ref: Vec<_> = rset.difference(&set).take(5).collect();
            failures.push(format!(
                "{}: engine {} vs ref {} (only engine {:?}, only ref {:?})",
                c.name,
                set.len(),
                rset.len(),
                only_engine,
                only_ref
            ));
        }
        // Top-K ordering for several K values.
        for k in [1usize, 7, 10, 100] {
            let top = engine_top(&coll, c, k);
            let rtop = ref_scores(&root, Some(&schema_path), c, k);
            let got: HashSet<(String, u64)> = top.iter().map(|(id, _)| id.clone()).collect();
            let exp: Vec<_> = rtop.clone();
            if got != exp.iter().map(|(id, _)| id.clone()).collect()
                && !boundary_tie_explains(&exp, &got, k)
            {
                failures.push(format!(
                    "{} (k={k}): top-k sets differ; engine {:?} ref {:?}",
                    c.name,
                    top.iter()
                        .map(|(id, s)| (id, *s))
                        .take(k)
                        .collect::<Vec<_>>(),
                    rtop
                ));
                break;
            }
            // Engine order must be: score desc, then (path, line) asc.
            for w in top.windows(2) {
                let a = &w[0];
                let b = &w[1];
                let ok = a.1 > b.1 || (a.1 == b.1 && a.0 < b.0);
                if !ok {
                    failures.push(format!(
                        "{} (k={k}): engine order violated between {:?} and {:?}",
                        c.name, a, b
                    ));
                    break;
                }
            }
            // Engine scores must be positive and finite for text queries, zero for filter-only.
            for (_, s) in &top {
                if c.query.is_some() && !(*s > 0.0 && s.is_finite()) {
                    failures.push(format!("{} (k={k}): bad score {s}", c.name));
                    break;
                }
                if c.query.is_none() && *s != 0.0 {
                    failures.push(format!(
                        "{} (k={k}): filter-only score must be 0, got {s}",
                        c.name
                    ));
                    break;
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "differential failures:\n{}",
        failures.join("\n")
    );
}

#[test]
fn only_negations_are_rejected_by_both_sides() {
    let (_td, root, _s) = corpus();
    for q in ["-zztenth", "-\"needle_phrase_alpha beta\" -zzrare"] {
        assert!(
            jld_core::query::parse_query(q).is_err(),
            "engine must reject {q}"
        );
        let out = Command::new(gen_ref_bin())
            .args([
                "scan",
                "--root",
                root.to_str().unwrap(),
                "--format",
                "count",
                "--query",
                q,
            ])
            .output()
            .unwrap();
        assert!(!out.status.success(), "reference must reject {q}");
    }
}

#[test]
fn default_schema_matches_reference() {
    let (_td, root, _schema_path) = corpus();
    let (_dirs, coll) = index(&root, None);
    let cases = [
        case!("leaf in nested object", Some("eu-west-1"), []),
        case!("array element", Some("canary"), []),
        case!("http method leaf", Some("PUT"), []),
        case!("trace id leaf", Some("tr-000000000042"), []),
        case!("two clauses across leaves", Some("stable internal"), []),
        case!(
            "phrase across leaves must not match",
            Some("\"stable canary\""),
            []
        ),
        case!("missing", Some("zzz_not_there"), []),
    ];
    let mut failures = Vec::new();
    for c in &cases {
        let (set, _) = engine_set(&coll, c);
        let rset = ref_ids(&root, None, c);
        if set != rset {
            failures.push(format!(
                "{}: engine {} vs ref {}",
                c.name,
                set.len(),
                rset.len()
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn counts_match_planted_expectations() {
    let (_td, root, _s) = corpus();
    let (_dirs, coll) = index(&root, Some(SCHEMA_TOML));
    let snap = coll.snapshot().unwrap();
    let expected: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("expected.json")).unwrap()).unwrap();
    for (term, n) in expected["planted"].as_object().unwrap() {
        if term == "needle_service_api" {
            continue; // not a literal term
        }
        let term = if term == "needle_phrase" {
            "\"needle_phrase_alpha beta\"".to_string()
        } else {
            term.clone()
        };
        let q = parse_query(&term).unwrap();
        let hits = snap
            .search(
                &SearchRequest {
                    after: None,
                    query: Some(&q),
                    filters: &[],
                    k: 10_000_000,
                    payload: PayloadMode::None,
                },
                None,
            )
            .unwrap();
        assert_eq!(hits.len() as u64, n.as_u64().unwrap(), "planted {term}");
    }
    for m in expected["missing_terms"].as_array().unwrap() {
        let q = parse_query(m.as_str().unwrap()).unwrap();
        let hits = snap
            .search(
                &SearchRequest {
                    after: None,
                    query: Some(&q),
                    filters: &[],
                    k: 10,
                    payload: PayloadMode::None,
                },
                None,
            )
            .unwrap();
        assert!(hits.is_empty());
    }
}
