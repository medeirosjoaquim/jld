use crate::{
    Filter, Pointer, Schema, analyze,
    framing::{self, Record, Stats},
    query,
};
use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use globset::{GlobBuilder, GlobSetBuilder};
use rayon::prelude::*;
use serde_json::Value;
use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashSet},
    fs::{self, File},
    io::{self, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::Instant,
};

#[derive(Args)]
pub struct Scan {
    #[arg(long)]
    root: PathBuf,
    /// Repeat for multiple globs. Defaults to schema includes or **/*.jsonl.
    #[arg(long)]
    include: Vec<String>,
    #[arg(long)]
    schema: Option<PathBuf>,
    #[arg(long = "where", value_name = "EXPR")]
    predicates: Vec<String>,
    #[arg(long, value_name = "TEXT")]
    query: Option<String>,
    /// Limit ranked results. By default scores includes all hits.
    #[arg(long)]
    k: Option<usize>,
    #[arg(long, value_enum, default_value = "count")]
    format: Format,
    /// Comma-separated relative paths, or @FILE for newline-separated paths.
    #[arg(long, value_delimiter = ',', value_name = "LIST")]
    files: Vec<String>,
    #[arg(long, value_name = "T")]
    threads: Option<usize>,
    #[arg(long)]
    stats: bool,
}
#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Format {
    Count,
    Ids,
    Raw,
    Jsonl,
    Scores,
}

fn walk(root: &Path, dir: &Path, paths: &mut Vec<String>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(root, &entry.path(), paths)?
        } else if kind.is_file() {
            paths.push(
                entry
                    .path()
                    .strip_prefix(root)?
                    .to_str()
                    .context("non-UTF8 path")?
                    .to_owned(),
            )
        }
    }
    Ok(())
}

impl Scan {
    fn discover(&self, schema: Option<&Schema>) -> Result<Vec<String>> {
        ensure!(
            self.root.symlink_metadata()?.is_dir(),
            "root must be a directory"
        );
        let patterns = if self.include.is_empty() {
            schema.map_or(&self.include, |s| &s.include)
        } else {
            &self.include
        };
        let mut globs = GlobSetBuilder::new();
        if patterns.is_empty() {
            globs.add(GlobBuilder::new("**/*.jsonl").build()?);
        }
        for p in patterns {
            globs.add(GlobBuilder::new(p).literal_separator(true).build()?);
        }
        let globs = globs.build()?;
        let mut selected = HashSet::new();
        for arg in &self.files {
            if let Some(list) = arg.strip_prefix('@') {
                selected.extend(fs::read_to_string(list)?.lines().map(str::to_owned))
            } else {
                selected.insert(arg.clone());
            }
        }
        let mut paths = vec![];
        walk(&self.root, &self.root, &mut paths)?;
        paths.retain(|p| globs.is_match(p) && (self.files.is_empty() || selected.contains(p)));
        paths.sort();
        Ok(paths)
    }
}

struct TypeCheck {
    path: Pointer,
    accepts: fn(&Value) -> bool,
}

struct Plan {
    checks: Vec<TypeCheck>,
    clauses: Vec<Vec<String>>,
    /// `-term` / `-"phrase"` clauses: a document matching any of them is not eligible.
    excluded: Vec<Vec<String>>,
    filters: Vec<Filter>,
    fields: Vec<(Option<Pointer>, f64)>,
}

fn leaves<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Object(o) => o.values().for_each(|v| leaves(v, out)),
        Value::Array(a) => a.iter().for_each(|v| leaves(v, out)),
        _ => (),
    }
}

#[derive(Default)]
struct FieldDoc {
    length: u64,
    occurrences: Vec<u64>,
    present: Vec<bool>,
}
impl Plan {
    fn new(args: &Scan, schema: Option<&Schema>) -> Result<Self> {
        let (clauses, excluded) = args
            .query
            .as_deref()
            .map(query)
            .transpose()?
            .unwrap_or_default();
        let filters = args
            .predicates
            .iter()
            .map(|p| Filter::parse(p, schema).with_context(|| format!("bad filter {p}")))
            .collect::<Result<_>>()?;
        let mut fields = vec![];
        let mut checks = vec![];
        if let Some(s) = schema {
            for (list, accepts) in [
                (&s.integer, Value::is_i64 as fn(&Value) -> bool),
                (&s.boolean, Value::is_boolean),
                (&s.keyword, Value::is_string),
                (&s.datetime, |v: &Value| crate::datetime_value(v).is_some()),
            ] {
                let mut seen = HashSet::new();
                for path in list {
                    let parsed = Pointer::parse(path)?;
                    if args.stats {
                        checks.push(TypeCheck {
                            path: parsed,
                            accepts,
                        });
                    }
                    ensure!(seen.insert(path), "duplicate field {path}")
                }
            }
            let mut seen = HashSet::new();
            for field in &s.text {
                ensure!(
                    seen.insert(&field.path),
                    "duplicate text field {}",
                    field.path
                );
                ensure!(field.boost.is_finite() && field.boost > 0., "invalid boost");
                if args.stats {
                    checks.push(TypeCheck {
                        path: Pointer::parse(&field.path)?,
                        accepts: Value::is_string,
                    });
                }
                fields.push((Some(Pointer::parse(&field.path)?), field.boost))
            }
        } else {
            fields.push((None, 1.))
        }
        Ok(Self {
            checks,
            clauses,
            excluded,
            filters,
            fields,
        })
    }

    fn document(&self, v: &Value, statistics: bool, errors: &mut u64) -> Vec<FieldDoc> {
        self.fields
            .iter()
            .map(|(path, _)| {
                let mut strings = vec![];
                if let Some(p) = path {
                    for value in p.values(v) {
                        if let Some(s) = value.as_str() {
                            strings.push(s)
                        }
                    }
                } else {
                    leaves(v, &mut strings)
                }
                let mut doc = FieldDoc::default();
                if statistics {
                    doc.present
                        .resize(self.clauses.iter().map(Vec::len).sum(), false)
                } else {
                    doc.occurrences
                        .resize(self.clauses.len() + self.excluded.len(), 0)
                }
                for s in strings {
                    let Ok(tokens) = analyze(s) else {
                        *errors += 1;
                        continue;
                    };
                    doc.length += tokens.len() as u64;
                    if statistics {
                        for (flag, term) in
                            doc.present.iter_mut().zip(self.clauses.iter().flatten())
                        {
                            *flag |= tokens.contains(term)
                        }
                    } else {
                        for (tf, clause) in doc
                            .occurrences
                            .iter_mut()
                            .zip(self.clauses.iter().chain(&self.excluded))
                        {
                            *tf += tokens
                                .windows(clause.len())
                                .filter(|w| *w == clause.as_slice())
                                .count() as u64;
                        }
                    }
                }
                doc
            })
            .collect()
    }
}

struct FieldStats {
    length: u64,
    df: Vec<u64>,
}
struct Weight {
    average: f64,
    idf: Vec<f64>,
    boost: f64,
}
fn open(root: &Path, path: &str) -> Result<BufReader<File>> {
    Ok(BufReader::with_capacity(
        128 * 1024,
        File::open(root.join(path)).with_context(|| format!("opening {path}"))?,
    ))
}

impl Plan {
    fn weights(&self, root: &Path, paths: &[String]) -> Result<(Vec<Weight>, Stats)> {
        let empty = || {
            self.fields
                .iter()
                .map(|_| FieldStats {
                    length: 0,
                    df: vec![0; self.clauses.iter().map(Vec::len).sum()],
                })
                .collect::<Vec<_>>()
        };
        let partial: Vec<_> = paths
            .par_iter()
            .map(|path| -> Result<_> {
                let mut fields = empty();
                let mut errors = 0;
                let mut stats = framing::read(open(root, path)?, path, |r| {
                    for (f, d) in fields
                        .iter_mut()
                        .zip(self.document(&r.value, true, &mut errors))
                    {
                        f.length += d.length;
                        for (df, flag) in f.df.iter_mut().zip(d.present) {
                            *df += u64::from(flag)
                        }
                    }
                    Ok(())
                })?;
                stats.field_errors = errors;
                Ok((fields, stats))
            })
            .collect::<Result<_>>()?;
        let mut totals = empty();
        let mut stats = Stats::default();
        for (fields, s) in partial {
            stats.merge(s);
            for (a, b) in totals.iter_mut().zip(fields) {
                a.length += b.length;
                for (x, y) in a.df.iter_mut().zip(b.df) {
                    *x += y
                }
            }
        }
        let n = stats.records as f64;
        let weights = totals
            .into_iter()
            .zip(&self.fields)
            .map(|(field, (_, boost))| {
                // Phrase frequency is positional. IDF sums its constituent term weights.
                let mut df = field.df.into_iter();
                let idf = self
                    .clauses
                    .iter()
                    .map(|clause| {
                        df.by_ref()
                            .take(clause.len())
                            .map(|d| {
                                let d = d as f64;
                                ((n - d + 0.5) / (d + 0.5)).ln_1p()
                            })
                            .sum()
                    })
                    .collect();
                Weight {
                    average: field.length as f64 / n.max(1.),
                    idf,
                    boost: *boost,
                }
            })
            .collect();
        Ok((weights, stats))
    }

    fn score(&self, v: &Value, weights: Option<&[Weight]>, errors: &mut u64) -> Option<f64> {
        for check in &self.checks {
            *errors += check.path.values(v).filter(|x| !(check.accepts)(x)).count() as u64;
        }
        if !self.filters.iter().all(|f| f.matches(v)) {
            return None;
        }
        if self.clauses.is_empty() {
            return Some(0.);
        }
        // The statistics pass already counted oversized text values.
        let mut ignored = 0;
        let fields = self.document(
            v,
            false,
            if weights.is_some() {
                &mut ignored
            } else {
                errors
            },
        );
        let mut score = 0.;
        for c in 0..self.clauses.len() {
            let mut best = None::<f64>;
            for (i, d) in fields.iter().enumerate() {
                let tf = d.occurrences[c] as f64;
                if tf == 0. {
                    continue;
                }
                let value = if let Some(weights) = weights {
                    let w = &weights[i];
                    let norm = 1.2 * (0.25 + 0.75 * d.length as f64 / w.average);
                    w.boost * w.idf[c] * tf * 2.2 / (tf + norm)
                } else {
                    0.
                };
                best = Some(best.unwrap_or(0.).max(value));
            }
            score += best?;
        }
        // AND NOT: any field matching any excluded clause disqualifies the document.
        for c in self.clauses.len()..self.clauses.len() + self.excluded.len() {
            if fields.iter().any(|d| d.occurrences[c] > 0) {
                return None;
            }
        }
        Some(score)
    }
}

// The largest heap entry is the worst retained hit.
#[derive(Debug)]
struct Hit {
    score: f64,
    file: usize,
    line: u64,
    offset: u64,
}
impl Ord for Hit {
    fn cmp(&self, b: &Self) -> Ordering {
        b.score
            .total_cmp(&self.score)
            .then(self.file.cmp(&b.file))
            .then(self.offset.cmp(&b.offset))
    }
}
impl PartialOrd for Hit {
    fn partial_cmp(&self, b: &Self) -> Option<Ordering> {
        Some(self.cmp(b))
    }
}
impl PartialEq for Hit {
    fn eq(&self, b: &Self) -> bool {
        self.cmp(b) == Ordering::Equal
    }
}
impl Eq for Hit {}
fn keep(heap: &mut BinaryHeap<Hit>, hit: Hit, k: usize) {
    if heap.len() < k {
        heap.push(hit)
    } else if let Some(mut worst) = heap.peek_mut()
        && hit < *worst
    {
        *worst = hit
    }
}

fn emit(out: &mut impl Write, format: Format, path: &str, r: &Record) -> Result<()> {
    match format {
        Format::Ids => writeln!(out, "{path}:{}", r.line)?,
        Format::Raw => {
            out.write_all(r.raw)?;
            writeln!(out)?
        }
        Format::Jsonl => {
            write!(
                out,
                r#"{{"path":{},"line":{},"offset":{},"record":"#,
                serde_json::to_string(path)?,
                r.line,
                r.offset
            )?;
            out.write_all(r.raw)?;
            writeln!(out, "}}")?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

impl Scan {
    pub fn run(&self) -> Result<()> {
        let start = Instant::now();
        let schema: Option<Schema> = self
            .schema
            .as_ref()
            .map(|p| -> Result<_> { Ok(toml::from_str(&fs::read_to_string(p)?)?) })
            .transpose()?;
        let plan = Plan::new(self, schema.as_ref())?;
        let paths = self.discover(schema.as_ref())?;
        ensure!(self.threads != Some(0), "threads must be positive");
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(self.threads.unwrap_or(0))
            .build()?;
        let (stats, count) = pool.install(|| self.execute(&plan, &paths))?;
        if self.stats {
            for e in stats.errors {
                eprintln!("{e}")
            }
            eprintln!(
                "files={} records={} invalid_lines={} blank_lines={} field_errors={} elapsed={:.3}s bytes_read={} text={} filters={} matches={count}",
                paths.len(),
                stats.records,
                stats.invalid,
                stats.blank,
                stats.field_errors,
                start.elapsed().as_secs_f64(),
                stats.bytes,
                !plan.clauses.is_empty(),
                !plan.filters.is_empty()
            );
        }
        Ok(())
    }

    // par_bridge pulls jobs from the iterator in path order, so the file
    // currently being drained always has a worker, even with one thread.
    fn stream(&self, plan: &Plan, paths: &[String]) -> Result<(Stats, u64)> {
        let (senders, receivers): (Vec<_>, Vec<_>) = paths
            .iter()
            .map(|_| mpsc::sync_channel::<Vec<u8>>(2))
            .unzip();
        let mut results = std::thread::scope(|scope| -> Result<Vec<_>> {
            let writer = scope.spawn(move || -> io::Result<()> {
                let mut out = BufWriter::new(io::stdout().lock());
                for receiver in receivers {
                    for block in receiver {
                        out.write_all(&block)?;
                    }
                }
                out.flush()
            });
            let results = paths
                .iter()
                .zip(senders)
                .par_bridge()
                .map(|(path, sender)| -> Result<_> {
                    let mut block = Vec::new();
                    let mut matches = 0;
                    let mut errors = 0;
                    let mut stats = framing::read(open(&self.root, path)?, path, |r| {
                        if plan.score(&r.value, None, &mut errors).is_some() {
                            matches += 1;
                            emit(&mut block, self.format, path, &r)?;
                            if block.len() >= 65536 {
                                sender.send(std::mem::take(&mut block))?;
                            }
                        }
                        Ok(())
                    })?;
                    if !block.is_empty() {
                        sender.send(block)?;
                    }
                    stats.field_errors = errors;
                    Ok((path, stats, matches))
                })
                .collect::<Result<Vec<_>>>();
            writer.join().expect("output thread panicked")?;
            results
        })?;
        results.sort_unstable_by_key(|r| r.0);
        let mut total = Stats::default();
        let mut count = 0;
        for (_, s, n) in results {
            total.merge(s);
            count += n;
        }
        Ok((total, count))
    }

    fn execute(&self, plan: &Plan, paths: &[String]) -> Result<(Stats, u64)> {
        if matches!(self.format, Format::Raw | Format::Ids | Format::Jsonl) {
            return self.stream(plan, paths);
        }
        let mut stdout = BufWriter::new(io::stdout().lock());
        let mut stats = Stats::default();
        let mut count = 0;
        let mut ranked = BinaryHeap::new();
        let k = self.k.unwrap_or(usize::MAX);
        let weights = if self.format == Format::Scores && !plan.clauses.is_empty() {
            let (weights, first) = plan.weights(&self.root, paths)?;
            stats.bytes = first.bytes;
            stats.field_errors = first.field_errors;
            Some(weights)
        } else {
            None
        };
        // Merge per-file heaps in batches to bound retained hits when k is set.
        let width = rayon::current_num_threads();
        for (batch, chunk) in paths.chunks(width).enumerate() {
            let results: Vec<_> = chunk
                .par_iter()
                .enumerate()
                .map(|(index, path)| -> Result<_> {
                    let file = batch * width + index;
                    let mut hits = BinaryHeap::new();
                    let mut matches = 0;
                    let mut errors = 0;
                    let mut s = framing::read(open(&self.root, path)?, path, |r| {
                        if let Some(score) = plan.score(&r.value, weights.as_deref(), &mut errors) {
                            matches += 1;
                            if self.format == Format::Scores {
                                keep(
                                    &mut hits,
                                    Hit {
                                        score,
                                        file,
                                        line: r.line,
                                        offset: r.offset,
                                    },
                                    k,
                                )
                            }
                        }
                        Ok(())
                    })?;
                    s.field_errors = errors;
                    Ok((s, matches, hits))
                })
                .collect::<Result<_>>()?;
            for (s, matches, hits) in results {
                stats.merge(s);
                count += matches;
                for hit in hits {
                    keep(&mut ranked, hit, k)
                }
            }
        }
        if self.format == Format::Count {
            writeln!(stdout, "{count}")?
        }
        for hit in ranked.into_sorted_vec() {
            writeln!(stdout, "{}:{}\t{}", paths[hit.file], hit.line, hit.score)?
        }
        stdout.flush()?;
        Ok((stats, count))
    }
}
