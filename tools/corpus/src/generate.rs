use anyhow::{Result, ensure};
use clap::Parser;
use rand::{RngExt, SeedableRng, rngs::StdRng};
use rayon::prelude::*;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{BufWriter, Write},
    path::PathBuf,
};

#[derive(Parser)]
pub struct Generate {
    #[arg(long)]
    pub out: PathBuf,
    #[arg(long, default_value_t = 10_000_000)]
    records: u64,
    /// Target bytes per valid line including newline. Longer records are never truncated.
    #[arg(long, default_value_t = 1024)]
    record_bytes: usize,
    #[arg(long, default_value_t = 100)]
    files: u32,
    #[arg(long, default_value_t = 42)]
    seed: u64,
    #[arg(long,default_value="logs",value_parser=["logs"])]
    template: String,
    #[arg(long)]
    expected: Option<PathBuf>,
    #[arg(long, default_value_t = 0.)]
    invalid_rate: f64,
    #[arg(long)]
    crlf: bool,
    #[arg(long)]
    pub json: bool,
}

const START: u64 = 1735689600;
const TERMS: [&str; 6] = [
    "needle_rare",
    "needle_thousandth",
    "needle_hundredth",
    "needle_tenth",
    "needle_phrase_alpha beta",
    "needle_service_api",
];
/// Single-token twins of `TERMS`, written right after them so a benchmark can select a
/// term of known frequency with a plain one-token query (the underscore forms analyze to
/// phrases because `_` is a separator).
const ALIASES: [&str; 6] = [
    "zzrare",
    "zzthousandth",
    "zzhundredth",
    "zztenth",
    "zzphrasealpha",
    "zzsvcapi",
];
const BAD: [&[u8]; 5] = [
    b"[1,2]",
    b"{\"ts\":",
    b"{\"s\":\"\xff\"}",
    br#"{"x":1,"x":2}"#,
    b"",
];
const MESSAGES: [&str; 12] = [
    "Upstream timeout after retry while calling",
    "Connection established to",
    "Invalid session returned by",
    "Cache miss fetching profile from",
    "Request completed by",
    "Rate limit exceeded on",
    "Waiting for replica on",
    "Health check passed for",
    "Circuit breaker opened for",
    "Background job dispatched to",
    "Refreshed credentials for",
    "Retry queued for",
];

#[derive(Default)]
struct Counts {
    records: u64,
    bytes: u64,
    invalid: u64,
    blank: u64,
    planted: [u64; 6],
    alias: [u64; 6],
    filters: [u64; 7],
    samples: BTreeMap<String, u64>,
}
#[derive(Serialize)]
pub struct Manifest {
    seed: u64,
    pub records: u64,
    pub files: u32,
    pub bytes: u64,
    invalid_lines: u64,
    blank_lines: u64,
    planted: BTreeMap<&'static str, u64>,
    filters: BTreeMap<String, u64>,
    missing_terms: [&'static str; 2],
    trace_samples: Vec<String>,
}

fn trace(mut i: u64) -> String {
    let mut bytes = *b"tr-000000000000";
    for b in bytes[3..].iter_mut().rev() {
        *b = b"0123456789abcdefghijklmnopqrstuvwxyz"[(i % 36) as usize];
        i /= 36;
    }
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn pick<T: Copy>(rng: &mut StdRng, choices: &[(u8, T)]) -> T {
    let roll = rng.random_range(0..100);
    choices.iter().find(|(limit, _)| roll < *limit).unwrap().1
}

impl Generate {
    fn boundary(&self, f: u32) -> u64 {
        (f as u128 * self.records as u128 / self.files as u128) as u64
    }
    // Find the approximate first percentile of overlapping file timelines before jitter.
    fn window_end(&self) -> u64 {
        let mut lo = START + 1;
        let mut hi = START + self.files as u64 * 1000 + self.records;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let count: u64 = (0..self.files)
                .map(|f| {
                    let len = self.boundary(f + 1) - self.boundary(f);
                    len.min(mid.saturating_sub(START + f as u64 * 1000))
                })
                .sum();
            if count >= self.records.div_ceil(100) {
                hi = mid
            } else {
                lo = mid + 1
            }
        }
        lo
    }

    fn write_file(&self, f: u32, end: u64) -> Result<Counts> {
        let dir = self
            .out
            .join(["logs", "logs/2024", "logs/2025"][f as usize % 3]);
        let mut writer = BufWriter::with_capacity(
            256 * 1024,
            File::create(dir.join(format!("app-{:04}.jsonl", f + 1)))?,
        );
        let mut c = Counts::default();
        let first = self.boundary(f);
        let mut line = Vec::with_capacity(1200);
        for i in first..self.boundary(f + 1) {
            line.clear();
            let mut rng = StdRng::seed_from_u64(self.seed ^ i);
            let crlf = rng.random_bool(0.02) && self.crlf;
            let corrupt = rng.random::<f64>() < self.invalid_rate;
            if corrupt {
                let bad = BAD[rng.random_range(0..BAD.len())];
                if bad.is_empty() {
                    c.blank += 1
                } else {
                    c.invalid += 1
                }
                line.extend_from_slice(bad);
            } else {
                let j = i - first;
                let jitter = rng.random_bool(0.5);
                let ts = START + f as u64 * 1000 + j + u64::from(j > 0 && jitter);
                let service = pick(
                    &mut rng,
                    &[
                        (30, "api"),
                        (50, "web"),
                        (62, "db"),
                        (72, "auth"),
                        (80, "payments"),
                        (86, "search"),
                        (91, "cache"),
                        (95, "worker"),
                        (98, "billing"),
                        (100, "ml"),
                    ],
                );
                let status = pick(
                    &mut rng,
                    &[
                        (70, 200),
                        (80, 404),
                        (88, 500),
                        (93, 502),
                        (97, 503),
                        (100, 504),
                    ],
                );
                let level = pick(
                    &mut rng,
                    &[(60, "info"), (80, "warn"), (95, "error"), (100, "debug")],
                );
                let latency = rng.random_range(1..5000);
                let host = rng.random_range(1..200);
                let req = rng.random::<u64>();
                let mut message = format!(
                    "{} {service}-svc on node-{host}.internal in {latency}ms (req {req:016x})",
                    MESSAGES[rng.random_range(0..MESSAGES.len())]
                );
                for (rate, suffix) in [
                    (0.05, " Ünïcödé façade"),
                    (0.03, " 日本語 テスト"),
                    (0.01, " 🚨 alert"),
                    (0.02, "\ncontext: \"gateway\""),
                ] {
                    if rng.random_bool(rate) {
                        message.push_str(suffix)
                    }
                }
                let stride = (self.records / 10).max(1);
                let rare = i % stride == 7.min(stride - 1) && i / stride < 10;
                let api = service == "api";
                let tenth = i % 10 == 0;
                let hundredth = i % 100 == 0;
                let flags = [
                    rare,
                    i % 1000 == 0,
                    hundredth,
                    tenth,
                    i % 100 == 13,
                    hundredth && api,
                ];
                for (k, flag) in flags.into_iter().enumerate() {
                    if flag {
                        message.push(' ');
                        message.push_str(TERMS[k]);
                        c.planted[k] += 1;
                        message.push(' ');
                        message.push_str(ALIASES[k]);
                        c.alias[k] += 1;
                    }
                }
                let both = api && status >= 500;
                for (n, hit) in c.filters.iter_mut().zip([
                    status >= 500,
                    api,
                    both,
                    both && tenth,
                    both && hundredth,
                    both && rare,
                    ts < end,
                ]) {
                    *n += u64::from(hit)
                }
                let trace = trace(i);
                if c.samples.len() < 2 {
                    *c.samples.entry(trace.clone()).or_default() += 1;
                }
                let labels = ["retry", "timeout", "edge", "canary", "stable", "internal"];
                let label_start = rng.random_range(0..4);
                let region =
                    ["us-east-1", "eu-west-1", "ap-south-1", "us-west-2"][rng.random_range(0..4)];
                let pod = format!("{service}-{:05x}", rng.random_range(0..0x100000));
                let method = ["GET", "POST", "PUT", "DELETE"][rng.random_range(0..4)];
                let record = serde_json::json!({
                    "ts": ts, "service": service, "status": status, "level": level,
                    "message": message, "trace": trace, "pod": pod,
                    "attrs": {
                        "region": region, "attempt": rng.random_range(1..=5), "latency_ms": latency,
                        "labels": &labels[label_start..label_start+rng.random_range(1..=3)],
                        "http": {
                            "method": method,
                            "route": format!("/v1/{service}/requests/{req:016x}"),
                            "response_bytes": rng.random_range(0..1000000),
                            "protocol": "HTTP/2", "user_agent": "gateway-client/2.7 (linux; x86_64)"
                        },
                        "deployment": {
                            "cluster": format!("prod-{region}"), "namespace": "applications",
                            "node": format!("node-{host}.internal"),
                            "container": format!("registry.internal/platform/{service}:2025.01.01")
                        },
                        "span_id": format!("{:016x}",rng.random::<u64>()),
                        "request_id": format!("{req:016x}")
                    }
                });
                serde_json::to_writer(&mut line, &record)?;
                line.pop();
                line.extend_from_slice(b",\"padding\":\"");
                let target = line
                    .len()
                    .max(self.record_bytes.saturating_sub(3 + usize::from(crlf)));
                while line.len() < target {
                    let bits = rng.random::<u64>();
                    for shift in 0..16 {
                        line.push(b"0123456789abcdef"[((bits >> (4 * shift)) & 15) as usize]);
                    }
                }
                line.truncate(target);
                line.extend_from_slice(b"\"}");
            }
            if crlf {
                line.push(b'\r')
            }
            line.push(b'\n');
            writer.write_all(&line)?;
            c.bytes += line.len() as u64;
            c.records += 1;
        }
        writer.flush()?;
        writer.get_ref().sync_all()?;
        Ok(c)
    }

    pub fn run(&self) -> Result<Manifest> {
        ensure!(self.record_bytes > 0, "record-bytes must be positive");
        ensure!(self.files > 0, "files must be positive");
        ensure!(
            self.records <= 36u64.pow(12),
            "too many records for 12-digit traces"
        );
        ensure!(
            (0.0..=1.0).contains(&self.invalid_rate),
            "invalid-rate must be in [0,1]"
        );
        for dir in ["logs/2024", "logs/2025"] {
            fs::create_dir_all(self.out.join(dir))?
        }
        let end = self.window_end();
        let parts: Vec<_> = (0..self.files)
            .into_par_iter()
            .map(|f| self.write_file(f, end))
            .collect::<Result<_>>()?;
        let mut total = Counts::default();
        let files = parts.len() as u32;
        for p in parts {
            total.records += p.records;
            total.bytes += p.bytes;
            total.invalid += p.invalid;
            total.blank += p.blank;
            for (a, b) in total.filters.iter_mut().zip(p.filters) {
                *a += b
            }
            for (a, b) in total.alias.iter_mut().zip(p.alias) {
                *a += b;
            }
            for (a, b) in total.planted.iter_mut().zip(p.planted) {
                *a += b
            }
            total
                .samples
                .extend(p.samples.into_iter().take(2 - total.samples.len()));
        }
        let status = "/status>=500";
        let api = r#"/service="api""#;
        let both = format!("{status} AND {api}");
        let keys = [
            status.into(),
            api.into(),
            both.clone(),
            format!("{both} AND needle_tenth"),
            format!("{both} AND needle_hundredth"),
            format!("{both} AND needle_rare"),
            format!("/ts>={START} AND /ts<{end}"),
        ];
        let mut filters: BTreeMap<_, _> = keys.into_iter().zip(total.filters).collect();
        for (sample, hits) in &total.samples {
            filters.insert(format!(r#"/trace="{sample}""#), *hits);
        }
        let mut terms = TERMS;
        terms[4] = "needle_phrase";
        let mut planted: BTreeMap<&'static str, u64> =
            terms.into_iter().zip(total.planted).collect();
        for (alias, n) in ALIASES.into_iter().zip(total.alias) {
            planted.insert(alias, n);
        }
        let manifest = Manifest {
            seed: self.seed,
            files,
            records: total.records,
            bytes: total.bytes,
            invalid_lines: total.invalid,
            blank_lines: total.blank,
            filters,
            planted,
            missing_terms: ["needle_absent", "zzz_not_there"],
            trace_samples: total.samples.into_keys().collect(),
        };
        let dest = self
            .expected
            .clone()
            .unwrap_or_else(|| self.out.join("expected.json"));
        let mut out = BufWriter::new(File::create(dest)?);
        serde_json::to_writer_pretty(&mut out, &manifest)?;
        writeln!(out)?;
        out.flush()?;
        out.get_ref().sync_all()?;
        Ok(manifest)
    }
}
