//! Read side: a pinned snapshot and query execution (JLD.SPEC.MD §4 "Query execution").
//!
//! A [`Snapshot`] pins one committed engine snapshot together with its manifest. It never
//! reloads, never opens source files and never parses source JSON.
//!
//! Query plan:
//! - **Text**: every clause (term or phrase) becomes a `DisjunctionMaxQuery` over the text
//!   fields, each `BoostQuery`-ed by its field boost — the *maximum* boosted BM25 score across
//!   fields per clause. Clauses are ANDed with a `BooleanQuery` so scores *sum* across clauses.
//! - **Filters**: each `--where` becomes a non-scoring constraint — a `TermQuery` for keyword,
//!   boolean and integer equality, or a range query for `< <= > >=`. Integer ranges pick
//!   between inverted-index enumeration (few distinct values in range) and a fast-field
//!   column scan (many), recorded in [`Explain`]. Filters are ANDed with the text query via
//!   `BoostQuery(…, 0.0)` so they contribute zero score.
//! - **Top K**: a bounded heap per segment keyed by `(score desc, file_no asc, offset asc)`
//!   exactly as the spec's ordering requires; merged across segments. Filter-only searches use
//!   the same ordering with score 0.
//! - **Payloads** are fetched only for the winners, grouped by block, after the global top K
//!   is known. `--ids` and `count` never touch the payload store.

use std::collections::BinaryHeap;
use std::ops::Bound;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use serde::Serialize;
use tantivy::collector::{Collector, SegmentCollector};
use tantivy::query::{
    BooleanQuery, BoostQuery, DisjunctionMaxQuery, EmptyQuery, FastFieldRangeQuery, PhraseQuery,
    Query, RangeQuery, TermQuery,
};
use tantivy::schema::{IndexRecordOption, Term};
use tantivy::{DocAddress, DocId, Score, Searcher, SegmentOrdinal, SegmentReader};

use jld_core::filter::{Filter, FilterField, FilterLiteral, FilterOp, TypedFilter};
use jld_core::query::{Clause, TextQuery};
use jld_core::schema::Schema;

use crate::fields::{self, FieldMap, SYS_FG, SYS_LN, SYS_OFF, SYS_PB, SYS_PL, SYS_PO};
use crate::manifest::Manifest;
use crate::payload::PayloadStore;
use crate::{EngineError, Result};

/// Which payload a search should attach to its hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadMode {
    /// IDs only: no payload block is ever fetched.
    None,
    /// Original record bytes (without delimiter).
    Record,
}

/// A search request.
#[derive(Debug, Clone)]
pub struct SearchRequest<'a> {
    pub query: Option<&'a TextQuery>,
    pub filters: &'a [TypedFilter<'a>],
    pub k: usize,
    pub payload: PayloadMode,
    /// Resume a **filter-only** search just past this record. Filter-only results are
    /// ordered by `(file number, byte offset)`, so the last hit of a page is a stable
    /// cursor for the next one — the way to walk a result set larger than the K limit.
    pub after: Option<Cursor>,
}

impl<'a> SearchRequest<'a> {
    pub fn new(
        query: Option<&'a TextQuery>,
        filters: &'a [TypedFilter<'a>],
        k: usize,
        payload: PayloadMode,
    ) -> Self {
        SearchRequest {
            query,
            filters,
            k,
            payload,
            after: None,
        }
    }
}

/// Pagination cursor: a record's position in the collection's stable order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct Cursor {
    pub file_no: u32,
    pub offset: u64,
}

/// One result.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub id: String,
    pub path: String,
    pub line: u64,
    pub offset: u64,
    pub score: f32,
    pub record: Option<Vec<u8>>,
}

/// Timings and counters for `--explain`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Explain {
    pub open_us: u64,
    pub plan_us: u64,
    pub match_us: u64,
    pub payload_us: u64,
    pub serialize_us: u64,
    /// Documents pushed into the per-segment heaps (before exclusions).
    pub candidates: u64,
    /// Positive matches dropped because a `-term` / `-"phrase"` clause matched them.
    pub excluded_hits: u64,
    pub segments: usize,
    pub payload_blocks_fetched: u64,
    pub plan: Vec<String>,
}

/// The system columns of one segment, opened once per snapshot.
///
/// Opening a column in Tantivy costs 25–400 µs depending on segment size, so the handles
/// are cached here and reused by every query instead of being re-opened per query and per
/// winner (which dominated query latency before this cache).
#[derive(Clone)]
pub struct SegmentCols {
    pub fg: tantivy::columnar::Column<u64>,
    pub off: tantivy::columnar::Column<u64>,
    pub ln: tantivy::columnar::Column<u64>,
    pub pb: tantivy::columnar::Column<u64>,
    pub po: tantivy::columnar::Column<u64>,
    pub pl: tantivy::columnar::Column<u64>,
}

/// A pinned, consistent (engine commit, manifest) pair.
pub struct Snapshot {
    pub(crate) uuid: [u8; 16],
    pub(crate) reader: tantivy::IndexReader,
    pub(crate) manifest: Manifest,
    pub(crate) schema: Arc<Schema>,
    pub(crate) fields: Arc<FieldMap>,
    pub(crate) payload: Arc<PayloadStore>,
    pub(crate) cols: Arc<Vec<SegmentCols>>,
    pub(crate) open_us: u64,
}

fn open_columns(searcher: &Searcher) -> Result<Vec<SegmentCols>> {
    let mut out = Vec::with_capacity(searcher.segment_readers().len());
    for sr in searcher.segment_readers() {
        let ff = sr.fast_fields();
        out.push(SegmentCols {
            fg: ff.u64(SYS_FG)?,
            off: ff.u64(SYS_OFF)?,
            ln: ff.u64(SYS_LN)?,
            pb: ff.u64(SYS_PB)?,
            po: ff.u64(SYS_PO)?,
            pl: ff.u64(SYS_PL)?,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Query construction
// ---------------------------------------------------------------------------

fn term_query_scored(field: tantivy::schema::Field, text: &str) -> Box<dyn Query> {
    Box::new(TermQuery::new(
        Term::from_field_text(field, text),
        IndexRecordOption::WithFreqs,
    ))
}

fn term_query_exact(field: tantivy::schema::Field, text: &str) -> Box<dyn Query> {
    Box::new(TermQuery::new(
        Term::from_field_text(field, text),
        IndexRecordOption::Basic,
    ))
}

/// Build the scored text query over the **positive** clauses: max over fields per clause,
/// summed over clauses. Excluded clauses are handled separately by [`build_exclusions`] and
/// the collector: Tantivy's phrase scorer cannot serve as a `MustNot` exclusion (it reports
/// a hit while positioned past the seek target, which breaks the boolean union's contract),
/// so exclusions are intersected forward-only in the collector instead.
pub fn build_text_query(fm: &FieldMap, q: &TextQuery) -> Box<dyn Query> {
    let mut clauses: Vec<(tantivy::query::Occur, Box<dyn Query>)> = Vec::new();
    for c in q.clauses.iter().filter(|c| !c.is_excluded()) {
        clauses.push((tantivy::query::Occur::Must, clause_query(fm, c)));
    }
    match clauses.len() {
        0 => Box::new(EmptyQuery),
        1 => clauses.pop().unwrap().1,
        _ => Box::new(BooleanQuery::new(clauses)),
    }
}

/// Non-scoring weights for the `-term` / `-"phrase"` clauses, one per clause.
pub fn build_exclusions(
    searcher: &Searcher,
    fm: &FieldMap,
    q: &TextQuery,
) -> tantivy::Result<Vec<Arc<dyn tantivy::query::Weight>>> {
    let mut out = Vec::new();
    for c in q.clauses.iter().filter(|c| c.is_excluded()) {
        let query = clause_query(fm, c.positive());
        let weight = query.weight(tantivy::query::EnableScoring::disabled_from_searcher(
            searcher,
        ))?;
        out.push(Arc::from(weight));
    }
    Ok(out)
}

/// One clause as a query: the disjunction max over the text fields (the boost only matters
/// for the scored path).
fn clause_query(fm: &FieldMap, c: &Clause) -> Box<dyn Query> {
    let mut disjuncts: Vec<Box<dyn Query>> = Vec::with_capacity(fm.text.len());
    for tf in &fm.text {
        let inner: Box<dyn Query> = match c {
            Clause::Term(t) => term_query_scored(tf.field, t),
            Clause::Phrase(tokens) => Box::new(PhraseQuery::new_with_offset(
                tokens
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (i, Term::from_field_text(tf.field, t)))
                    .collect(),
            )),
            Clause::Exclude(_) => unreachable!("callers pass positive clauses"),
        };
        disjuncts.push(if tf.boost != 1.0 {
            Box::new(BoostQuery::new(inner, tf.boost))
        } else {
            inner
        });
    }
    match disjuncts.len() {
        0 => Box::new(EmptyQuery),
        1 => disjuncts.pop().unwrap(),
        _ => Box::new(DisjunctionMaxQuery::new(disjuncts)),
    }
}

/// Above this many distinct values in range, a column scan beats term enumeration.
pub const RANGE_SCAN_THRESHOLD: u64 = 64;

/// Count distinct indexed terms of `field` in `[lo, hi]` across all segments, stopping as
/// soon as the column-scan threshold is exceeded (so the cost is bounded).
fn distinct_terms_in_range(
    searcher: &Searcher,
    field: tantivy::schema::Field,
    lo: i64,
    hi: i64,
) -> u64 {
    let mut total = 0u64;
    let (lower, upper) = i64_bounds(field, lo, hi);
    for sr in searcher.segment_readers() {
        if let Ok(inv) = sr.inverted_index(field) {
            let mut b = inv.terms().range();
            b = match &lower {
                Bound::Included(t) => b.ge(t.serialized_value_bytes()),
                Bound::Excluded(t) => b.gt(t.serialized_value_bytes()),
                Bound::Unbounded => b,
            };
            b = match &upper {
                Bound::Included(t) => b.le(t.serialized_value_bytes()),
                Bound::Excluded(t) => b.lt(t.serialized_value_bytes()),
                Bound::Unbounded => b,
            };
            if let Ok(mut stream) = b.into_stream() {
                while stream.advance() {
                    total += 1;
                    if total > RANGE_SCAN_THRESHOLD {
                        return total;
                    }
                }
            }
        }
    }
    total
}

fn i64_bounds(field: tantivy::schema::Field, lo: i64, hi: i64) -> (Bound<Term>, Bound<Term>) {
    let lower = Bound::Included(Term::from_field_i64(field, lo));
    let upper = if hi == i64::MAX {
        Bound::Unbounded
    } else {
        Bound::Excluded(Term::from_field_i64(field, hi + 1))
    };
    (lower, upper)
}

/// `[lo, hi]` inclusive bounds for an integer operator.
fn integer_range(op: FilterOp, v: i64) -> (i64, i64) {
    match op {
        FilterOp::Lt => (i64::MIN, v.saturating_sub(1)),
        FilterOp::Le => (i64::MIN, v),
        FilterOp::Gt => (v.saturating_add(1), i64::MAX),
        FilterOp::Ge => (v, i64::MAX),
        FilterOp::Eq => (v, v),
    }
}

fn undeclared(f: &Filter) -> EngineError {
    EngineError::Other(format!(
        "filter on {} was not validated against the schema",
        f.pointer
    ))
}

/// Build the non-scoring filter query. Appends one human-readable note per filter to `plan`.
pub fn build_filter_query(
    searcher: &Searcher,
    fm: &FieldMap,
    filters: &[TypedFilter<'_>],
    plan: &mut Vec<String>,
) -> Result<Box<dyn Query>> {
    let mut clauses: Vec<(tantivy::query::Occur, Box<dyn Query>)> = Vec::new();
    for tf in filters {
        let f = tf.filter;
        let q: Box<dyn Query> = match (tf.field, &f.value) {
            (FilterField::Keyword, FilterLiteral::Str(s)) => {
                let field = fm.keyword_field(&f.pointer).ok_or_else(|| undeclared(f))?;
                plan.push(format!("{} = {s:?} [keyword term]", f.pointer));
                term_query_exact(field, s)
            }
            (FilterField::Boolean, FilterLiteral::Bool(b)) => {
                let field = fm.boolean_field(&f.pointer).ok_or_else(|| undeclared(f))?;
                plan.push(format!("{} = {b} [boolean term]", f.pointer));
                Box::new(TermQuery::new(
                    Term::from_field_bool(field, *b),
                    IndexRecordOption::Basic,
                ))
            }
            (FilterField::Datetime, FilterLiteral::Int(_) | FilterLiteral::Str(_)) => {
                // Both literal spellings were resolved to epoch milliseconds at validation.
                let field = fm.datetime_field(&f.pointer).ok_or_else(|| undeclared(f))?;
                let i = tf.millis();
                if f.op == FilterOp::Eq {
                    plan.push(format!("{} = {i} [datetime term]", f.pointer));
                    Box::new(TermQuery::new(
                        Term::from_field_i64(field, i),
                        IndexRecordOption::Basic,
                    ))
                } else {
                    let (lo, hi) = integer_range(f.op, i);
                    let distinct = distinct_terms_in_range(searcher, field, lo, hi);
                    let (lower, upper) = i64_bounds(field, lo, hi);
                    if distinct <= RANGE_SCAN_THRESHOLD {
                        plan.push(format!(
                            "{} {} {i} [datetime inverted range: {distinct} distinct values]",
                            f.pointer,
                            f.op.as_str()
                        ));
                        Box::new(RangeQuery::new(lower, upper))
                    } else {
                        plan.push(format!(
                            "{} {} {i} [datetime column scan: {distinct} distinct values]",
                            f.pointer,
                            f.op.as_str()
                        ));
                        Box::new(FastFieldRangeQuery::new(lower, upper))
                    }
                }
            }
            (FilterField::Integer, FilterLiteral::Int(i)) => {
                let field = fm.integer_field(&f.pointer).ok_or_else(|| undeclared(f))?;
                if f.op == FilterOp::Eq {
                    plan.push(format!("{} = {i} [integer term]", f.pointer));
                    Box::new(TermQuery::new(
                        Term::from_field_i64(field, *i),
                        IndexRecordOption::Basic,
                    ))
                } else {
                    let (lo, hi) = integer_range(f.op, *i);
                    let distinct = distinct_terms_in_range(searcher, field, lo, hi);
                    let (lower, upper) = i64_bounds(field, lo, hi);
                    if distinct <= RANGE_SCAN_THRESHOLD {
                        plan.push(format!(
                            "{} {} {i} [inverted range: {distinct} distinct values]",
                            f.pointer,
                            f.op.as_str()
                        ));
                        Box::new(RangeQuery::new(lower, upper))
                    } else {
                        plan.push(format!(
                            "{} {} {i} [column scan: {distinct} distinct values]",
                            f.pointer,
                            f.op.as_str()
                        ));
                        Box::new(FastFieldRangeQuery::new(lower, upper))
                    }
                }
            }
            _ => return Err(undeclared(f)),
        };
        clauses.push((tantivy::query::Occur::Must, q));
    }
    Ok(match clauses.len() {
        0 => Box::new(tantivy::query::AllQuery),
        1 => clauses.pop().unwrap().1,
        _ => Box::new(BooleanQuery::new(clauses)),
    })
}

// ---------------------------------------------------------------------------
// Top-K collector with spec ordering
// ---------------------------------------------------------------------------

/// Monotone integer key for a finite f32 (so the heap never compares floats).
#[inline]
fn score_key(s: f32) -> u32 {
    let b = s.to_bits();
    b ^ ((((b >> 31) as i32) >> 1) as u32)
}

#[inline]
fn unkey(k: u32) -> f32 {
    f32::from_bits(k ^ (((k >> 31) as i32) >> 1) as u32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cand {
    score_key: u32,
    file_no: u32,
    off: u64,
    generation: u32,
    doc: DocAddress,
}

/// `Ordering::Less` when `a` ranks before `b`: higher score, then lower file number, then
/// lower offset. Ties beyond that fall back to document address so merging is deterministic.
fn ranks_before(a: &Cand, b: &Cand) -> std::cmp::Ordering {
    b.score_key
        .cmp(&a.score_key)
        .then(a.file_no.cmp(&b.file_no))
        .then(a.off.cmp(&b.off))
        .then(a.doc.cmp(&b.doc))
}

/// Ordering so that the `BinaryHeap` root (its maximum) is the **worst** candidate:
/// a better candidate compares `Less`, so it sinks and the worst stays on top for eviction.
impl Ord for Cand {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        ranks_before(self, other)
    }
}
impl PartialOrd for Cand {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Bounded top-K collector ordered by `(score desc, file_no asc, offset asc)`.
pub(crate) struct TopKCollector {
    k: usize,
    scored: bool,
    cols: Arc<Vec<SegmentCols>>,
    /// Forward-only intersections for `-term` / `-"phrase"` clauses (see [`build_exclusions`]).
    excludes: Vec<Arc<dyn tantivy::query::Weight>>,
    excluded: std::sync::atomic::AtomicU64,
    /// Lower bound for filter-only pagination: records at or before it are skipped.
    after: Option<Cursor>,
}

pub struct TopKSegmentCollector {
    ord: u32,
    heap: BinaryHeap<Cand>,
    k: usize,
    fg: tantivy::columnar::Column<u64>,
    off: tantivy::columnar::Column<u64>,
    /// One exclusion scorer per `-` clause; each is advanced monotonically with the
    /// candidates, so `advance(target)` always sees `target >= doc()`.
    excludes: Vec<Box<dyn tantivy::query::Scorer>>,
    excluded: u64,
    candidates: u64,
    after: Option<Cursor>,
}

impl TopKSegmentCollector {
    /// `true` when `doc` matches any exclusion. Candidates arrive in increasing order, so
    /// every seek target is at or past each exclusion's position (a forward-only merge).
    #[inline]
    fn is_excluded(&mut self, doc: DocId) -> bool {
        use tantivy::DocSet;
        for ex in &mut self.excludes {
            if ex.doc() < doc {
                ex.seek(doc);
            }
            if ex.doc() == doc {
                return true;
            }
        }
        false
    }
}

impl Collector for TopKCollector {
    type Fruit = (Vec<Cand>, u64);
    type Child = TopKSegmentCollector;

    fn for_segment(
        &self,
        segment_local_id: SegmentOrdinal,
        segment: &SegmentReader,
    ) -> tantivy::Result<Self::Child> {
        let c = &self.cols[segment_local_id as usize];
        let mut excludes = Vec::with_capacity(self.excludes.len());
        for w in &self.excludes {
            excludes.push(w.scorer(segment, 1.0)?);
        }
        Ok(TopKSegmentCollector {
            ord: segment_local_id,
            heap: BinaryHeap::with_capacity(self.k.min(256)),
            k: self.k,
            fg: c.fg.clone(),
            off: c.off.clone(),
            excludes,
            excluded: 0,
            candidates: 0,
            after: self.after,
        })
    }

    fn requires_scoring(&self) -> bool {
        self.scored
    }

    fn merge_fruits(
        &self,
        fruits: Vec<<Self::Child as SegmentCollector>::Fruit>,
    ) -> tantivy::Result<Self::Fruit> {
        let mut candidates = 0u64;
        let mut all: Vec<Cand> = Vec::new();
        for (f, n, excluded) in fruits {
            candidates += n;
            self.excluded
                .fetch_add(excluded, std::sync::atomic::Ordering::Relaxed);
            all.extend(f);
        }
        if all.len() > self.k {
            all.select_nth_unstable_by(self.k, ranks_before);
            all.truncate(self.k);
        }
        all.sort_by(ranks_before);
        Ok((all, candidates))
    }
}

impl SegmentCollector for TopKSegmentCollector {
    type Fruit = (Vec<Cand>, u64, u64);

    #[inline]
    fn collect(&mut self, doc: DocId, score: Score) {
        self.candidates += 1;
        if !self.excludes.is_empty() && self.is_excluded(doc) {
            self.excluded += 1;
            return;
        }
        let fg = self.fg.first(doc).unwrap_or(0);
        let file_no = (fg >> 32) as u32;
        let off = self.off.first(doc).unwrap_or(0);
        if let Some(after) = self.after {
            // Filter-only pages are ordered by (file number, offset); skip everything up
            // to and including the cursor.
            if file_no < after.file_no || (file_no == after.file_no && off <= after.offset) {
                return;
            }
        }
        let c = Cand {
            score_key: score_key(score),
            file_no,
            off,
            generation: fg as u32,
            doc: DocAddress::new(self.ord, doc),
        };
        if self.heap.len() < self.k {
            self.heap.push(c);
        } else if let Some(worst) = self.heap.peek()
            && &c < worst
        {
            self.heap.pop();
            self.heap.push(c);
        }
    }

    fn harvest(self) -> Self::Fruit {
        (
            self.heap.into_iter().collect(),
            self.candidates,
            self.excluded,
        )
    }
}

// ---------------------------------------------------------------------------
// Snapshot
// ---------------------------------------------------------------------------

impl Snapshot {
    /// Open the latest committed snapshot of the collection generation in `gen_dir`.
    ///
    /// The commit payload is read before and after the reader is built; if it changed (a
    /// concurrent update committed in between) the open is retried, so the (reader, manifest)
    /// pair is always consistent.
    pub fn open(
        gen_dir: &Path,
        uuid: [u8; 16],
        schema: Arc<Schema>,
        fields: Arc<FieldMap>,
    ) -> Result<Snapshot> {
        let t0 = Instant::now();
        let index_dir = gen_dir.join("index");
        if !index_dir.join("meta.json").exists() {
            return Err(EngineError::Unavailable(
                "no committed snapshot; run `jld update`".into(),
            ));
        }
        let index = tantivy::Index::open_in_dir(&index_dir)?;
        fields::register_tokenizer(&index);
        let store = crate::manifest::ManifestStore::new(gen_dir.join("manifests"));
        let schema_fp = schema.fingerprint();
        let mut attempts = 0u32;
        loop {
            attempts += 1;
            let payload_before = index.load_metas()?.payload;
            let Some(p) = payload_before.as_deref() else {
                return Err(EngineError::Unavailable(
                    "no committed snapshot; run `jld update`".into(),
                ));
            };
            let manifest = crate::load_manifest_for_payload(p, &store)?;
            if manifest.schema_fingerprint != schema_fp {
                return Err(EngineError::IncompatibleFormat(format!(
                    "index was built with schema {} but the collection schema is {}; run `jld rebuild`",
                    manifest.schema_fingerprint, schema_fp
                )));
            }
            let reader = index
                .reader_builder()
                .reload_policy(tantivy::ReloadPolicy::Manual)
                .try_into()?;
            // Map the payload files before re-checking the commit: if it is still current, no
            // later update or compaction had removed anything this snapshot refers to, and
            // the mappings keep the data alive from here on.
            let payload = PayloadStore::with_codecs(
                gen_dir.join("payload"),
                Arc::new(manifest.payload_codecs.clone()),
            );
            payload.pin(&manifest.payload_updates);
            let payload_after = index.load_metas()?.payload;
            // The pair is consistent only if the commit did not move under us *and* the
            // reader's view agrees with the manifest. Tantivy republishes `meta.json` from
            // background merges with the previous payload; a reader landing on such a
            // publication would otherwise return a torn snapshot (e.g. zero segments).
            let live = reader.searcher().num_docs();
            if (payload_after.as_deref() == Some(p) && live == manifest.live_records)
                || attempts >= 64
            {
                if payload_after.as_deref() == Some(p) && live != manifest.live_records {
                    return Err(EngineError::Unavailable(format!(
                        "index is being modified (reader sees {live} records, manifest {}); retry",
                        manifest.live_records
                    )));
                }
                let cols = Arc::new(open_columns(&reader.searcher())?);
                return Ok(Snapshot {
                    uuid,
                    reader,
                    manifest,
                    schema,
                    fields,
                    payload: Arc::new(payload),
                    cols,
                    open_us: t0.elapsed().as_micros() as u64,
                });
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    pub fn fields(&self) -> &FieldMap {
        &self.fields
    }

    pub fn searcher(&self) -> Searcher {
        self.reader.searcher()
    }

    pub fn num_segments(&self) -> usize {
        self.reader.searcher().segment_readers().len()
    }

    /// The payload store with this snapshot's files mapped.
    pub(crate) fn payload_store(&self) -> &PayloadStore {
        &self.payload
    }

    pub fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    /// Count records matching the filters (all records when empty). No heap, no payload.
    pub fn count(&self, filters: &[TypedFilter<'_>]) -> Result<u64> {
        let searcher = self.reader.searcher();
        if filters.is_empty() {
            return Ok(searcher.num_docs());
        }
        let q = build_filter_query(&searcher, &self.fields, filters, &mut Vec::new())?;
        Ok(q.count(&searcher)? as u64)
    }

    /// Number of records matching the text query (exclusions honoured) and every filter.
    /// Reads no payload. With `k = 1` every matching document still passes through the
    /// collector, which counts the candidates and the ones exclusions dropped.
    pub fn count_matching(
        &self,
        query: Option<&TextQuery>,
        filters: &[TypedFilter<'_>],
    ) -> Result<u64> {
        let Some(query) = query else {
            return self.count(filters);
        };
        let req = SearchRequest {
            query: Some(query),
            filters,
            k: 1,
            payload: PayloadMode::None,
            after: None,
        };
        let mut ex = Explain::default();
        self.search(&req, Some(&mut ex))?;
        Ok(ex.candidates.saturating_sub(ex.excluded_hits))
    }

    /// Ranked search. The caller guarantees text or at least one filter, and `k >= 1`.
    pub fn search(
        &self,
        req: &SearchRequest<'_>,
        explain: Option<&mut Explain>,
    ) -> Result<Vec<Hit>> {
        let mut ex = Explain {
            open_us: self.open_us,
            ..Default::default()
        };
        let searcher = self.reader.searcher();
        let t = Instant::now();
        let mut filter_q = None;
        if !req.filters.is_empty() {
            filter_q = Some(build_filter_query(
                &searcher,
                &self.fields,
                req.filters,
                &mut ex.plan,
            )?);
        }
        let query: Box<dyn Query> = match (req.query, filter_q) {
            (Some(tq), Some(fq)) => Box::new(BooleanQuery::new(vec![
                (
                    tantivy::query::Occur::Must,
                    build_text_query(&self.fields, tq),
                ),
                (
                    tantivy::query::Occur::Must,
                    Box::new(BoostQuery::new(fq, 0.0)),
                ),
            ])),
            (Some(tq), None) => build_text_query(&self.fields, tq),
            (None, Some(fq)) => fq,
            (None, None) => Box::new(EmptyQuery),
        };
        ex.segments = searcher.segment_readers().len();
        if let Some(tq) = req.query {
            let neg = tq.clauses.iter().filter(|c| c.is_excluded()).count();
            ex.plan.push(format!(
                "text: {} clause(s) ({} excluded) across {} field(s)",
                tq.clauses.len(),
                neg,
                self.fields.text.len()
            ));
        }
        ex.plan_us = t.elapsed().as_micros() as u64;

        let t = Instant::now();
        let excludes = match req.query {
            Some(q) => build_exclusions(&searcher, &self.fields, q)?,
            None => Vec::new(),
        };
        if req.after.is_some() && req.query.is_some() {
            return Err(EngineError::Other(
                "--after needs a filter-only search: ranked results have no stable cursor".into(),
            ));
        }
        let collector = TopKCollector {
            k: req.k,
            scored: req.query.is_some(),
            cols: self.cols.clone(),
            excludes,
            excluded: Default::default(),
            after: req.after,
        };
        let (cands, candidates) = searcher.search(&query, &collector)?;
        ex.candidates = candidates;
        ex.excluded_hits = collector
            .excluded
            .load(std::sync::atomic::Ordering::Relaxed);
        ex.match_us = t.elapsed().as_micros() as u64;

        // Materialise columns for the winners only.
        let t = Instant::now();
        let mut rows: Vec<(Cand, [u64; 5])> = Vec::with_capacity(cands.len());
        for c in &cands {
            let cols = &self.cols[c.doc.segment_ord as usize];
            let d = c.doc.doc_id;
            let v = |col: &tantivy::columnar::Column<u64>| col.first(d).unwrap_or(0);
            rows.push((
                *c,
                [
                    v(&cols.ln),
                    v(&cols.pb),
                    v(&cols.po),
                    v(&cols.pl),
                    v(&cols.off),
                ],
            ));
        }
        let mut records: Vec<Option<Vec<u8>>> = vec![None; rows.len()];
        if req.payload == PayloadMode::Record {
            let mut order: Vec<usize> = (0..rows.len()).collect();
            order.sort_by_key(|i| (rows[*i].1[1], rows[*i].1[2]));
            let mut last_block = u64::MAX;
            for i in order {
                let block = rows[i].1[1];
                if block != last_block {
                    ex.payload_blocks_fetched += 1;
                    last_block = block;
                }
                records[i] = Some(self.payload.fetch(
                    block,
                    rows[i].1[2] as u32,
                    rows[i].1[3] as u32,
                )?);
            }
        }
        ex.payload_us = t.elapsed().as_micros() as u64;

        let t = Instant::now();
        let out = rows
            .iter()
            .zip(records)
            .map(|((c, cols), record)| {
                let path = self
                    .manifest
                    .entry_by_file_no(c.file_no)
                    .map(|e| e.path.as_str())
                    .unwrap_or("");
                Hit {
                    id: jld_core::id::encode(self.uuid, path, c.generation, c.off),
                    path: path.to_string(),
                    line: cols[0],
                    offset: cols[4],
                    score: if req.query.is_some() {
                        unkey(c.score_key)
                    } else {
                        0.0
                    },
                    record,
                }
            })
            .collect();
        ex.serialize_us = t.elapsed().as_micros() as u64;
        if let Some(e) = explain {
            *e = ex;
        }
        Ok(out)
    }

    /// Point lookup by ID: original record bytes, or `None` when the ID is unknown or was
    /// invalidated by a replacement. Decoding never touches the filesystem.
    pub fn get(&self, id: &str) -> Result<Option<Vec<u8>>> {
        let parts = jld_core::id::decode(id).map_err(|e| EngineError::NotFound(e.to_string()))?;
        if parts.collection != self.uuid {
            return Err(EngineError::NotFound(
                "id belongs to a different collection".into(),
            ));
        }
        let Some(entry) = self.manifest.entry_by_path(&parts.path) else {
            return Ok(None);
        };
        if entry.generation != parts.generation {
            return Ok(None);
        }
        let searcher = self.reader.searcher();
        let sys = &self.fields.sys;
        let q = BooleanQuery::new(vec![
            (
                tantivy::query::Occur::Must,
                term_query_exact(
                    sys.filegen,
                    &fields::filegen_term_text(entry.file_no, entry.generation),
                ),
            ),
            (
                tantivy::query::Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_u64(sys.off, parts.offset),
                    IndexRecordOption::Basic,
                )),
            ),
        ]);
        let Some(addr) = searcher.search(&q, &FirstDoc)? else {
            return Ok(None);
        };
        let cols = &self.cols[addr.segment_ord as usize];
        let v = |c: &tantivy::columnar::Column<u64>| c.first(addr.doc_id).unwrap_or(0);
        let (pb, po, pl) = (v(&cols.pb), v(&cols.po) as u32, v(&cols.pl) as u32);
        Ok(Some(self.payload.fetch(pb, po, pl)?))
    }
}

/// Collector that stops reasoning after the first matching document (used by `get`).
struct FirstDoc;

struct FirstDocSegment {
    ord: u32,
    doc: Option<DocId>,
}

impl Collector for FirstDoc {
    type Fruit = Option<DocAddress>;
    type Child = FirstDocSegment;

    fn for_segment(
        &self,
        segment_local_id: SegmentOrdinal,
        _segment: &SegmentReader,
    ) -> tantivy::Result<Self::Child> {
        Ok(FirstDocSegment {
            ord: segment_local_id,
            doc: None,
        })
    }

    fn requires_scoring(&self) -> bool {
        false
    }

    fn merge_fruits(
        &self,
        fruits: Vec<<Self::Child as SegmentCollector>::Fruit>,
    ) -> tantivy::Result<Self::Fruit> {
        Ok(fruits.into_iter().flatten().next())
    }
}

impl SegmentCollector for FirstDocSegment {
    type Fruit = Option<DocAddress>;

    fn collect(&mut self, doc: DocId, _score: Score) {
        if self.doc.is_none() {
            self.doc = Some(doc);
        }
    }

    fn harvest(self) -> Self::Fruit {
        self.doc.map(|d| DocAddress::new(self.ord, d))
    }
}
