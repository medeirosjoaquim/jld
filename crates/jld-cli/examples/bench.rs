//! §6 release benchmarks. See bench-results/README.md for commands and workloads.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{fs, io::Write, process::Command, sync::Barrier};

use clap::{Parser, Subcommand};
use jld_core::filter::{parse_filters, validate_filters};
use jld_core::query::parse_query;
use jld_core::schema::Schema;
use jld_engine::{Collection, PayloadMode, Registry, SearchRequest, Snapshot, UpdateOptions};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Build and measure three 10M layouts and a separate 8 KiB payload workload.
    Matrix {
        #[arg(long)]
        scratch: PathBuf,
        #[arg(long, default_value = "bench-results")]
        out: PathBuf,
    },
    /// Compare four payload block sizes on the same 1M lines.
    Blocksize {
        #[arg(long)]
        scratch: PathBuf,
    },
    /// Temporarily add a JSONL file to a mutable benchmark corpus during reads.
    Concurrent {
        #[arg(long, default_value = "bench")]
        name: String,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u64).range(1..))]
        seconds: u64,
    },
    /// Index `--corpus` into a scratch collection and report build throughput.
    Build {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long)]
        schema: PathBuf,
        #[arg(long)]
        threads: Option<usize>,
    },
    /// Run the warm query classes against an already indexed collection (XDG dirs from the
    /// environment, like the `jld` binary).
    Query {
        /// Select classes, e.g. --classes mixed,get,broad.
        #[arg(long, value_delimiter = ',', value_enum)]
        classes: Vec<Class>,
        #[arg(long)]
        name: String,
        #[arg(long, default_value_t = 1000)]
        runs: usize,
        #[arg(long, default_value_t = 50)]
        warmup: usize,
        #[arg(long)]
        json: bool,
    },
    /// Build then query.
    All {
        #[arg(long)]
        get_only: bool,
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long)]
        schema: PathBuf,
        #[arg(long)]
        runs: usize,
        #[arg(long)]
        warmup: usize,
        #[arg(long)]
        json: bool,
    },
}

fn main() {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Matrix { scratch, out } => matrix(&scratch, &out),
        Cmd::Blocksize { scratch } => blocksize(&scratch),
        Cmd::Concurrent { name, seconds } => concurrent(&name, seconds),
        Cmd::Build {
            corpus,
            schema,
            threads,
        } => {
            let td = tempfile::tempdir().unwrap();
            build(&corpus, &schema, threads, &td);
        }
        Cmd::Query {
            classes,
            name,
            runs,
            warmup,
            json,
        } => {
            let reg = Registry::new().unwrap();
            let coll = reg.open(&name).unwrap();
            queries(&coll, runs, warmup, json, None, &classes);
        }
        Cmd::All {
            get_only,
            corpus,
            schema,
            runs,
            warmup,
            json,
        } => {
            let dirs = tempfile::tempdir().unwrap();
            let (coll, stats) = build(&corpus, &schema, None, &dirs);
            queries(
                &coll,
                runs,
                warmup,
                json,
                Some(stats),
                if get_only { &[Get] } else { &[] },
            );
        }
    }
}

fn build(
    corpus: &Path,
    schema: &Path,
    threads: Option<usize>,
    dirs: &tempfile::TempDir,
) -> (Collection, serde_json::Value) {
    let schema = Schema::from_file(schema).unwrap();
    let reg = Registry::with_dirs(dirs.path().join("config"), dirs.path().join("cache"));
    let src_bytes: u64 = walk(corpus)
        .map(|p| std::fs::metadata(p).unwrap().len())
        .sum();
    reg.add("bench", corpus, Some(&schema)).unwrap();
    let coll = reg.open("bench").unwrap();
    let opts = UpdateOptions {
        threads: threads.unwrap_or(0),
        ..UpdateOptions::default()
    };
    let t = Instant::now();
    let rep = coll.update(corpus, &opts).unwrap();
    let elapsed = t.elapsed();
    let mib = |b: u64| b as f64 / 1048576.0;
    let peak = proc_counter("status", "VmHWM:");
    let st = coll.status().unwrap();
    let index_bytes = st.disk.index_bytes + st.disk.payload_bytes + st.disk.manifest_bytes;
    println!(
        "build: {} records in {} files, {:.1} MiB source in {:.2}s → {:.1} MiB/s; skipped {}; index {:.1} MiB (ratio {:.3}); segments {}; bytes read {:.1} MiB",
        rep.records_live,
        rep.files_seen,
        mib(src_bytes),
        elapsed.as_secs_f64(),
        mib(src_bytes) / elapsed.as_secs_f64(),
        rep.skipped_lines,
        mib(index_bytes),
        index_bytes as f64 / src_bytes.max(1) as f64,
        st.segments,
        mib(rep.bytes_read)
    );
    // No-change update must read zero source bytes.
    let t = Instant::now();
    let rep2 = coll.update(corpus, &opts).unwrap();
    let update_ms = t.elapsed().as_secs_f64() * 1000.;
    println!(
        "no-change update: {} files unchanged, {} bytes read, {:.3}s",
        rep2.files_unchanged,
        rep2.bytes_read,
        update_ms / 1000.
    );
    let stats = serde_json::json!({
        "build_s":elapsed.as_secs_f64(), "mib_s":mib(src_bytes)/elapsed.as_secs_f64(),
        "peak_kib":peak, "update_ms":update_ms, "update_bytes":rep2.bytes_read,
        "index_bytes":index_bytes, "payload_bytes":st.disk.payload_bytes,
        "ratio":index_bytes as f64/src_bytes.max(1) as f64
    });
    println!("build stats: {stats}");
    (coll, stats)
}

fn walk(dir: &Path) -> impl Iterator<Item = PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .extension()
                .and_then(|s| s.to_str())
                .map(|e| e == "jsonl")
                .unwrap_or(false)
            {
                out.push(p);
            }
        }
    }
    out.into_iter()
}

fn to_base36(mut v: u64) -> String {
    const D: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(D[(v % 36) as usize]);
        v /= 36;
        if v == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

fn proc_counter(file: &str, key: &str) -> Option<u64> {
    fs::read_to_string(format!("/proc/self/{file}"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix(key))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[derive(Clone, Copy, PartialEq, clap::ValueEnum)]
enum Class {
    Keyword,
    Thousandth,
    Mixed,
    Range,
    Service,
    Missing,
    Hundredth,
    Rare,
    Phrase,
    Get,
    Broad,
    BroadJson,
    Filtered,
    Large,
}
use Class::*;
const CLASSES: &[Class] = &[
    Keyword, Thousandth, Mixed, Range, Service, Missing, Hundredth, Rare, Phrase, Get, Broad,
    BroadJson, Filtered,
];

impl Class {
    fn label(self) -> &'static str {
        match self {
            Keyword => "unique keyword K=1 ids",
            Thousandth => "0.1% term K=10 ids",
            Mixed => "10% term + billing + ~1% window K=10 jsonl",
            Range => "range count /status>=500",
            Service => "service count",
            Missing => "missing term K=10 ids",
            Hundredth => "1% term K=10 ids",
            Rare => "rare term K=10 ids",
            Phrase => "1% phrase K=10 ids",
            Get => "random get",
            Broad => "10% term K=10 ids",
            BroadJson => "10% term K=100 jsonl",
            Filtered => "1% term + status K=10 jsonl",
            Large => "8 KiB payloads K=10 jsonl",
        }
    }

    fn run(self, snap: &Snapshot, inputs: &Inputs, i: usize) -> jld_engine::Result<()> {
        let mut filters = Vec::new();
        let mut k = 10;
        let mut payload = PayloadMode::None;
        let text = match self {
            Get => {
                let record = snap.get(&inputs.ids[i % inputs.ids.len()])?;
                assert!(record.is_some(), "missing harvested ID");
                return Ok(());
            }
            Range | Service => {
                let expr = if self == Range {
                    "/status>=500"
                } else {
                    ["/service=\"api\"", "/service=\"web\"", "/service=\"db\""][i % 3]
                };
                let f = parse_filters([expr]).unwrap();
                std::hint::black_box(snap.count(&validate_filters(snap.schema(), &f).unwrap())?);
                return Ok(());
            }
            Keyword => {
                filters = parse_filters([&inputs.traces[i % inputs.traces.len()]]).unwrap();
                k = 1;
                None
            }
            Mixed => {
                payload = PayloadMode::Record;
                let start = inputs.center + (i * 37 % 1000) as u64;
                filters = parse_filters([
                    "/service=\"billing\"".to_string(),
                    format!("/ts>={start}"),
                    format!("/ts<{}", start + inputs.width),
                ])
                .unwrap();
                Some("zztenth")
            }
            Missing => Some(["absentzero", "absentone", "absenttwo"][i % 3]),
            Thousandth => Some("zzthousandth"),
            Hundredth => Some("zzhundredth"),
            Rare => Some("zzrare"),
            Phrase => Some("\"needle_phrase_alpha beta\""),
            Broad => Some("zztenth"),
            BroadJson => {
                payload = PayloadMode::Record;
                k = 100;
                Some("zztenth")
            }
            Filtered => {
                payload = PayloadMode::Record;
                let expr = ["/status>=500", "/status>=502", "/status>=503"][i % 3];
                filters = parse_filters([expr]).unwrap();
                Some("zzhundredth")
            }
            Large => {
                payload = PayloadMode::Record;
                Some(
                    [
                        "zzthousandth retry",
                        "zzthousandth cache",
                        "zzthousandth job",
                        "zzthousandth replica",
                    ][i % 4],
                )
            }
        };
        let query = text.map(|q| parse_query(q).unwrap());
        let typed = validate_filters(snap.schema(), &filters).unwrap();
        let hits = snap.search(
            &SearchRequest {
                after: None,
                query: query.as_ref(),
                filters: &typed,
                k,
                payload,
            },
            None,
        )?;
        if self == Large {
            assert_eq!(hits.len(), 10);
        }
        std::hint::black_box(hits);
        Ok(())
    }
}

struct Inputs {
    traces: Vec<String>,
    ids: Vec<String>,
    center: u64,
    width: u64,
}

impl Inputs {
    fn new(snap: &Snapshot) -> Self {
        let n = snap.num_docs();
        assert!(n > 0);
        // SplitMix64, fixed seed, sampled without replacement.
        let mut state = 42u64;
        let mut seen = std::collections::HashSet::new();
        let mut traces = Vec::new();
        let mut ids = Vec::new();
        while ids.len() < n.min(1000) as usize {
            state = state.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            let index = (((z ^ (z >> 31)) as u128 * n as u128) >> 64) as u64;
            if !seen.insert(index) {
                continue;
            }
            let literal = format!("/trace=\"tr-{:0>12}\"", to_base36(index));
            let f = parse_filters([&literal]).unwrap();
            let tf = validate_filters(snap.schema(), &f).unwrap();
            let mut hits = snap
                .search(
                    &SearchRequest {
                        after: None,
                        query: None,
                        filters: &tf,
                        k: 1000,
                        payload: PayloadMode::None,
                    },
                    None,
                )
                .unwrap();
            assert_eq!(hits.len(), 1, "expected unique jld-gen trace {literal}");
            ids.push(hits.pop().unwrap().id);
            traces.push(literal);
        }
        // File timelines overlap on the 100-file layout. Near the midpoint each
        // second represents ~100 records there and one on the other two layouts.
        let files = snap.manifest().files.len() as u64;
        let per_file = n / files;
        let width = (per_file.max(files * 1000) / 100).max(1);
        let center = 1735689600 + ((files - 1) * 1000 + per_file).saturating_sub(width + 1000) / 2;
        Self {
            ids,
            traces,
            center,
            width,
        }
    }
}

fn report(
    class: Class,
    samples: &mut [Duration],
    bytes: Option<u64>,
    peak: Option<u64>,
) -> serde_json::Value {
    samples.sort_unstable();
    let runs = samples.len();
    let pct = |p: f64| samples[((runs - 1) as f64 * p).round() as usize].as_secs_f64() * 1000.;
    let mean = samples.iter().sum::<Duration>().as_secs_f64() * 1000. / runs as f64;
    let display = |n: Option<u64>| n.map_or_else(|| "n/a".to_string(), |v| v.to_string());
    let name = class.label();
    println!(
        "{name:<43} n={runs:5} p50={:8.3} ms  p95={:8.3} ms  p99={:8.3} ms  mean={mean:8.3} ms  thr={:9.1}/s  rchar={} B  VmHWM={} KiB",
        pct(0.5),
        pct(0.95),
        pct(0.99),
        1000. / mean,
        display(bytes),
        display(peak)
    );
    serde_json::json!({"name":name,"runs":runs,"p50_ms":pct(0.5),"p95_ms":pct(0.95),"p99_ms":pct(0.99),"mean_ms":mean,"throughput":1000./mean,"rchar":bytes,"peak_kib":peak})
}

fn queries(
    coll: &Collection,
    runs: usize,
    warmup: usize,
    json: bool,
    build: Option<serde_json::Value>,
    selected: &[Class],
) {
    assert!(runs > 0);
    let snap = coll.snapshot().unwrap();
    let n = snap.num_docs();
    let total_bytes = snap.manifest().files.iter().map(|f| f.size).sum::<u64>();
    println!(
        "warm: {n} records, {} source bytes, {} files, {} segments, {warmup} warmups then {runs} runs per class",
        total_bytes,
        snap.manifest().files.len(),
        snap.num_segments()
    );
    let inputs = Inputs::new(&snap);
    let classes: &[Class] = if !selected.is_empty() {
        selected
    } else if total_bytes / n == 8192 {
        &[Large]
    } else {
        CLASSES
    };
    let mut results = Vec::new();
    for &class in classes {
        for i in 0..warmup {
            class.run(&snap, &inputs, i).unwrap();
        }
        let mut samples = Vec::with_capacity(runs);
        let before = proc_counter("io", "rchar:");
        for i in warmup..warmup + runs {
            let t = Instant::now();
            class.run(&snap, &inputs, i).unwrap();
            samples.push(t.elapsed());
        }
        let bytes = before.and_then(|b| proc_counter("io", "rchar:")?.checked_sub(b));
        results.push(report(
            class,
            &mut samples,
            bytes,
            proc_counter("status", "VmHWM:"),
        ));
    }
    if json {
        println!(
            "{}",
            serde_json::json!({"records":n,"source_bytes":total_bytes,"build":build,"timings":results})
        );
    }
}

fn concurrent(name: &str, seconds: u64) {
    let reg = Registry::new().unwrap();
    let coll = reg.open(name).unwrap();
    let root = PathBuf::from(reg.get(name).unwrap().root);
    let initial = coll.snapshot().unwrap();
    let inputs = Inputs::new(&initial);
    let id = &inputs.ids[0];
    let expected = initial.get(id).unwrap().unwrap();
    let n = initial.num_docs();
    let mut samples = vec![vec![]; CLASSES.len()];
    let barrier = Barrier::new(9);
    let mut errors = 0;
    let mut observed = 0;
    let mut checks = 0;
    let mut added = tempfile::Builder::new()
        .prefix("bench-")
        .suffix(".jsonl")
        .tempfile_in(&root)
        .unwrap();
    println!(
        "8 readers, {seconds}s, {n} records initially. Re-pin every 100 timed operations. Check stable ID after each operation."
    );
    std::thread::scope(|scope| {
        let mut handles = vec![];
        for reader in 0..8 {
            let (coll, inputs, barrier, expected) = (&coll, &inputs, &barrier, &expected);
            handles.push(scope.spawn(move || {
                let mut local = vec![vec![]; CLASSES.len()];
                let mut snap = coll.snapshot().unwrap();
                let mut errors = 0;
                let mut seen = false;
                let mut count = 0;
                barrier.wait();
                let end = Instant::now() + Duration::from_secs(seconds);
                while Instant::now() < end {
                    if count > 0 && count % 100 == 0 {
                        match coll.snapshot() {
                            Ok(next) => {
                                snap = next;
                                seen |= snap.num_docs() == n + 1;
                            }
                            Err(_) => errors += 1,
                        }
                    }
                    let idx = (count + reader) % CLASSES.len();
                    let i = reader * 113 + count / CLASSES.len();
                    let t = Instant::now();
                    let result = CLASSES[idx].run(&snap, inputs, i);
                    let duration = t.elapsed();
                    if result.is_err() {
                        errors += 1;
                    } else {
                        local[idx].push(duration);
                    }
                    if !matches!(snap.get(id),Ok(Some(ref bytes)) if bytes==expected) {
                        errors += 1;
                    }
                    count += 1;
                }
                (local, errors, seen, count)
            }));
        }
        barrier.wait();
        let start = Instant::now();
        writeln!(
            added,
            "{{\"message\":\"concurrency marker\",\"trace\":\"bench-marker\"}}"
        )
        .unwrap();
        added.as_file().sync_all().unwrap();
        let rep = coll.update(&root, &UpdateOptions::default()).unwrap();
        println!(
            "update added one record in {:.3}s, {} live",
            start.elapsed().as_secs_f64(),
            rep.records_live
        );
        assert_eq!(rep.records_live, n + 1);
        for handle in handles {
            let (local, e, seen, count) = handle.join().unwrap();
            errors += e;
            observed += usize::from(seen);
            checks += count;
            for (dest, mut batch) in samples.iter_mut().zip(local) {
                dest.append(&mut batch);
            }
        }
    });
    added.close().unwrap();
    assert_eq!(
        coll.update(&root, &UpdateOptions::default())
            .unwrap()
            .records_live,
        n
    );
    println!(
        "errors={errors} stable ID checks={checks} readers observing the new snapshot={observed}/8"
    );
    println!(
        "Latency pooled over readers. Throughput is inverse mean service time. Process counters cannot be attributed to overlapping classes."
    );
    for (&class, s) in CLASSES.iter().zip(&mut samples) {
        report(class, s, None, None);
    }
    assert_eq!(errors, 0);
    assert_eq!(observed, 8);
}

fn generate(scratch: &Path, records: u64, files: u32, bytes: usize) -> tempfile::TempDir {
    fs::create_dir_all(scratch).unwrap();
    let df = Command::new("df").arg("-Pk").arg(scratch).output().unwrap();
    assert!(df.status.success());
    let space = String::from_utf8(df.stdout).unwrap();
    let available: u64 = space
        .lines()
        .last()
        .unwrap()
        .split_whitespace()
        .nth(3)
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        available * 1024 >= (100u64 << 30) + records * bytes as u64 * 3,
        "insufficient disk headroom"
    );
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let root = dir.path();
    let bin = std::env::current_exe().unwrap();
    let generator = bin.parent().unwrap().parent().unwrap().join("jld-gen");
    let status = Command::new(generator)
        .arg("--out")
        .arg(root)
        .args([
            "--records",
            &records.to_string(),
            "--files",
            &files.to_string(),
            "--seed",
            "42",
            "--record-bytes",
            &bytes.to_string(),
        ])
        .status()
        .unwrap();
    assert!(status.success());
    if files == 10_000 {
        let mut paths: Vec<_> = walk(root).collect();
        paths.sort();
        assert_eq!(paths.len(), 10000);
        for (i, group) in paths.chunks(100).enumerate() {
            let dest = root.join(format!("batch-{i:03}"));
            fs::create_dir(&dest).unwrap();
            for p in group {
                fs::rename(p, dest.join(p.file_name().unwrap())).unwrap();
            }
        }
        fs::remove_dir_all(root.join("logs")).unwrap();
    }
    fs::write(
        root.join("schema.toml"),
        r#"include = ["**/*.jsonl"]
mode = "mutable"
text = [{ path = "/message", boost = 1.0 }]
keyword = ["/service", "/trace", "/level"]
integer = ["/ts", "/status"]
boolean = []
"#,
    )
    .unwrap();
    // The writer stores timestamp trust at ingestion, so age even the last
    // generated file past the racy window before starting the build timer.
    std::thread::sleep(
        Duration::from_nanos(jld_engine::writer::RACY_WINDOW_NS) + Duration::from_millis(100),
    );
    dir
}

// A fresh process gives each build its own VmHWM and block-size environment.
fn measure(root: &Path, runs: usize, block: Option<u64>) -> (String, serde_json::Value) {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env("TMPDIR", root)
        .env_remove("JLD_PAYLOAD_BLOCK_BYTES")
        .args(["all", "--corpus"])
        .arg(root)
        .arg("--schema")
        .arg(root.join("schema.toml"))
        .args(["--runs", &runs.to_string(), "--warmup", "50", "--json"]);
    if let Some(size) = block {
        cmd.env("JLD_PAYLOAD_BLOCK_BYTES", size.to_string())
            .arg("--get-only");
    }
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let (raw, json) = stdout.trim_end().rsplit_once('\n').unwrap();
    let stats: serde_json::Value = serde_json::from_str(json).unwrap();
    let expected = fs::read_to_string(root.join("expected.json")).unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&expected).unwrap();
    assert_eq!(stats["records"], manifest["records"]);
    assert_eq!(stats["source_bytes"], manifest["bytes"]);
    (format!("{raw}\nexpected.json:\n{expected}"), stats)
}

fn matrix(scratch: &Path, out: &Path) {
    fs::create_dir_all(out).unwrap();
    let mut md = String::from(
        "# 10M records by file layout\n\nSeed 42, 1,024 bytes per line. Each link includes raw warm timings (50 warmups + 300 measurements per class), build and expected counts. Index includes payload and manifests. RSS is the process high-water mark through commit. Update bytes count source content only.\n\n| Files | Build s | MiB/s | RSS MiB | Update ms | Update B | Index B | Source B | Index/source |\n|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n",
    );
    let mut layouts = vec![];
    for files in [100, 1, 10000] {
        let dir = generate(scratch, 10_000_000, files, 1024);
        let (raw, stats) = measure(dir.path(), 300, None);
        let file = format!("matrix-10m-{files}.txt");
        fs::write(out.join(&file), raw).unwrap();
        let b = &stats["build"];
        md.push_str(&format!(
            "| [{files}]({file}) | {:.2} | {:.1} | {} | {:.2} | {} | {} | {} | {:.4} |\n",
            b["build_s"].as_f64().unwrap(),
            b["mib_s"].as_f64().unwrap(),
            b["peak_kib"]
                .as_f64()
                .map_or_else(|| "n/a".to_string(), |kb| format!("{:.1}", kb / 1024.)),
            b["update_ms"].as_f64().unwrap(),
            b["update_bytes"],
            b["index_bytes"],
            stats["source_bytes"],
            b["ratio"].as_f64().unwrap()
        ));
        layouts.push(stats);
    }
    md.push_str("\nThe 10,000 files are grouped 100 per directory. The mixed query uses billing (~3% of records) and a moving window near the midpoint covering about 1% of records. Its window differs from the original fixed 100 seconds.\n\n## Warm library p95 in milliseconds\n\n| Class | 100 files | 1 file | 10,000 files |\n|---|---:|---:|---:|\n");
    for (i, class) in CLASSES.iter().enumerate() {
        md.push_str(&format!("| {} |", class.label()));
        for stats in &layouts {
            md.push_str(&format!(
                " {:.3} |",
                stats["timings"][i]["p95_ms"].as_f64().unwrap()
            ));
        }
        md.push('\n');
    }
    fs::write(out.join("matrix-10m.md"), md).unwrap();
    let dir = generate(scratch, 1_000_000, 100, 8192);
    let (raw, _) = measure(dir.path(), 1000, None);
    fs::write(out.join("large-payload-1m.txt"), raw).unwrap();
}

fn blocksize(scratch: &Path) {
    let dir = generate(scratch, 1_000_000, 100, 1024);
    println!(
        "Warm random get per independent collection, seed 42. Compression = source / payload (data + block index)."
    );
    for size in [65536, 262144, 1048576, 4194304] {
        let (raw, stats) = measure(dir.path(), 1000, Some(size));
        let payload = stats["build"]["payload_bytes"].as_u64().unwrap();
        println!(
            "\nblock={size} B  payload={payload} B  compression={:.3}x",
            stats["source_bytes"].as_f64().unwrap() / payload as f64
        );
        println!("{}", raw.split_once("expected.json:").unwrap().0.trim_end());
    }
}
