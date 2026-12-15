# Brief H — qmd-parity CLI features: `collection metadata`, `get PATH:LINE`, `multi-get`

Work in the git worktree **`/home/joaquim/dojo/JLD-work/agent-h`** (branch `agent-h`).
`export PATH="$HOME/.cargo/bin:$PATH"` before any cargo command. Do not touch any other
worktree. When done, commit on the branch:
`git -c user.name=agent-h -c user.email=agent@local commit -am "collection metadata, get by path:line, multi-get"`.

Read first: `README.md` (what JLD is, output formats, exit codes), `crates/jld-cli/src/{main.rs,cmds.rs,output.rs}`,
`crates/jld-engine/src/reader.rs` (`Snapshot`, its `search`/`count`/`get`, the cached
`cols` per segment, `SegmentCols`), `crates/jld-engine/src/fields.rs` (field names,
`FieldMap`), `crates/jld-engine/src/manifest.rs` (`FileEntry`, `Manifest`), and qmd's
README section **"Metadata Discovery"** (`/home/joaquim/dojo/qmd/README.md`, search for
`jmd collection metadata`/`Metadata Discovery`) for the *feel* of the feature — qmd's
`collection metadata` is its most underrated command: it tells you which fields exist and
which values to filter on, straight from the index.

## 1. Engine: `crates/jld-engine/src/discovery.rs` (new module) + `pub mod discovery;` in `lib.rs`

All logic goes in this module; add `impl Snapshot { … }` blocks here (the `Snapshot`
fields you need — `manifest`, `fields`, `cols`, `reader`, `payload`, `uuid` — are
`pub(crate)`). You may add `pub mod discovery;` to `crates/jld-engine/src/lib.rs` and
re-export the new public types; **do not edit any other engine source file** (another
agent is changing `reader.rs`/`payload.rs`/`writer.rs` on another branch).

### `Snapshot::discover(&self) -> Result<FieldSummary>`

Pure index statistics — **never reads payloads or source files**:

```rust
pub struct FieldSummary { pub text: Vec<TextFieldSummary>, pub keyword: Vec<KeywordSummary>,
                           pub integer: Vec<IntegerSummary>, pub boolean: Vec<BooleanSummary>, pub records: u64 }
pub struct TextFieldSummary { pub pointer: String, pub boost: f32, pub distinct_terms: u64, pub docs_with_value: u64, pub top_terms: Vec<(String, u64)> }  // default schema: pointer "*"
pub struct KeywordSummary  { pub pointer: String, pub distinct_terms: u64, pub docs_with_value: u64, pub top_values: Vec<(String, u64)> }
pub struct IntegerSummary  { pub pointer: String, pub min: i64, pub max: i64, pub distinct_values: u64, pub docs_with_value: u64 }
pub struct BooleanSummary  { pub pointer: String, pub true_docs: u64, pub false_docs: u64 }
```

How (Tantivy 0.27): `searcher.segment_readers()[i].inverted_index(field)?.terms()` is a
`TermDictionary`; `terms().stream()` (or `.range()..into_stream()`) iterates
`(key_bytes, TermInfo)` — for text/keyword fields the key **is** the UTF-8 term, and
`TermInfo::doc_freq()` is its document frequency. Aggregate per term across segments into
a `HashMap<Vec<u8>, u64>`, then take the top `limit` by count (ties by term bytes).
`docs_with_value` for keyword/text fields = sum over terms of doc_freq is *not* right
(multi-valued); instead count documents that have at least one term — use
`ExistsQuery::new(field).count(&searcher)` (check the exact constructor in
`tantivy::query::exist_query`). Integer fields: min/max from the fast column
(`cols` has only system columns; open `segment.fast_fields().i64(name)?.min_value()/
.max_value()` — opening a column per call is ~25–400 µs, fine for a maintenance command),
distinct values by streaming the i64 term dictionary (`num_terms`-like: count keys).
Boolean: `TermQuery(Term::from_field_bool(field, true), Basic).count(&searcher)`.
Doc frequencies include deleted documents until compaction — document that in the CLI help
("counts are exact for live documents; terms of replaced records are purged by `jld compact`").

Make `limit` a parameter (`discover(limit: usize)`, default 10, max 1000).

### `Snapshot::get_at(&self, path: &str, line: u64) -> Result<Option<Vec<u8>>>`

Record at a 1-based physical line of a live file (blank/invalid lines have no record →
`None`; unknown path → `None`; `line` beyond the file → `None`). Resolve through the
manifest (`entry_by_path`), then the `__filegen` postings of each segment
(`segment.inverted_index(sys.filegen)?.read_postings(&Term::from_field_text(sys.filegen, &filegen_term_text(file_no, generation)), IndexRecordOption::Basic)`)
and the cached `__ln` column (`cols[seg].ln.first(doc)`), skipping deleted docs
(`SegmentReader::alive_bitset()` / `is_alive`). Records of one file appear in line order
within a segment, so a binary search over the posting list is possible; a linear scan is
acceptable. Then fetch the payload with the cached `__pb/__po/__pl` columns and `self.payload.fetch`.
Decoding never opens the source file.

### `Snapshot::records_in_range(&self, path: &str, from_line: u64, count: u64) -> Result<Vec<Hit>>`

`from_line` 1-based inclusive, at most `count` records (not lines) in line order, same
resolution as `get_at`; returns `Hit`s (`payload` = `Record` mode) so the CLI can reuse
its formatters. Cap `count` at 1000 (bigger → `EngineError::Other`, mapped to exit 2 by
the CLI before calling).

Tests: `crates/jld-engine/tests/discovery.rs` — keyword top values and counts against a
fixture with skewed values; integer min/max; boolean counts; text distinct terms for the
default schema; `get_at` for first/last line, a blank line, an invalid line (skipped at
ingest → `None`), a replaced file (old line → new content), a vanished path;
`records_in_range` ordering and the `count` cap; discovery never touches the payload store
(assert `self.payload.cache.lock().stats()` misses stay 0, or add a counter accessor in
discovery.rs via `pub(crate)` — do not edit `payload.rs`).

## 2. CLI

```
jld collection metadata NAME [--limit N] [--json]
jld get -c NAME (ID | PATH:LINE) [--raw]            # PATH:LINE prints the original line + LF, same as an ID
jld multi-get -c NAME SPEC[,SPEC...] [--raw | --jsonl] [--lines N] [--max-bytes N]
```

- `metadata` output, in the spirit of qmd's drill-down (one block per field, keyword
  fields first by coverage):
  ```
  records 10,000,000 in 100 files

  /service  keyword  10,000,000 records  10 distinct
    api        3,000,341
    web        2,000,112
    …
  /status  integer  10,000,000 records  5 distinct  min 200  max 504
    200 (6,999,…)  404 (…)  500 (…)
  /ok  boolean  10,000,000 records
    true 1,234   false 8,766
  /message  text (boost 2.0)  9,999,120 records  1,203,442 distinct terms
    timeout (81,203) upstream (12,003) …
  ```
  `--json` prints the `FieldSummary`. Values print bare unless they could be misread
  (`"42"`, `""`, `a, b`) → JSON-quoted like qmd does.
- `get`: if the argument matches an ID (starts with the `1.` prefix — check
  `jld_core::id::decode` succeeding) treat it as an ID; otherwise `PATH:LINE`. Both exit 3
  when not found. Print the same way as `get ID`.
- `multi-get SPEC` (comma-separated, or repeatable): each is an ID, `PATH:LINE`, or
  `PATH:FROM:COUNT` (1-based, `COUNT` defaults to `--lines`, default 10, max 1000). A glob
  (`*`/`?`) in `PATH` expands to every live manifest path matching it, each as `PATH:1:lines`,
  sorted. `--max-bytes` skips files whose committed size exceeds it (qmd default 64 KiB —
  use 10 MiB here, JSONL files are large) and warns on stderr. Output: default one line
  per record `path:line<TAB>preview` (reuse the search preview), `--raw` the record + LF,
  `--jsonl` the same envelope as search with `score` omitted (or `null`) and
  `"score": null` for consistency — pick one and document it). Exit 0 even if some specs
  resolve to nothing; print `not found: SPEC` to stderr for each.
- Keep every existing behaviour and test green; add tests to `crates/jld-cli/tests/cli.rs`
  or a new `tests/metadata.rs`: metadata for a fixture with skewed keywords/ints/bools,
  `get path:line` for a valid and an invalid line, `multi-get` with an ID, `path:line`,
  `path:from:count` and a glob, `--max-bytes` skipping a large file.

## Rules

- Files: `crates/jld-engine/src/discovery.rs` (new), `crates/jld-engine/src/lib.rs`
  (only `pub mod discovery;` + re-exports), `crates/jld-engine/tests/discovery.rs`,
  `crates/jld-cli/src/{main.rs,cmds.rs,output.rs}` and CLI tests. Nothing else.
- Do not run `cargo fmt --all`; `rustfmt` only your own files.
- `cargo test -p jld-engine`, `cargo test -p jld-cli`, and
  `cargo clippy -p jld-engine -p jld-cli --all-targets -- -D warnings` must pass.

## When done

Reply with: test summary lines, the three help texts, one sample `metadata` output block,
and anything ambiguous you resolved.
