//! Discovery and positional access on a pinned [`Snapshot`].
//!
//! * [`Snapshot::discover`] reports which fields exist and which values they hold, from term
//!   dictionaries, postings, fieldnorms and column indexes alone. It never reads a payload
//!   block or a source file.
//! * [`Snapshot::get_at`] and [`Snapshot::records_in_range`] resolve `path:line` through the
//!   manifest and the postings of the file's `__filegen` term.
//!
//! Every count covers **live** records only. Term dictionaries keep the document frequency of
//! replaced records until a merge, so in segments with deletions the postings are walked
//! against the alive bitset; elsewhere the stored document frequency is already exact.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use serde::Serialize;
use tantivy::collector::DocSetCollector;
use tantivy::columnar::{Column, MonotonicallyMappableToU64};
use tantivy::query::{BooleanQuery, ExistsQuery, Query, TermQuery};
use tantivy::schema::{Field, IndexRecordOption, Term};
use tantivy::termdict::TermMerger;
use tantivy::{DocAddress, DocSet, Searcher, TERMINATED};

use crate::fields::{
    boolean_field_name, datetime_field_name, filegen_term_text, integer_field_name,
};
use crate::manifest::FileEntry;
use crate::reader::Cursor;
use crate::{EngineError, Hit, Result, Snapshot};

/// Values reported per field when the caller has no preference.
pub const DEFAULT_DISCOVER_LIMIT: usize = 10;
/// Largest `limit` accepted by [`Snapshot::discover`].
pub const MAX_DISCOVER_LIMIT: usize = 1_000;
/// Largest `count` accepted by [`Snapshot::records_in_range`].
pub const MAX_RANGE_RECORDS: u64 = 1_000;

/// What a snapshot can be searched and filtered on. Fields keep their schema order.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FieldSummary {
    pub text: Vec<TextFieldSummary>,
    pub keyword: Vec<KeywordSummary>,
    pub integer: Vec<IntegerSummary>,
    /// Datetime fields: min/max/distinct/top values as epoch milliseconds.
    pub datetime: Vec<IntegerSummary>,
    pub boolean: Vec<BooleanSummary>,
    /// Live records in the snapshot.
    pub records: u64,
}

/// One text field; `pointer` is `*` for the shared field of the default schema.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TextFieldSummary {
    pub pointer: String,
    pub boost: f32,
    pub distinct_terms: u64,
    /// Records holding at least one term.
    pub docs_with_value: u64,
    /// `(term, records)`, most frequent first, ties by term bytes.
    pub top_terms: Vec<(String, u64)>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KeywordSummary {
    pub pointer: String,
    pub distinct_terms: u64,
    pub docs_with_value: u64,
    /// `(value, records)`, most frequent first, ties by value bytes.
    pub top_values: Vec<(String, u64)>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IntegerSummary {
    pub pointer: String,
    /// Smallest live value; 0 when `docs_with_value` is 0.
    pub min: i64,
    /// Largest live value; 0 when `docs_with_value` is 0.
    pub max: i64,
    pub distinct_values: u64,
    pub docs_with_value: u64,
    /// `(value, records)`, most frequent first, ties by value.
    pub top_values: Vec<(i64, u64)>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BooleanSummary {
    pub pointer: String,
    pub true_docs: u64,
    pub false_docs: u64,
    /// Records holding at least one boolean. Less than `true_docs + false_docs` when a
    /// record holds both.
    pub docs_with_value: u64,
}

/// Live terms of one field, merged over all segments.
#[derive(Default)]
struct TermScan {
    distinct: u64,
    /// Serialized terms, most frequent first, ties in term order.
    top: Vec<(Vec<u8>, u64)>,
    first: Vec<u8>,
    last: Vec<u8>,
}

/// Stream the merged term dictionaries. Memory is bounded by `limit`, not by the number of
/// distinct terms, which for trace IDs is the number of records.
fn scan_terms(searcher: &Searcher, field: Field, limit: usize) -> Result<TermScan> {
    let segments = searcher.segment_readers();
    let inverted = segments
        .iter()
        .map(|s| s.inverted_index(field))
        .collect::<tantivy::Result<Vec<_>>>()?;
    let streams = inverted
        .iter()
        .map(|i| i.terms().stream())
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut merger = TermMerger::new(streams);
    let mut scan = TermScan::default();
    // The root is the entry to evict: the lowest count, then the largest term.
    let mut heap: BinaryHeap<(Reverse<u64>, Vec<u8>)> = BinaryHeap::new();
    while merger.advance() {
        let mut docs = 0u64;
        for (ord, info) in merger.current_segment_ords_and_term_infos() {
            docs += u64::from(match segments[ord].alive_bitset() {
                None => info.doc_freq,
                Some(alive) => inverted[ord]
                    .read_postings_from_terminfo(&info, IndexRecordOption::Basic)?
                    .doc_freq_given_deletes(alive),
            });
        }
        if docs == 0 {
            continue;
        }
        let key = merger.key();
        if scan.distinct == 0 {
            scan.first = key.to_vec();
        }
        scan.last.clear();
        scan.last.extend_from_slice(key);
        scan.distinct += 1;
        // Terms arrive in order, so on a tie the one already in the heap wins.
        if heap.len() < limit {
            heap.push((Reverse(docs), key.to_vec()));
        } else if heap.peek().is_some_and(|(worst, _)| docs > worst.0) {
            heap.pop();
            heap.push((Reverse(docs), key.to_vec()));
        }
    }
    scan.top = heap
        .into_sorted_vec()
        .into_iter()
        .map(|(docs, term)| (term, docs.0))
        .collect();
    Ok(scan)
}

/// Live documents with at least one token in a text or keyword field. These fields have no
/// column, so `ExistsQuery` cannot serve them; their fieldnorm (token count) is zero exactly
/// when no term was indexed.
fn docs_with_tokens(searcher: &Searcher, field: Field) -> Result<u64> {
    let mut total = 0u64;
    for segment in searcher.segment_readers() {
        let norms = segment.get_fieldnorms_reader(field)?;
        total += segment
            .doc_ids_alive()
            .filter(|doc| norms.fieldnorm_id(*doc) != 0)
            .count() as u64;
    }
    Ok(total)
}

fn docs_with_column(searcher: &Searcher, name: String) -> Result<u64> {
    Ok(ExistsQuery::new(name, false).count(searcher)? as u64)
}

fn text_terms(terms: Vec<(Vec<u8>, u64)>) -> Vec<(String, u64)> {
    terms
        .into_iter()
        .map(|(term, docs)| (String::from_utf8_lossy(&term).into_owned(), docs))
        .collect()
}

/// Decode an i64 term: big-endian bytes of its order-preserving u64 mapping.
fn integer_term(bytes: &[u8]) -> Result<i64> {
    let bytes = bytes
        .try_into()
        .map_err(|_| EngineError::Corruption("integer term is not 8 bytes long".into()))?;
    Ok(i64::from_u64(u64::from_be_bytes(bytes)))
}

impl Snapshot {
    /// Which fields exist, how many records have them, and their `limit` most frequent
    /// values (at most [`MAX_DISCOVER_LIMIT`]).
    pub fn discover(&self, limit: usize) -> Result<FieldSummary> {
        if limit > MAX_DISCOVER_LIMIT {
            return Err(EngineError::Other(format!(
                "cannot report more than {MAX_DISCOVER_LIMIT} values per field (asked for {limit})"
            )));
        }
        let searcher = self.reader.searcher();
        let mut summary = FieldSummary {
            records: searcher.num_docs(),
            ..FieldSummary::default()
        };
        for mapping in &self.fields.text {
            let scan = scan_terms(&searcher, mapping.field, limit)?;
            summary.text.push(TextFieldSummary {
                pointer: mapping.pointer.clone(),
                boost: mapping.boost,
                distinct_terms: scan.distinct,
                docs_with_value: docs_with_tokens(&searcher, mapping.field)?,
                top_terms: text_terms(scan.top),
            });
        }
        for (field, pointer) in &self.fields.keyword {
            let scan = scan_terms(&searcher, *field, limit)?;
            summary.keyword.push(KeywordSummary {
                pointer: pointer.clone(),
                distinct_terms: scan.distinct,
                docs_with_value: docs_with_tokens(&searcher, *field)?,
                top_values: text_terms(scan.top),
            });
        }
        for (field, pointer) in &self.fields.integer {
            let scan = scan_terms(&searcher, *field, limit)?;
            // The column's own min/max would include replaced records.
            let (min, max) = match scan.distinct {
                0 => (0, 0),
                _ => (integer_term(&scan.first)?, integer_term(&scan.last)?),
            };
            summary.integer.push(IntegerSummary {
                pointer: pointer.clone(),
                min,
                max,
                distinct_values: scan.distinct,
                docs_with_value: docs_with_column(&searcher, integer_field_name(pointer))?,
                top_values: scan
                    .top
                    .iter()
                    .map(|(term, docs)| Ok((integer_term(term)?, *docs)))
                    .collect::<Result<_>>()?,
            });
        }
        for (field, pointer) in &self.fields.datetime {
            let scan = scan_terms(&searcher, *field, limit)?;
            let (min, max) = match scan.distinct {
                0 => (0, 0),
                _ => (integer_term(&scan.first)?, integer_term(&scan.last)?),
            };
            summary.datetime.push(IntegerSummary {
                pointer: pointer.clone(),
                min,
                max,
                distinct_values: scan.distinct,
                docs_with_value: docs_with_column(&searcher, datetime_field_name(pointer))?,
                top_values: scan
                    .top
                    .iter()
                    .map(|(term, docs)| Ok((integer_term(term)?, *docs)))
                    .collect::<Result<_>>()?,
            });
        }
        for (field, pointer) in &self.fields.boolean {
            let docs = |value| -> Result<u64> {
                let term = Term::from_field_bool(*field, value);
                Ok(TermQuery::new(term, IndexRecordOption::Basic).count(&searcher)? as u64)
            };
            summary.boolean.push(BooleanSummary {
                pointer: pointer.clone(),
                true_docs: docs(true)?,
                false_docs: docs(false)?,
                docs_with_value: docs_with_column(&searcher, boolean_field_name(pointer))?,
            });
        }
        Ok(summary)
    }

    /// Original bytes of the record at a 1-based physical line of a live file. `None` for an
    /// unknown path, a line past the end, and lines without a record (blank or invalid).
    pub fn get_at(&self, path: &str, line: u64) -> Result<Option<Vec<u8>>> {
        let Some(entry) = self.manifest.entry_by_path(path) else {
            return Ok(None);
        };
        match self.locate(entry, line, 1)?.first() {
            Some((found, addr)) if *found == line => Ok(Some(self.record_bytes(*addr)?)),
            _ => Ok(None),
        }
    }

    /// The first `count` records (not lines) at or after the 1-based line `from_line`, in
    /// line order, with their payload and score 0. Empty for an unknown path; `count` is
    /// limited to [`MAX_RANGE_RECORDS`].
    pub fn records_in_range(&self, path: &str, from_line: u64, count: u64) -> Result<Vec<Hit>> {
        if count > MAX_RANGE_RECORDS {
            return Err(EngineError::Other(format!(
                "cannot read more than {MAX_RANGE_RECORDS} records at once (asked for {count})"
            )));
        }
        let Some(entry) = self.manifest.entry_by_path(path) else {
            return Ok(Vec::new());
        };
        self.locate(entry, from_line, count as usize)?
            .into_iter()
            .map(|(_, addr)| self.hit_at(entry, addr))
            .collect()
    }

    /// Like [`Snapshot::get`], with the position of the record. An ID that is malformed or
    /// belongs to another collection resolves to `None`.
    pub fn hit_by_id(&self, id: &str) -> Result<Option<Hit>> {
        let Ok(parts) = jld_core::id::decode(id) else {
            return Ok(None);
        };
        let Some(entry) = self.manifest.entry_by_path(&parts.path) else {
            return Ok(None);
        };
        if parts.collection != self.uuid || parts.generation != entry.generation {
            return Ok(None);
        }
        let exact =
            |term| -> Box<dyn Query> { Box::new(TermQuery::new(term, IndexRecordOption::Basic)) };
        let query = BooleanQuery::intersection(vec![
            exact(self.filegen_term(entry)),
            exact(Term::from_field_u64(self.fields.sys.off, parts.offset)),
        ]);
        let found = self.reader.searcher().search(&query, &DocSetCollector)?;
        found
            .into_iter()
            .next()
            .map(|addr| self.hit_at(entry, addr))
            .transpose()
    }

    /// Pagination cursor for the record at `path` and 1-based `line`: its position in the
    /// collection's stable `(file number, byte offset)` order. `None` when there is no
    /// record at that line.
    pub fn cursor_at(&self, path: &str, line: u64) -> Result<Option<Cursor>> {
        let Some(entry) = self.manifest.entry_by_path(path) else {
            return Ok(None);
        };
        Ok(self
            .locate(entry, line, 1)?
            .into_iter()
            .find(|(found, _)| *found == line)
            .map(|(_, addr)| Cursor {
                file_no: entry.file_no,
                offset: Self::column_value(&self.cols[addr.segment_ord as usize].off, addr),
            }))
    }

    /// Cursor for an existing record ID (malformed, foreign or stale IDs give `None`).
    pub fn cursor_for_id(&self, id: &str) -> Result<Option<Cursor>> {
        Ok(self.hit_by_id(id)?.map(|h| Cursor {
            file_no: self
                .manifest
                .entry_by_path(&h.path)
                .map(|e| e.file_no)
                .unwrap_or(0),
            offset: h.offset,
        }))
    }

    /// Live files whose path matches a glob, sorted by path. Same syntax as `include` in the
    /// schema: `*` and `?` stop at `/`, `**` does not.
    pub fn files_matching(&self, glob: &str) -> Result<Vec<&FileEntry>> {
        let matcher = globset::GlobBuilder::new(glob)
            .literal_separator(true)
            .build()
            .map_err(|e| EngineError::Other(format!("bad glob {glob:?}: {e}")))?
            .compile_matcher();
        Ok(self
            .manifest
            .files
            .iter()
            .filter(|f| matcher.is_match(&f.path))
            .collect())
    }

    /// `(hits, misses)` of the payload block cache; both stay 0 until a record is fetched.
    #[doc(hidden)]
    pub fn payload_cache_stats(&self) -> (u64, u64) {
        self.payload.cache.lock().unwrap().stats()
    }

    fn filegen_term(&self, entry: &FileEntry) -> Term {
        Term::from_field_text(
            self.fields.sys.filegen,
            &filegen_term_text(entry.file_no, entry.generation),
        )
    }

    /// `(line, address)` of the first `count` live records of a file at or after `from_line`.
    ///
    /// Scans the whole posting list: a file's records are in line order within a segment as
    /// written, but a merge may place the segments of two appends in either order.
    fn locate(
        &self,
        entry: &FileEntry,
        from_line: u64,
        count: usize,
    ) -> Result<Vec<(u64, DocAddress)>> {
        if count == 0 || from_line > entry.lines {
            return Ok(Vec::new());
        }
        let term = self.filegen_term(entry);
        let searcher = self.reader.searcher();
        // Max-heap: the root is the last line kept so far.
        let mut nearest: BinaryHeap<(u64, DocAddress)> = BinaryHeap::new();
        for (ord, segment) in searcher.segment_readers().iter().enumerate() {
            let inverted = segment.inverted_index(self.fields.sys.filegen)?;
            let Some(mut postings) = inverted.read_postings(&term, IndexRecordOption::Basic)?
            else {
                continue;
            };
            let lines = &self.cols[ord].ln;
            let mut doc = postings.doc();
            while doc != TERMINATED {
                let line = lines.first(doc).unwrap_or(0);
                if line >= from_line
                    && (nearest.len() < count || nearest.peek().is_some_and(|n| line < n.0))
                    && !segment.is_deleted(doc)
                {
                    if nearest.len() == count {
                        nearest.pop();
                    }
                    nearest.push((line, DocAddress::new(ord as u32, doc)));
                }
                doc = postings.advance();
            }
        }
        Ok(nearest.into_sorted_vec())
    }

    fn column_value(column: &Column<u64>, addr: DocAddress) -> u64 {
        column.first(addr.doc_id).unwrap_or(0)
    }

    fn record_bytes(&self, addr: DocAddress) -> Result<Vec<u8>> {
        let cols = &self.cols[addr.segment_ord as usize];
        Ok(self.payload.fetch(
            Self::column_value(&cols.pb, addr),
            Self::column_value(&cols.po, addr) as u32,
            Self::column_value(&cols.pl, addr) as u32,
        )?)
    }

    fn hit_at(&self, entry: &FileEntry, addr: DocAddress) -> Result<Hit> {
        let cols = &self.cols[addr.segment_ord as usize];
        let offset = Self::column_value(&cols.off, addr);
        Ok(Hit {
            id: jld_core::id::encode(self.uuid, &entry.path, entry.generation, offset),
            path: entry.path.clone(),
            line: Self::column_value(&cols.ln, addr),
            offset,
            score: 0.0,
            record: Some(self.record_bytes(addr)?),
        })
    }
}
