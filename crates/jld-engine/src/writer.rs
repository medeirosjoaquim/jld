//! Update and ingestion (JLD.SPEC.MD §4 "Update and recovery").
//!
//! One `Updater::run` is one atomic snapshot transition:
//!
//! 1. Open the index and take the engine's writer lock (one writer per collection).
//! 2. Load the manifest referenced by the current commit payload; verify its digest and
//!    schema fingerprint, otherwise refuse with a rebuild diagnostic.
//! 3. Discover files (regular files only, no symlinks, sorted by relative path). An
//!    unreadable root or incomplete traversal aborts **before** any deletion is inferred.
//! 4. For each file decide (see [`Plan`]): **carry forward** (trusted stat matches — zero
//!    source reads), **re-hash** (stat uncertain; identical digest → carry forward with
//!    refreshed stat), **append** (append-only mode: identity, truncation and tail digest
//!    checked, then read from the checkpoint), or **replace** (delete the old file
//!    generation's documents and index the new one under `generation + 1`, which
//!    invalidates old record IDs).
//! 5. Removed paths delete their file generation. Renames are deletion + addition.
//! 6. Publish: finish the payload files, write+fsync the immutable manifest, then commit the
//!    engine with `"<update_id>:<digest>"` as the commit payload. A crash before the commit
//!    leaves the previous snapshot fully readable; orphan staging files are cleaned up on
//!    the next successful update.
//!
//! Every read is bounded by the size observed at stat time; identity and size are re-checked
//! after indexing and unstable inputs are retried twice before the update aborts with the
//! previous snapshot intact.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use globset::{GlobBuilder, GlobSet};
use tantivy::IndexWriter;
use tantivy::TantivyDocument;
use tantivy::schema::Term;

use jld_core::schema::ErrorCounts;
use jld_core::schema::Mode;
use jld_core::{DEFAULT_MAX_LINE_BYTES, MAX_ERROR_REPORTS};

use crate::fields::{self, FieldMap};
use crate::manifest::{AppendCheckpoint, FileEntry, Manifest, ManifestStore, VERIFY_CHUNK_BYTES};
use crate::payload::{PayloadWriter, retain_payload_files};
use crate::pipeline::{self, ParsedBatch, Parser, Source};
use crate::{Collection, EngineError, Result};

/// Window during which a timestamp is considered racy (untrusted).
pub const RACY_WINDOW_NS: u64 = 2_000_000_000;
/// Size of the tail digest kept for append-only checkpoints.
pub const TAIL_DIGEST_BYTES: u64 = 64 * 1024;
/// Tantivy's minimum per-thread memory budget.
const MIN_PER_THREAD_BUDGET: usize = 15 * 1024 * 1024 + 1;

/// Options for one update.
#[derive(Debug, Clone)]
pub struct UpdateOptions {
    /// Re-read and hash every committed prefix / mutable file; repair hidden edits.
    pub verify: bool,
    /// Abort the whole update on any invalid record or field error.
    pub strict: bool,
    /// Writer threads (0 = number of available CPUs, capped at 8).
    pub threads: usize,
    /// Parse workers (0 = `JLD_PARSE_THREADS`, or the number of available CPUs capped at 8).
    pub threads_parse: usize,
    /// Overall writer memory budget.
    pub writer_budget_bytes: usize,
    /// Maximum line length before a line is drained and reported.
    pub max_line_bytes: usize,
}

impl Default for UpdateOptions {
    fn default() -> Self {
        UpdateOptions {
            verify: false,
            strict: false,
            threads: 0,
            threads_parse: 0,
            writer_budget_bytes: 256 * 1024 * 1024,
            max_line_bytes: DEFAULT_MAX_LINE_BYTES,
        }
    }
}

/// One reported record-level error (first [`MAX_ERROR_REPORTS`] only).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ErrorReport {
    pub path: String,
    pub line: u64,
    pub offset: u64,
    pub kind: String,
    pub message: String,
}

/// Summary of one update.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct UpdateReport {
    pub update_id: u64,
    pub committed: bool,
    pub files_seen: u64,
    pub files_added: u64,
    pub files_unchanged: u64,
    /// Unchanged, but only established by re-hashing (stat was untrusted).
    pub files_rehashed: u64,
    pub files_replaced: u64,
    pub files_appended: u64,
    pub files_removed: u64,
    pub records_indexed: u64,
    pub records_live: u64,
    /// Invalid or oversized lines skipped during this update.
    pub skipped_lines: u64,
    pub blank_lines: u64,
    pub record_errors: ErrorCounts,
    pub field_errors: ErrorCounts,
    /// Field errors by (JSON pointer, kind): which field lost values, and why.
    pub field_error_details: BTreeMap<(String, String), u64>,
    pub error_reports: Vec<ErrorReport>,
    pub bytes_read: u64,
    pub elapsed: Duration,
    pub verified_files: u64,
    pub repaired_files: u64,
    /// Whole-update restarts caused by sources changing while being read.
    pub restarts: u64,
    /// Seconds spent merging segments after the commit (bounded by the log merge policy).
    pub merge_secs: f64,
}

impl UpdateReport {
    pub fn total_errors(&self) -> u64 {
        self.record_errors.values().sum::<u64>() + self.field_errors.values().sum::<u64>()
    }
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

fn compile_globs(patterns: &[String]) -> Result<GlobSet> {
    let mut b = globset::GlobSetBuilder::new();
    for p in patterns {
        let g = GlobBuilder::new(p)
            .literal_separator(true)
            .build()
            .map_err(|e| {
                EngineError::Schema(jld_core::schema::SchemaError::Invalid(format!(
                    "bad include pattern {p:?}: {e}"
                )))
            })?;
        b.add(g);
    }
    b.build()
        .map_err(|e| EngineError::Other(format!("bad include patterns: {e}")))
}

/// Relative, `/`-separated path of `path` under `root`.
pub fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Discover regular files under `root` matching the include globs, sorted by relative path.
/// Symlinks are never followed. Any read error on a directory is fatal: an incomplete
/// traversal must not be mistaken for deletions.
pub fn discover_files(root: &Path, patterns: &[String]) -> Result<Vec<PathBuf>> {
    let meta = std::fs::symlink_metadata(root)
        .map_err(|e| EngineError::Traversal(format!("cannot read root {}: {e}", root.display())))?;
    let root: PathBuf = if meta.file_type().is_symlink() {
        std::fs::canonicalize(root).map_err(|e| {
            EngineError::Traversal(format!("cannot resolve root {}: {e}", root.display()))
        })?
    } else if meta.is_dir() {
        root.to_path_buf()
    } else {
        return Err(EngineError::Traversal(format!(
            "root {} is not a directory",
            root.display()
        )));
    };
    let globs = compile_globs(patterns)?;
    let mut out = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let rd = std::fs::read_dir(&dir).map_err(|e| {
            EngineError::Traversal(format!("cannot read directory {}: {e}", dir.display()))
        })?;
        for entry in rd {
            let entry = entry.map_err(|e| {
                EngineError::Traversal(format!("cannot read directory {}: {e}", dir.display()))
            })?;
            let ty = entry.file_type().map_err(|e| {
                EngineError::Traversal(format!("cannot stat {}: {e}", entry.path().display()))
            })?;
            if ty.is_symlink() {
                continue;
            }
            let p = entry.path();
            if ty.is_dir() {
                stack.push(p);
            } else if ty.is_file() {
                let rel = rel_path(&root, &p);
                if globs.is_match(&rel) {
                    out.push(p);
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

// ---------------------------------------------------------------------------
// Stat / hashing helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStat {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_ns: u64,
    pub trusted: bool,
}

pub fn stat_file(path: &Path) -> Result<FileStat> {
    use std::os::unix::fs::MetadataExt;
    let md = std::fs::metadata(path)?;
    if !md.is_file() {
        return Err(EngineError::Traversal(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let mtime_ns = md.mtime() as u64 * 1_000_000_000 + md.mtime_nsec() as u64;
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let coarse = mtime_ns.is_multiple_of(1_000_000_000);
    let racy = now_ns.saturating_sub(mtime_ns) < RACY_WINDOW_NS;
    Ok(FileStat {
        dev: md.dev(),
        ino: md.ino(),
        size: md.size(),
        mtime_ns,
        trusted: !coarse && !racy,
    })
}

fn read_exact_bounded(file: &mut File, buf: &mut [u8], want: usize) -> Result<usize> {
    let mut filled = 0usize;
    while filled < want {
        let n = file.read(&mut buf[filled..want])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

/// BLAKE3 of up to `limit` bytes from the current position (streaming). Returns
/// `(hex digest, bytes read)`.
fn hash_stream(file: &mut File, limit: u64) -> Result<(String, u64)> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 4 << 20];
    let mut remaining = limit;
    let mut read_total = 0u64;
    while remaining > 0 {
        let want = (buf.len() as u64).min(remaining) as usize;
        let n = read_exact_bounded(file, &mut buf, want)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
        read_total += n as u64;
    }
    Ok((hasher.finalize().to_hex().to_string(), read_total))
}

/// BLAKE3 of the first `limit` bytes of a file.
pub fn hash_file(path: &Path, limit: u64) -> Result<(String, u64)> {
    let mut f = File::open(path)?;
    hash_stream(&mut f, limit)
}

/// Digest of `[start, end)` of a file.
fn hash_range(file: &mut File, start: u64, end: u64) -> Result<(String, u64)> {
    file.seek(SeekFrom::Start(start))?;
    hash_stream(file, end.saturating_sub(start))
}

/// Chunk digests of `[0, len)` in `VERIFY_CHUNK_BYTES` chunks plus the tail digest.
/// Reads `[from, len)` only: chunks entirely before `from` are assumed unchanged and
/// taken from `keep` (the caller passes the digests of the full chunks before `from`).
fn chunk_digests_from(
    file: &mut File,
    from: u64,
    len: u64,
    keep: &[String],
) -> Result<(Vec<String>, String)> {
    let mut chunks = keep.to_vec();
    if len > from {
        file.seek(SeekFrom::Start(from))?;
        let mut buf = vec![0u8; VERIFY_CHUNK_BYTES as usize];
        let mut off = from;
        while off < len {
            let want = (buf.len() as u64).min(len - off) as usize;
            let n = read_exact_bounded(file, &mut buf, want)?;
            if n != want {
                return Err(EngineError::Unstable("file shrank while hashing".into()));
            }
            chunks.push(blake3::hash(&buf[..want]).to_hex().to_string());
            off += want as u64;
        }
    }
    let (tail, _) = hash_range(file, len.saturating_sub(TAIL_DIGEST_BYTES), len)?;
    Ok((chunks, tail))
}

/// Verify the committed prefix of an append-only entry; returns `true` when intact.
fn verify_append_prefix(file: &mut File, entry: &FileEntry, full: bool) -> Result<bool> {
    let app = entry.append.as_ref().expect("append checkpoint");
    let cp = entry.committed_bytes;
    let (tail, _) = hash_range(file, cp.saturating_sub(TAIL_DIGEST_BYTES), cp)?;
    if tail != app.tail_digest {
        return Ok(false);
    }
    if full {
        let (chunks, tail) = chunk_digests_from(file, 0, cp, &[])?;
        if chunks != app.chunk_digests || tail != app.tail_digest {
            return Ok(false);
        }
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// Indexing one file
// ---------------------------------------------------------------------------

/// Consumes the exact raw bytes of a file while it is being framed, so digests are
/// computed in the same pass as indexing (no second read of the appended bytes).
pub(crate) enum Sink {
    /// Whole-content BLAKE3 (mutable mode: change detection). `overflow` means a drained
    /// oversized line was not seen, so the digest is incomplete and the caller re-hashes.
    Whole { h: blake3::Hasher, overflow: bool },
    /// Per-`VERIFY_CHUNK_BYTES` digests of the committed prefix (append-only: verification).
    /// Chunk boundaries are absolute multiples of the chunk size.
    Chunks {
        cur: blake3::Hasher,
        cur_bytes: u64,
        digests: Vec<String>,
        overflow: bool,
    },
}

impl Sink {
    fn whole() -> Sink {
        Sink::Whole {
            h: blake3::Hasher::new(),
            overflow: false,
        }
    }
    fn chunks(keep: Vec<String>) -> Sink {
        Sink::Chunks {
            cur: blake3::Hasher::new(),
            cur_bytes: 0,
            digests: keep,
            overflow: false,
        }
    }
    /// Feed raw bytes that start at absolute file offset `offset`.
    pub(crate) fn feed(&mut self, offset: u64, bytes: &[u8]) {
        match self {
            Sink::Whole { h, .. } => {
                h.update(bytes);
            }
            Sink::Chunks {
                cur,
                cur_bytes,
                digests,
                ..
            } => {
                let mut pos = offset;
                let mut slice = bytes;
                while !slice.is_empty() {
                    let boundary = (pos / VERIFY_CHUNK_BYTES + 1) * VERIFY_CHUNK_BYTES;
                    let take = ((boundary - pos) as usize).min(slice.len());
                    cur.update(&slice[..take]);
                    *cur_bytes += take as u64;
                    pos += take as u64;
                    slice = &slice[take..];
                    if pos == boundary && *cur_bytes > 0 {
                        digests.push(cur.finalize().to_hex().to_string());
                        *cur = blake3::Hasher::new();
                        *cur_bytes = 0;
                    }
                }
            }
        }
    }
    /// A byte range was consumed without being seen (an oversized, drained line).
    pub(crate) fn skipped(&mut self) {
        match self {
            Sink::Whole { overflow, .. } | Sink::Chunks { overflow, .. } => *overflow = true,
        }
    }
    /// Finish: `(whole_digest_hex_or_empty, chunk_digests)`.
    fn finish(self) -> (String, Vec<String>) {
        match self {
            Sink::Whole { h, overflow } => {
                // An incomplete digest is reported as empty so the caller re-hashes.
                if overflow {
                    (String::new(), Vec::new())
                } else {
                    (h.finalize().to_hex().to_string(), Vec::new())
                }
            }
            Sink::Chunks {
                cur,
                cur_bytes,
                mut digests,
                overflow,
                ..
            } => {
                if overflow {
                    digests.clear(); // incomplete: the caller falls back to a re-read
                } else if cur_bytes > 0 {
                    digests.push(cur.finalize().to_hex().to_string()); // final partial chunk
                }
                (String::new(), digests)
            }
        }
    }
}

/// Counters gathered while indexing one file.
#[derive(Debug, Default, Clone)]
struct FileStats {
    live_records: u64,
    skipped_lines: u64,
    blank_lines: u64,
    lines: u64,
    committed_bytes: u64,
    /// Source bytes read during this run (framing + hashing).
    bytes_read: u64,
    record_errors: ErrorCounts,
    field_errors: ErrorCounts,
    field_error_details: BTreeMap<(String, String), u64>,
    reports: Vec<ErrorReport>,
}

/// Commits the parsed batches of one file: payload, system columns, engine, counters.
struct FileIndexer<'a> {
    fields: &'a FieldMap,
    writer: &'a IndexWriter<TantivyDocument>,
    payload: &'a mut PayloadWriter,
    file_no: u32,
    generation: u32,
}

impl FileIndexer<'_> {
    /// Index lines starting at `src.start_offset`. In append-only mode the final line without
    /// `LF` is left as a pending tail; in mutable mode it is accepted. `st.committed_bytes`
    /// ends at the exclusive offset after the last committed `LF` (or the end of a final
    /// accepted unterminated line).
    fn index_from(
        &mut self,
        parser: &Parser<'_>,
        src: Source<'_>,
        sink: &mut Sink,
        threads_parse: usize,
        st: &mut FileStats,
    ) -> Result<()> {
        st.committed_bytes = src.start_offset;
        // An append may contain no complete line at all: keep the checkpoint's line count.
        st.lines = src.start_line;
        let bytes_read = pipeline::ingest(
            parser,
            src,
            sink,
            pipeline::parse_threads(threads_parse),
            pipeline::queue_bytes(),
            |batch| self.commit_batch(st, batch),
        )?;
        st.bytes_read += bytes_read;
        Ok(())
    }

    /// Batches arrive in file order, so payload blocks group consecutive lines and document
    /// ids follow offsets.
    fn commit_batch(&mut self, st: &mut FileStats, mut batch: ParsedBatch) -> Result<()> {
        let sys = &self.fields.sys;
        let fg = fields::pack_fg(self.file_no, self.generation);
        let filegen = fields::filegen_term_text(self.file_no, self.generation);
        for mut p in std::mem::take(&mut batch.pending) {
            let (pb, po, pl) = self.payload.push(batch.raw(&p))?;
            p.doc.add_u64(sys.pb, pb);
            p.doc.add_u64(sys.po, po as u64);
            p.doc.add_u64(sys.pl, pl as u64);
            p.doc.add_u64(sys.off, p.offset);
            p.doc.add_u64(sys.ln, p.line_no);
            p.doc.add_u64(sys.fg, fg);
            p.doc.add_text(sys.filegen, &filegen);
            self.writer.add_document(p.doc)?;
            st.live_records += 1;
        }
        st.skipped_lines += batch.skipped_lines;
        st.blank_lines += batch.blank_lines;
        st.lines = batch.last_line;
        st.committed_bytes = batch.end;
        merge_counts(&mut st.record_errors, &batch.record_errors);
        merge_counts(&mut st.field_errors, &batch.field_errors);
        for (k, v) in &batch.field_error_details {
            *st.field_error_details.entry(k.clone()).or_default() += v;
        }
        let room = MAX_ERROR_REPORTS.saturating_sub(st.reports.len());
        st.reports.extend(batch.errors.into_iter().take(room));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Plans
// ---------------------------------------------------------------------------

enum Plan {
    Carry(FileEntry),
    Replace {
        file_no: u32,
        generation: u32,
        prev: Option<FileEntry>,
    },
    /// Append-only growth from a verified checkpoint.
    Append {
        prev: FileEntry,
    },
}

// ---------------------------------------------------------------------------
// Updater
// ---------------------------------------------------------------------------

pub(crate) struct Updater<'a> {
    pub coll: &'a Collection,
    pub opts: UpdateOptions,
}

impl Updater<'_> {
    pub fn run(&self, root: &Path) -> Result<UpdateReport> {
        let start = Instant::now();
        let schema = self.coll.schema();
        let fields = self.coll.fields();
        let mode = schema.mode;
        let gen_dir = self.coll.gen_dir();
        let index_dir = gen_dir.join("index");
        let manifest_store = ManifestStore::new(gen_dir.join("manifests"));
        let payload_dir = gen_dir.join("payload");

        let index = tantivy::Index::open_in_dir(&index_dir)?;
        fields::register_tokenizer(&index);
        let threads = if self.opts.threads == 0 {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        } else {
            self.opts.threads
        };
        let threads = threads.clamp(1, 8);
        let budget = self
            .opts
            .writer_budget_bytes
            .max(threads * MIN_PER_THREAD_BUDGET);
        let mut writer = index.writer_with_num_threads::<TantivyDocument>(threads, budget)?;
        // Tantivy's background merges republish `meta.json` on their own — with the
        // *previous* commit's payload and a segment list that can reflect uncommitted
        // deletes (a fully-deleted single segment publishes an empty index until our
        // commit lands). A reader pairing a commit with its manifest must never observe
        // that, so no merge runs while the update is in flight; bounded explicit merges
        // (`compact::merge_small`) run after our commit, when every publication is
        // consistent. Re-arming Tantivy's log policy instead was measured and rejected:
        // barely faster overall and +700 MiB peak memory however its merges were capped.
        writer.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy));

        let prev = match load_committed_manifest(&index, &manifest_store)? {
            Some(m) => m,
            None => Manifest::empty(schema.fingerprint(), mode),
        };
        if prev.schema_fingerprint != schema.fingerprint() {
            return Err(EngineError::IncompatibleFormat(format!(
                "collection was indexed with a different schema ({} ≠ {}); run `jld rebuild -c NAME --schema FILE`",
                prev.schema_fingerprint,
                schema.fingerprint()
            )));
        }

        let files = discover_files(root, schema.include_patterns())?;
        let update_id = prev.update_id + 1;
        let mut report = UpdateReport {
            update_id,
            files_seen: files.len() as u64,
            ..Default::default()
        };
        let mut new_manifest = Manifest {
            update_id,
            created_unix_ms: now_ms(),
            index_format_version: prev.index_format_version,
            analyzer_version: prev.analyzer_version,
            schema_fingerprint: prev.schema_fingerprint.clone(),
            mode,
            files: Vec::new(),
            next_file_no: prev.next_file_no,
            live_records: 0,
            payload_blocks: prev.payload_blocks,
            payload_bytes: prev.payload_bytes,
            payload_updates: prev.payload_updates.clone(),
            payload_codecs: prev.payload_codecs.clone(),
            record_errors: Default::default(),
            field_errors: Default::default(),
            skipped_lines: 0,
        };
        let mut payload = PayloadWriter::create(
            &payload_dir,
            update_id,
            schema.payload_codec,
            crate::payload::block_limit(schema.payload_block_bytes),
        )?;
        let mut new_records: u64 = 0;

        // Pass 1: decide every file before indexing anything (hashing happens here too),
        // so the update knows up front whether it will delete documents.
        let mut plans: Vec<(PathBuf, String, Plan)> = Vec::with_capacity(files.len());
        let mut vanished: Vec<FileEntry> = Vec::new();
        {
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for abs in &files {
                let rel = rel_path(root, abs);
                seen.insert(rel.clone());
                let prev_entry = prev.entry_by_path(&rel).cloned();
                let plan = self.plan(&rel, abs, &prev_entry, &mut report, &mut new_manifest)?;
                plans.push((abs.clone(), rel, plan));
            }
            for old in &prev.files {
                if !seen.contains(&old.path) {
                    vanished.push(old.clone());
                }
            }
        }
        let result = (|| -> Result<()> {
            for (abs, rel, plan) in &plans {
                match plan {
                    Plan::Carry(e) => new_manifest.files.push(e.clone()),
                    Plan::Append { prev: old, .. } => {
                        let (entry, stats) = self.index_with_retries(
                            &writer,
                            &mut payload,
                            abs,
                            rel,
                            old.file_no,
                            old.generation,
                            Some(old),
                        )?;
                        let mut entry = entry;
                        entry.payload_updates = old.payload_updates.clone();
                        if stats.live_records > 0 && !entry.payload_updates.contains(&update_id) {
                            entry.payload_updates.push(update_id);
                        }
                        merge_stats(&mut report, &stats);
                        new_records += stats.live_records;
                        report.files_appended += 1;
                        new_manifest.files.push(entry);
                    }
                    Plan::Replace {
                        file_no,
                        generation,
                        prev: old,
                    } => {
                        if let Some(old) = old {
                            writer.delete_term(Term::from_field_text(
                                fields.sys.filegen,
                                &fields::filegen_term_text(old.file_no, old.generation),
                            ));
                            report.files_replaced += 1;
                        } else {
                            report.files_added += 1;
                        }
                        let (mut entry, stats) = self.index_with_retries(
                            &writer,
                            &mut payload,
                            abs,
                            rel,
                            *file_no,
                            *generation,
                            None,
                        )?;
                        entry.payload_updates = if stats.live_records > 0 {
                            vec![update_id]
                        } else {
                            vec![]
                        };
                        merge_stats(&mut report, &stats);
                        new_records += stats.live_records;
                        new_manifest.files.push(entry);
                    }
                }
            }
            for old in &vanished {
                writer.delete_term(Term::from_field_text(
                    fields.sys.filegen,
                    &fields::filegen_term_text(old.file_no, old.generation),
                ));
                report.files_removed += 1;
            }
            Ok(())
        })();

        if let Err(e) = result {
            payload.abort();
            let _ = writer.rollback();
            return Err(e);
        }

        // Publish.
        let (blocks, raw, _) = payload.finish()?;
        failpoint("after_payload")?;
        if blocks > 0 {
            new_manifest.payload_blocks += blocks as u64;
            new_manifest.payload_bytes += raw;
            new_manifest
                .payload_codecs
                .insert(update_id, schema.payload_codec);
        }
        new_manifest.files.sort_by(|a, b| a.path.cmp(&b.path));
        new_manifest.recompute_totals();
        report.records_indexed = new_records;
        report.records_live = new_manifest.live_records;
        let digest = manifest_store.write(&new_manifest)?;
        failpoint("after_manifest")?;

        let mut prepared = writer.prepare_commit()?;
        prepared.set_payload(&crate::commit_payload(update_id, &digest));
        prepared.commit()?;
        // From here on the new snapshot is durable and visible; a crash leaves it complete.
        failpoint("after_commit")?;
        writer.garbage_collect_files().wait()?;
        let merge_start = Instant::now();
        drop(writer);
        // Merge small segments now that the commit is durable: bounded groups over
        // committed segments only, so every publication is consistent with our payload
        // and memory stays bounded (see `compact::merge_small`).
        crate::compact::merge_small(
            &index,
            &index_dir,
            &crate::commit_payload(update_id, &digest),
        )?;
        report.merge_secs = merge_start.elapsed().as_secs_f64();
        crate::manifest::sync_dir(&index_dir)?;
        manifest_store.retain(&[update_id, prev.update_id])?;
        retain_payload_files(&payload_dir, &new_manifest.payload_updates)?;
        report.committed = true;
        report.elapsed = start.elapsed();
        Ok(report)
    }

    /// Decide what to do with one discovered file.
    fn plan(
        &self,
        rel: &str,
        abs: &Path,
        prev: &Option<FileEntry>,
        report: &mut UpdateReport,
        new_manifest: &mut Manifest,
    ) -> Result<Plan> {
        let _ = rel;
        let st = stat_file(abs)?;
        let Some(pe) = prev else {
            let file_no = new_manifest.next_file_no;
            new_manifest.next_file_no += 1;
            return Ok(Plan::Replace {
                file_no,
                generation: 1,
                prev: None,
            });
        };
        let same_identity = pe.dev == st.dev && pe.ino == st.ino;

        // Fast path: identity, size and trusted timestamp unchanged → zero source reads.
        if !self.opts.verify && pe.stat_matches(st.dev, st.ino, st.size, st.mtime_ns) {
            report.files_unchanged += 1;
            return Ok(Plan::Carry(pe.clone()));
        }

        if self.coll.schema().mode == Mode::AppendOnly && same_identity && pe.append.is_some() {
            let cp = pe.committed_bytes;
            if st.size >= cp {
                let mut file = File::open(abs)?;
                if verify_append_prefix(&mut file, pe, false)? {
                    report.bytes_read += TAIL_DIGEST_BYTES.min(cp);
                    let mut verified_ok = true;
                    if self.opts.verify {
                        report.verified_files += 1;
                        let mut file2 = File::open(abs)?;
                        verified_ok = verify_append_prefix(&mut file2, pe, true)?;
                        report.bytes_read += cp;
                        if !verified_ok {
                            report.repaired_files += 1;
                        }
                    }
                    if verified_ok {
                        if st.size == cp {
                            report.files_unchanged += 1;
                            let mut e = pe.clone();
                            e.size = st.size;
                            return Ok(Plan::Carry(e));
                        }
                        return Ok(Plan::Append { prev: pe.clone() });
                    }
                } else {
                    report.bytes_read += TAIL_DIGEST_BYTES.min(cp);
                }
                return Ok(Plan::Replace {
                    file_no: pe.file_no,
                    generation: pe.generation + 1,
                    prev: Some(pe.clone()),
                });
            }
            // Truncated → replace.
            return Ok(Plan::Replace {
                file_no: pe.file_no,
                generation: pe.generation + 1,
                prev: Some(pe.clone()),
            });
        }

        // Mutable (or append-only without a checkpoint): hash and compare.
        let (digest, read) = hash_file(abs, st.size)?;
        report.bytes_read += read;
        if self.opts.verify && same_identity {
            report.verified_files += 1;
        }
        if digest == pe.digest && pe.committed_bytes == st.size {
            if self.opts.verify {
                report.files_unchanged += 1;
            } else {
                report.files_rehashed += 1;
            }
            let mut e = pe.clone();
            e.size = st.size;
            e.mtime_ns = st.mtime_ns;
            e.mtime_trusted = st.trusted;
            return Ok(Plan::Carry(e));
        }
        if self.opts.verify && same_identity {
            report.repaired_files += 1;
        }
        Ok(Plan::Replace {
            file_no: pe.file_no,
            generation: pe.generation + 1,
            prev: Some(pe.clone()),
        })
    }

    /// Index one file once. An `Unstable` error (the file changed while being read)
    /// propagates to the caller, which restarts the whole update from a clean writer —
    /// documents already added for this attempt must never be committed alongside a retry.
    #[allow(clippy::too_many_arguments)]
    fn index_with_retries(
        &self,
        writer: &IndexWriter<TantivyDocument>,
        payload: &mut PayloadWriter,
        abs: &Path,
        rel: &str,
        file_no: u32,
        generation: u32,
        append_from: Option<&FileEntry>,
    ) -> Result<(FileEntry, FileStats)> {
        self.index_file(writer, payload, abs, rel, file_no, generation, append_from)
    }

    /// Index one file (fully, or from an append checkpoint). On `Unstable` the payload
    /// writer contains garbage records for this attempt; the caller retries with a fresh
    /// attempt and the whole update is aborted if it keeps failing, so garbage is never
    /// committed.
    #[allow(clippy::too_many_arguments)]
    fn index_file(
        &self,
        writer: &IndexWriter<TantivyDocument>,
        payload: &mut PayloadWriter,
        abs: &Path,
        rel: &str,
        file_no: u32,
        generation: u32,
        append_from: Option<&FileEntry>,
    ) -> Result<(FileEntry, FileStats)> {
        let schema = self.coll.schema();
        let mode = schema.mode;
        let before = stat_file(abs)?;
        let mut file = File::open(abs)?;
        let mut st = FileStats::default();
        let mut sink = match (mode, &append_from) {
            (Mode::Mutable, _) => Sink::whole(),
            (Mode::AppendOnly, Some(old)) => {
                // Keep the digests of the full chunks before the old checkpoint. The
                // previously partial chunk is re-hashed from its start (≤ 1 MiB re-read)
                // together with the appended bytes in this pass.
                let cp = old.committed_bytes;
                let full = (cp / VERIFY_CHUNK_BYTES) as usize;
                let keep = old
                    .append
                    .as_ref()
                    .map(|a| a.chunk_digests[..full.min(a.chunk_digests.len())].to_vec())
                    .unwrap_or_default();
                let mut sink = Sink::chunks(keep);
                let from = full as u64 * VERIFY_CHUNK_BYTES;
                if cp > from {
                    file.seek(SeekFrom::Start(from))?;
                    let n = (cp - from) as usize;
                    let mut buf = vec![0u8; n];
                    let got = read_exact_bounded(&mut file, &mut buf, n)?;
                    sink.feed(from, &buf[..got]);
                    st.bytes_read += got as u64;
                }
                sink
            }
            (Mode::AppendOnly, None) => Sink::chunks(Vec::new()),
        };
        let parser = Parser {
            fields: self.coll.fields(),
            schema,
            rel,
            max_line: self.opts.max_line_bytes,
            strict: self.opts.strict,
        };
        let source = Source {
            file: &mut file,
            start_offset: append_from.map_or(0, |old| old.committed_bytes),
            start_line: append_from.map_or(0, |old| old.lines),
            size: before.size,
            max_line: self.opts.max_line_bytes,
            mode,
        };
        FileIndexer {
            fields: self.coll.fields(),
            writer,
            payload,
            file_no,
            generation,
        }
        .index_from(&parser, source, &mut sink, self.opts.threads_parse, &mut st)?;
        let old = append_from.cloned();
        let sink_overflow = matches!(&sink, Sink::Chunks { overflow: true, .. });
        let (whole, chunks) = sink.finish();
        let after = stat_file(abs)?;
        if after.size != before.size || after.ino != before.ino || after.mtime_ns != before.mtime_ns
        {
            return Err(EngineError::Unstable(format!(
                "{rel} changed while indexing"
            )));
        }
        let mut entry = FileEntry {
            path: rel.to_string(),
            file_no,
            generation,
            dev: before.dev,
            ino: before.ino,
            size: before.size,
            mtime_ns: before.mtime_ns,
            mtime_trusted: before.trusted,
            digest: String::new(),
            committed_bytes: st.committed_bytes,
            lines: st.lines,
            live_records: st.live_records,
            skipped_lines: st.skipped_lines,
            blank_lines: st.blank_lines,
            record_errors: st.record_errors.clone(),
            field_errors: st.field_errors.clone(),
            append: None,
            payload_updates: Vec::new(),
        };
        if let Some(old) = &old {
            // Carry the entry's cumulative counters; `st` only describes this run.
            entry.live_records += old.live_records;
            entry.skipped_lines += old.skipped_lines;
            entry.blank_lines += old.blank_lines;
            merge_counts(&mut entry.record_errors, &old.record_errors);
            merge_counts(&mut entry.field_errors, &old.field_errors);
        }
        let mut chunks = chunks;
        if mode == Mode::AppendOnly {
            // If an oversized line was drained we could not hash it in-pass: re-read.
            if sink_overflow {
                let from = match &append_from {
                    Some(old) => (old.committed_bytes / VERIFY_CHUNK_BYTES) * VERIFY_CHUNK_BYTES,
                    None => 0,
                };
                let keep = match &append_from {
                    Some(old) => old
                        .append
                        .as_ref()
                        .map(|a| {
                            a.chunk_digests[..(old.committed_bytes / VERIFY_CHUNK_BYTES) as usize]
                                .to_vec()
                        })
                        .unwrap_or_default(),
                    None => Vec::new(),
                };
                let (c, _) = chunk_digests_from(&mut file, from, st.committed_bytes, &keep)?;
                st.bytes_read += st.committed_bytes.saturating_sub(from);
                chunks = c;
            }
            let (tail, _) = hash_range(
                &mut file,
                st.committed_bytes.saturating_sub(TAIL_DIGEST_BYTES),
                st.committed_bytes,
            )?;
            st.bytes_read += TAIL_DIGEST_BYTES.min(st.committed_bytes);
            entry.append = Some(AppendCheckpoint {
                chunk_digests: chunks,
                tail_digest: tail,
            });
            entry.digest = String::new();
        } else if whole.is_empty() {
            // An oversized line was drained, so the in-pass digest is incomplete.
            let (digest, read) = hash_file(abs, before.size)?;
            st.bytes_read += read;
            entry.digest = digest;
        } else {
            entry.digest = whole;
        }
        Ok((entry, st))
    }
}

fn merge_counts(into: &mut ErrorCounts, from: &ErrorCounts) {
    for (k, v) in from {
        *into.entry(k.clone()).or_default() += v;
    }
}

/// Merge per-file stats into the report (only the *new* part when appending).
fn merge_stats(report: &mut UpdateReport, st: &FileStats) {
    report.bytes_read += st.bytes_read;
    report.skipped_lines += st.skipped_lines;
    report.blank_lines += st.blank_lines;
    for (k, v) in &st.record_errors {
        *report.record_errors.entry(k.clone()).or_default() += v;
    }
    for (k, v) in &st.field_errors {
        *report.field_errors.entry(k.clone()).or_default() += v;
    }
    for (k, v) in &st.field_error_details {
        *report.field_error_details.entry(k.clone()).or_default() += v;
    }
    let remaining = MAX_ERROR_REPORTS.saturating_sub(report.error_reports.len());
    report
        .error_reports
        .extend(st.reports.iter().take(remaining).cloned());
}

thread_local! {
    /// Per-thread failpoint override (tests): avoids a process-wide environment variable
    /// racing with other threads, and avoids `fork()`-based test re-entry, which briefly
    /// duplicates sibling threads' `flock`ed lock descriptors into the child.
    static THREAD_FAILPOINT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Set the failpoint specification for the **current thread only** (see [`failpoint`] for
/// the syntax). `None` clears it. Test support; not part of the user contract.
pub fn set_thread_failpoint(spec: Option<String>) {
    THREAD_FAILPOINT.with(|slot| *slot.borrow_mut() = spec);
}

/// Test-only crash injection (JLD.SPEC.MD §5 "Writer killed before and after commit").
///
/// `JLD_FAILPOINT="abort@after_manifest"` makes the process exit(99) **without running
/// destructors** at that point (a faithful kill); `error@<point>` returns an error instead.
/// Points: `after_payload` (payload files durable, no manifest), `after_manifest`
/// (manifest durable, not committed), `after_commit` (committed, before GC).
/// Unset in production. The thread-local override set by [`set_thread_failpoint`] takes
/// precedence over the environment variable; both are read on every call.
pub fn failpoint(name: &str) -> Result<()> {
    let spec = match THREAD_FAILPOINT.with(|slot| slot.borrow().clone()) {
        Some(s) => s,
        None => match std::env::var("JLD_FAILPOINT") {
            Ok(v) => v,
            Err(_) => return Ok(()),
        },
    };
    for part in spec.split(';') {
        if let Some((mode, at)) = part.split_once('@') {
            if at.trim() != name {
                continue;
            }
            match mode.trim() {
                "error" => return Err(EngineError::Other(format!("injected failure at {name}"))),
                "abort" => {
                    eprintln!("jld: failpoint abort at {name}");
                    std::process::exit(99);
                }
                _ => {}
            }
        }
    }
    Ok(())
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Read the manifest referenced by the current commit's payload, verifying its digest.
pub fn load_committed_manifest(
    index: &tantivy::Index,
    store: &ManifestStore,
) -> Result<Option<Manifest>> {
    let metas = index.load_metas()?;
    match metas.payload {
        None => Ok(None),
        Some(p) => {
            let (id, digest) = crate::parse_commit_payload(&p)?;
            let bytes = store.read_raw(id)?;
            let actual = crate::manifest::hex_digest(&bytes);
            if actual != digest {
                return Err(EngineError::Corruption(format!(
                    "manifest {id} digest mismatch"
                )));
            }
            crate::manifest::decode_manifest(&bytes).map(Some)
        }
    }
}
