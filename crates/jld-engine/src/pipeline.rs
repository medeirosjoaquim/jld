//! Parallel record ingestion (JLD.SPEC.MD §4 "Parse complete records in parallel with a
//! byte-bounded queue and assigned offsets").
//!
//! ```text
//! reader thread ──(seq, Batch)──▶ parse workers ──(seq, ParsedBatch)──▶ committer (caller)
//!  framing, digests               parse, extract, build documents       strict seq order
//! ```
//!
//! * The **reader** owns the file, the [`LineFramer`] and the digest [`Sink`]; it assigns
//!   every line its number and offset, so coordinates never depend on worker scheduling.
//! * The **workers** do everything that needs only the line itself.
//! * The **committer** reorders results by sequence number. Payload blocks, document order
//!   and error reports are therefore the same as with a serial loop.
//!
//! Two [`ByteBudget`]s bound memory. `queued` covers batches that are not parsed yet and is
//! released by the workers. `in_flight` (twice as large) covers batches that are not
//! committed yet and is released by the committer: without it a slow committer would let
//! parsed documents pile up without limit. Neither can deadlock: the reader acquires in
//! sequence order, every batch already sent can be parsed and committed without further
//! budget, and a batch is always admitted into an empty budget whatever its size.
//!
//! Inputs no larger than one batch are processed on the calling thread by the same code;
//! starting threads would cost more than it saves.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};

use tantivy::TantivyDocument;

use jld_core::MAX_ERROR_REPORTS;
use jld_core::analyzer::{self, AnalysisError};
use jld_core::record::{FieldErrorKind, Record, extract};
use jld_core::schema::{ErrorCounts, Mode, Schema};

use crate::fields::FieldMap;
use crate::framing::LineFramer;
use crate::writer::{ErrorReport, Sink};
use crate::{EngineError, Result};

/// Target raw size of one batch. A single longer line gets a batch of its own.
const BATCH_BYTES: usize = 1 << 20;
/// Maximum number of physical lines in one batch.
const BATCH_LINES: usize = 2_000;
/// Default capacity of the input queue.
const QUEUE_BYTES: usize = 64 << 20;
/// Capacity of the batch channel; the byte budget is the limit that matters.
const QUEUE_BATCHES: usize = 1024;

fn env_usize(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|n| *n > 0)
}

/// Number of parse workers: an explicit option, else `JLD_PARSE_THREADS`, else
/// `min(available_parallelism, 8)`.
pub(crate) fn parse_threads(option: usize) -> usize {
    let n = if option > 0 {
        option
    } else {
        env_usize("JLD_PARSE_THREADS").unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(8)
        })
    };
    n.clamp(1, 64)
}

/// Input queue capacity: `JLD_PARSE_QUEUE_BYTES`, else 64 MiB.
pub(crate) fn queue_bytes() -> usize {
    env_usize("JLD_PARSE_QUEUE_BYTES").unwrap_or(QUEUE_BYTES)
}

// ---------------------------------------------------------------------------
// Byte budget
// ---------------------------------------------------------------------------

/// A counting semaphore over bytes.
struct ByteBudget {
    capacity: usize,
    /// `None` once closed.
    used: Mutex<Option<usize>>,
    freed: Condvar,
}

impl ByteBudget {
    fn new(capacity: usize) -> ByteBudget {
        ByteBudget {
            capacity,
            used: Mutex::new(Some(0)),
            freed: Condvar::new(),
        }
    }

    /// Block until `n` bytes fit, or until nothing else is held (so a request larger than
    /// the capacity still makes progress). Returns `false` if the budget was closed.
    fn acquire(&self, n: usize) -> bool {
        let mut used = self.used.lock().unwrap();
        loop {
            match *used {
                None => return false,
                Some(u) if u == 0 || u.saturating_add(n) <= self.capacity => {
                    *used = Some(u + n);
                    return true;
                }
                Some(_) => used = self.freed.wait(used).unwrap(),
            }
        }
    }

    fn release(&self, n: usize) {
        if let Some(u) = self.used.lock().unwrap().as_mut() {
            *u -= n;
        }
        self.freed.notify_all();
    }

    /// Fail all current and future `acquire` calls.
    fn close(&self) {
        *self.used.lock().unwrap() = None;
        self.freed.notify_all();
    }
}

// ---------------------------------------------------------------------------
// Batches
// ---------------------------------------------------------------------------

/// One non-blank line; its bytes are `raw[start..start + len]` of the owning batch.
struct RawLine {
    no: u64,
    offset: u64,
    start: usize,
    len: usize,
    oversized: bool,
}

/// Consecutive committed lines of one file.
#[derive(Default)]
struct Batch {
    raw: Vec<u8>,
    lines: Vec<RawLine>,
    blank_lines: u64,
    /// Physical lines in the batch, including blank ones.
    physical_lines: usize,
    /// Number of the last line.
    last_line: u64,
    /// Exclusive end offset of the last line.
    end: u64,
}

impl Batch {
    /// Bytes charged to the budgets: line bytes plus per-line bookkeeping.
    fn cost(&self) -> usize {
        self.raw.len() + self.lines.len() * size_of::<RawLine>()
    }
}

/// A document waiting for its payload location and system columns.
pub(crate) struct PendingDoc {
    pub line_no: u64,
    pub offset: u64,
    start: usize,
    len: usize,
    pub doc: TantivyDocument,
}

/// The outcome of parsing one batch.
#[derive(Default)]
pub(crate) struct ParsedBatch {
    raw: Vec<u8>,
    pub pending: Vec<PendingDoc>,
    /// The first [`MAX_ERROR_REPORTS`] record errors of the batch, in line order.
    pub errors: Vec<ErrorReport>,
    pub record_errors: ErrorCounts,
    pub field_errors: ErrorCounts,
    /// Field errors keyed by (pointer, kind), so reports can name the field.
    pub field_error_details: BTreeMap<(String, String), u64>,
    pub skipped_lines: u64,
    pub blank_lines: u64,
    /// Number of the last line of the batch.
    pub last_line: u64,
    /// Exclusive end offset of the last line of the batch.
    pub end: u64,
    /// First error under `--strict`; parsing stopped there.
    failure: Option<EngineError>,
    cost: usize,
}

impl ParsedBatch {
    /// The original bytes of a pending record.
    pub fn raw(&self, d: &PendingDoc) -> &[u8] {
        &self.raw[d.start..d.start + d.len]
    }
}

// ---------------------------------------------------------------------------
// Cancellation
// ---------------------------------------------------------------------------

/// State shared by the three stages.
struct Shared {
    queued: ByteBudget,
    in_flight: ByteBudget,
    /// Lowest sequence number that failed (`u64::MAX`: none). Earlier batches are still
    /// parsed, so the error that is reported is always the first one in the file.
    failed_seq: AtomicU64,
}

impl Shared {
    fn fail(&self, seq: u64) {
        self.failed_seq.fetch_min(seq, Ordering::Relaxed);
    }
    fn cancel(&self) {
        self.fail(0);
        self.queued.close();
        self.in_flight.close();
    }
}

/// Unblocks the other stages when one of them stops, normally or by panicking.
struct CancelOnDrop<'a> {
    shared: &'a Shared,
    only_on_panic: bool,
}

impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        if !self.only_on_panic || std::thread::panicking() {
            self.shared.cancel();
        }
    }
}

// ---------------------------------------------------------------------------
// Pipeline
// ---------------------------------------------------------------------------

/// Where and how to read one file.
pub(crate) struct Source<'a> {
    pub file: &'a mut File,
    pub start_offset: u64,
    /// Number of lines before `start_offset`.
    pub start_line: u64,
    /// File size observed at stat time; nothing beyond it is read.
    pub size: u64,
    pub max_line: usize,
    pub mode: Mode,
}

/// Everything needed to turn a line into a document.
pub(crate) struct Parser<'a> {
    pub fields: &'a FieldMap,
    pub schema: &'a Schema,
    pub rel: &'a str,
    pub max_line: usize,
    pub strict: bool,
}

/// Frame, parse and commit one file. `commit` runs on the calling thread and receives every
/// batch in file order. Returns the number of source bytes read.
pub(crate) fn ingest(
    parser: &Parser<'_>,
    mut src: Source<'_>,
    sink: &mut Sink,
    threads: usize,
    queue_bytes: usize,
    mut commit: impl FnMut(ParsedBatch) -> Result<()>,
) -> Result<u64> {
    if src.size.saturating_sub(src.start_offset) <= BATCH_BYTES as u64 {
        return read_batches(&mut src, sink, |batch| {
            commit_parsed(parser.parse(batch), &mut commit)?;
            Ok(true)
        });
    }

    let shared = Shared {
        queued: ByteBudget::new(queue_bytes),
        in_flight: ByteBudget::new(queue_bytes.saturating_mul(2)),
        failed_seq: AtomicU64::new(u64::MAX),
    };
    let shared = &shared;
    std::thread::scope(|scope| {
        let (batch_tx, batch_rx) = mpsc::sync_channel::<(u64, Batch)>(QUEUE_BATCHES);
        // Unbounded, but never holds more than the `in_flight` budget admits.
        let (parsed_tx, parsed_rx) = mpsc::channel::<(u64, ParsedBatch)>();

        let reader = scope.spawn(move || {
            let mut seq = 0u64;
            read_batches(&mut src, sink, |batch| {
                let cost = batch.cost();
                if shared.failed_seq.load(Ordering::Relaxed) != u64::MAX
                    || !shared.in_flight.acquire(cost)
                    || !shared.queued.acquire(cost)
                    || batch_tx.send((seq, batch)).is_err()
                {
                    return Ok(false);
                }
                seq += 1;
                Ok(true)
            })
        });

        // Owned by the workers only: if they are all gone, the reader's `send` fails.
        let batch_rx = Arc::new(Mutex::new(batch_rx));
        for _ in 0..threads {
            let batch_rx = Arc::clone(&batch_rx);
            let parsed_tx = parsed_tx.clone();
            scope.spawn(move || {
                let _guard = CancelOnDrop {
                    shared,
                    only_on_panic: true,
                };
                loop {
                    let next = batch_rx.lock().unwrap().recv();
                    let Ok((seq, batch)) = next else { break };
                    let cost = batch.cost();
                    if seq > shared.failed_seq.load(Ordering::Relaxed) {
                        shared.queued.release(cost);
                        continue; // the committer stops before reaching this batch
                    }
                    let parsed = parser.parse(batch);
                    shared.queued.release(cost);
                    if parsed.failure.is_some() {
                        shared.fail(seq);
                    }
                    if parsed_tx.send((seq, parsed)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(batch_rx);
        drop(parsed_tx);

        let _guard = CancelOnDrop {
            shared,
            only_on_panic: false,
        };
        let mut waiting: BTreeMap<u64, ParsedBatch> = BTreeMap::new();
        let mut next = 0u64;
        while let Ok((seq, parsed)) = parsed_rx.recv() {
            waiting.insert(seq, parsed);
            while let Some(parsed) = waiting.remove(&next) {
                let cost = parsed.cost;
                commit_parsed(parsed, &mut commit)?;
                shared.in_flight.release(cost);
                next += 1;
            }
        }
        // A read error surfaces after everything before it, as in a serial loop.
        match reader.join() {
            Ok(bytes_read) => bytes_read,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

fn commit_parsed(
    mut parsed: ParsedBatch,
    commit: &mut impl FnMut(ParsedBatch) -> Result<()>,
) -> Result<()> {
    match parsed.failure.take() {
        Some(e) => Err(e),
        None => commit(parsed),
    }
}

/// Frame the source into batches, feeding `sink` the exact raw bytes of every committed
/// line. Stops early when `emit` returns `false`. Returns the number of bytes read.
fn read_batches(
    src: &mut Source<'_>,
    sink: &mut Sink,
    mut emit: impl FnMut(Batch) -> Result<bool>,
) -> Result<u64> {
    src.file.seek(SeekFrom::Start(src.start_offset))?;
    let limit = src.size.saturating_sub(src.start_offset);
    let mut framer = LineFramer::new_at(
        &mut *src.file,
        limit,
        src.max_line,
        src.start_offset,
        src.start_line,
    );
    let new_batch = || Batch {
        raw: Vec::with_capacity(limit.min(BATCH_BYTES as u64) as usize),
        ..Batch::default()
    };
    let mut batch = new_batch();
    while let Some(line) = framer.next_line()? {
        if !line.has_lf && src.mode == Mode::AppendOnly {
            break; // pending tail: not a committed line, so it does not count in `lines`
        }
        let full = batch.physical_lines >= BATCH_LINES
            || (!batch.raw.is_empty() && batch.raw.len() + line.bytes.len() > BATCH_BYTES);
        if full && !emit(std::mem::replace(&mut batch, new_batch()))? {
            return Ok(framer.bytes_read);
        }
        if line.oversized {
            sink.skipped();
        } else {
            // Feed the exact raw bytes (record, optional CR, optional LF) to the digest sink.
            sink.feed(line.offset, line.bytes);
            let mut pos = line.offset + line.bytes.len() as u64;
            if line.end - pos > line.has_lf as u64 {
                sink.feed(pos, b"\r");
                pos += 1;
            }
            if line.has_lf {
                sink.feed(pos, b"\n");
            }
        }
        if line.is_blank() {
            batch.blank_lines += 1;
        } else {
            batch.lines.push(RawLine {
                no: line.no,
                offset: line.offset,
                start: batch.raw.len(),
                len: line.bytes.len(),
                oversized: line.oversized,
            });
            batch.raw.extend_from_slice(line.bytes);
        }
        batch.physical_lines += 1;
        batch.last_line = line.no;
        batch.end = line.end;
    }
    if batch.physical_lines > 0 {
        emit(batch)?;
    }
    Ok(framer.bytes_read)
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

impl Parser<'_> {
    fn parse(&self, batch: Batch) -> ParsedBatch {
        let mut out = ParsedBatch {
            pending: Vec::with_capacity(batch.lines.len()),
            blank_lines: batch.blank_lines,
            last_line: batch.last_line,
            end: batch.end,
            cost: batch.cost(),
            ..ParsedBatch::default()
        };
        for line in &batch.lines {
            match self.parse_line(&mut out, line, &batch.raw) {
                Ok(Some(doc)) => out.pending.push(PendingDoc {
                    line_no: line.no,
                    offset: line.offset,
                    start: line.start,
                    len: line.len,
                    doc,
                }),
                Ok(None) => {}
                Err(e) => {
                    out.failure = Some(e);
                    break;
                }
            }
        }
        out.raw = batch.raw;
        out
    }

    fn record_error(
        &self,
        out: &mut ParsedBatch,
        kind: &str,
        message: String,
        line: &RawLine,
    ) -> Result<()> {
        *out.record_errors.entry(kind.to_string()).or_default() += 1;
        out.skipped_lines += 1;
        if self.strict {
            return Err(EngineError::Strict(format!(
                "{}:{}: {kind}: {message}",
                self.rel, line.no
            )));
        }
        if out.errors.len() < MAX_ERROR_REPORTS {
            out.errors.push(ErrorReport {
                path: self.rel.to_string(),
                line: line.no,
                offset: line.offset,
                kind: kind.to_string(),
                message,
            });
        }
        Ok(())
    }

    fn field_error(
        &self,
        out: &mut ParsedBatch,
        pointer: &str,
        kind: FieldErrorKind,
    ) -> Result<()> {
        *out.field_errors
            .entry(kind.as_str().to_string())
            .or_default() += 1;
        *out.field_error_details
            .entry((pointer.to_string(), kind.as_str().to_string()))
            .or_default() += 1;
        if self.strict {
            return Err(EngineError::Strict(format!(
                "{}: field {pointer}: {}",
                self.rel,
                kind.as_str()
            )));
        }
        Ok(())
    }

    /// Build the document of one line, without payload location and system columns.
    /// `Ok(None)` is a skipped (reported) line; `Err` happens only in strict mode.
    fn parse_line(
        &self,
        out: &mut ParsedBatch,
        line: &RawLine,
        raw: &[u8],
    ) -> Result<Option<TantivyDocument>> {
        if line.oversized {
            let msg = format!("line exceeds {} bytes", self.max_line);
            self.record_error(out, "oversized_line", msg, line)?;
            return Ok(None);
        }
        let rec = match Record::parse(&raw[line.start..line.start + line.len]) {
            Ok(r) => r,
            Err(e) => {
                self.record_error(out, e.kind.as_str(), e.message.clone(), line)?;
                return Ok(None);
            }
        };
        let x = extract(&rec, self.schema);
        for fe in &x.field_errors {
            self.field_error(out, &fe.pointer, fe.kind)?;
        }
        let mut doc = TantivyDocument::default();
        if self.schema.is_default() {
            let field = self.fields.text[0].field;
            for (ptr, v) in &x.leaves {
                match analyzer::analyze(v) {
                    Ok(_) => doc.add_text(field, v),
                    Err(AnalysisError::OversizedTerm(_)) => {
                        self.field_error(out, ptr, FieldErrorKind::OversizedTerm)?
                    }
                }
            }
        } else {
            for (values, mapping) in x.text.iter().zip(&self.fields.text) {
                for v in values {
                    match analyzer::analyze(v) {
                        Ok(_) => doc.add_text(mapping.field, v),
                        Err(AnalysisError::OversizedTerm(_)) => {
                            self.field_error(out, &mapping.pointer, FieldErrorKind::OversizedTerm)?
                        }
                    }
                }
            }
        }
        for (values, (field, ptr)) in x.keyword.iter().zip(&self.fields.keyword) {
            for v in values {
                if v.len() > analyzer::MAX_TERM_BYTES {
                    self.field_error(out, ptr, FieldErrorKind::OversizedTerm)?;
                } else {
                    doc.add_text(*field, v);
                }
            }
        }
        for (values, (field, _)) in x.integer.iter().zip(&self.fields.integer) {
            for v in values {
                doc.add_i64(*field, *v);
            }
        }
        for (values, (field, _)) in x.datetime.iter().zip(&self.fields.datetime) {
            for v in values {
                doc.add_i64(*field, *v);
            }
        }
        for (values, (field, _)) in x.boolean.iter().zip(&self.fields.boolean) {
            for v in values {
                doc.add_bool(*field, *v);
            }
        }
        Ok(Some(doc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn budget_blocks_until_released_and_admits_oversized_requests_when_empty() {
        let b = ByteBudget::new(10);
        assert!(b.acquire(25), "larger than capacity, but nothing is held");
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|s| {
            let b = &b;
            s.spawn(move || tx.send(b.acquire(1)).unwrap());
            assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
            b.release(25);
            assert!(rx.recv_timeout(Duration::from_secs(10)).unwrap());
        });
    }

    #[test]
    fn closing_a_budget_wakes_waiters() {
        let b = ByteBudget::new(1);
        assert!(b.acquire(1));
        std::thread::scope(|s| {
            let waiter = s.spawn(|| b.acquire(1));
            b.close();
            assert!(!waiter.join().unwrap());
        });
        b.release(1);
        assert!(!b.acquire(1));
    }
}
