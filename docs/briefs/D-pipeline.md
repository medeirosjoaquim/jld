# Brief D — Parallel record ingestion pipeline (engine, `writer.rs` + new `pipeline.rs`)

Work in the git worktree **`/home/joaquim/dojo/JLD-work/agent-d`** (branch `agent-d`).
`export PATH="$HOME/.cargo/bin:$PATH"` before any cargo command. Do not touch any other
worktree. When done, commit on the branch:
`git -c user.name=agent-d -c user.email=agent@local commit -am "Parallel ingestion pipeline"`.

## Why

JLD.SPEC.MD §4 "Update and recovery": *"Parse complete records in parallel with a
byte-bounded queue and assigned offsets. Preserve source coordinates regardless of worker
completion order. Start with a 64 MiB input queue and 256 MiB writer budget."*

Today `crates/jld-engine/src/writer.rs` indexes one line at a time on one thread
(`FileIndexer::index_from` → `drain` → `index_line`): frame → `Record::parse` (serde_json
visitor) → `extract` → oversized-term check → build `TantivyDocument` → `payload.push` →
`writer.add_document`. Tantivy already indexes on several threads, but parsing/analysis
is serial. Build throughput is 192 MiB/s on the reference corpus (24 cores); the
parse+extract+analyze stage is roughly 40 % of the hot path.

## Design (implement exactly this shape; names may vary)

Three stages, in **`crates/jld-engine/src/pipeline.rs`** (new module, `pub(crate)`):

1. **Reader thread** owns the file, the `LineFramer` and the digest `Sink` (moved out of
   `drain`). It feeds the sink the exact raw bytes of every committed line in file order
   (record bytes, then the stripped `CR` if any, then `LF` — reproduce the current logic
   in `drain` exactly, including `sink.skipped()` for oversized lines), counts
   `bytes_read`, and groups lines into **batches** (≈ 1 MiB of raw bytes or up to 2,000
   lines, whichever first; a single line may exceed that). Each line carries
   `(line_no: u64, offset: u64, end: u64, bytes: Vec<u8>, oversized: bool)`. Blank lines
   are not shipped (count them in the batch header). In append-only mode the final
   unterminated line stops the reader exactly as today (it is *not* a committed line and
   must not count in `lines`). Batches are sent with a sequence number on a bounded
   channel.
2. **Byte budget**: a `ByteBudget` (`Mutex<usize> + Condvar`, capacity 64 MiB) — the reader
   acquires the batch's byte size before sending (blocking when full) and workers release
   it after parsing. This bounds the input queue by bytes, not by batch count.
3. **Parse workers** (a fixed pool: `UpdateOptions.threads_parse`, default
   `min(available_parallelism, 8)`, overridable with `JLD_PARSE_THREADS`) receive batches,
   run the per-line validation/extraction/document building of today's `index_line` *except*
   the payload push and the system columns that depend on it, and send
   `(seq, ParsedBatch { pending: Vec<PendingDoc { line_no, offset, doc: TantivyDocument }>,
   errors: Vec<ErrorReport>, field_errors, record_errors, oversized_lines, blank_lines,
   lines, committed_bytes, last_end }>)` on a results channel. A parse error under
   `--strict` sets an abort flag (an `Arc<AtomicBool>`) and short-circuits.
4. **Committer** (the calling thread) receives results **out of order**, buffers them in a
   `BTreeMap<u64, ParsedBatch>`, and commits strictly in sequence order: for each pending
   doc, `payload.push(raw_bytes)` → add `__pb/__po/__pl/__off/__ln/__fg/__filegen` →
   `writer.add_document(doc)`. Per-file counters (`FileStats`) are updated in file order so
   the first-20 error reports stay in coordinate order and `committed_bytes`/`lines` are exact.

Because documents are added in file order, payload blocks keep grouping consecutive lines
and document ids keep following offsets within a segment (both relied upon elsewhere).

## Files you may change

- `crates/jld-engine/src/writer.rs` — only the ingestion part: `FileIndexer`, `index_from`,
  `drain`, `index_line`, `index_file`'s use of them, `FileStats`, and the `Sink` feeding.
  Do **not** change `Updater::run`, `plan()`, `try_append`/append verification, the
  commit protocol, `failpoint` calls, hashing helpers, or public types other than adding
  `threads_parse: usize` to `UpdateOptions` (with a `Default` of 0) — and add it in
  `writer.rs` where `UpdateOptions` lives.
- `crates/jld-engine/src/pipeline.rs` (new) and its `pub mod pipeline;` line in
  `crates/jld-engine/src/lib.rs` (that single line is the only edit you may make in `lib.rs`).
- `crates/jld-engine/tests/pipeline.rs` (new).
- Do not edit `payload.rs`, `reader.rs`, `manifest.rs`, `registry.rs`, `framing.rs`,
  `fields.rs`, any CLI file, or any existing test. Another agent is concurrently adding
  `compact.rs` and changing `lib.rs`/`payload.rs`/CLI on another branch; keep out of them.
- Do not run `cargo fmt --all` (it would reformat files others own); `rustfmt` your own
  files if you like.

## Invariants your tests must prove (`tests/pipeline.rs`)

1. **Determinism across worker schedules**: index the same directory with
   `JLD_PARSE_THREADS=1`, `=3` and `=8` (set the env var per run — the default is 0 = auto;
   make three collections). Compare the three snapshots: identical `count(&[])`, identical
   ordered `(path, line, offset, id, score)` for a text query with many ties and a
   filter-only query with `k = 5_000`, identical manifest file entries except
   `created_unix_ms`/`update_id`, identical `record_errors`/`field_errors`/`skipped_lines`.
   Use a fixture with CRLF, blank lines, an invalid line, an oversized line
   (`max_line_bytes` small), duplicate keys, nested arrays, a UTF-8 multibyte character
   split across chunk boundaries, and a final line without `LF`.
2. **Strict mode** aborts (Err(EngineError::Strict)) and leaves the previous snapshot
   intact, with no `.tmp` payload staging files left.
3. **Append-only resume** through the pipeline still works (partial tail → completion) and
   `status().pending_tail_bytes` is right; chunk digests still verify (`--verify` finds
   nothing to repair) — i.e. the sink feeding in the reader thread is byte-exact.
4. **Byte budget blocks**: with `JLD_PARSE_QUEUE_BYTES=1` MiB (add this env override, default
   64 MiB) indexing a 20 MiB file still succeeds (the reader must wait, never deadlock).
5. All existing tests stay green: `cargo test -p jld-engine` (includes `tests/workflow.rs`,
   14 end-to-end tests covering the spec's §5 fixtures — they are the regression net for
   the commit/append/verify paths).

## Performance check (report numbers, do not tune endlessly)

Build a 1M-record corpus with the generator and time `Collection::update` before/after:

```sh
cargo build --release -p jld-corpus --bins
./target/release/jld-gen --out /tmp/jld-d --records 1000000 --files 100 --seed 42
# schema: text=/message, keyword=/service,/trace,/level, integer=/ts,/status
cargo run --release -p jld-cli --example bench -- build --corpus /tmp/jld-d --schema /tmp/jld-d/logs.toml
```

(`bench` prints `build: … MiB/s`.) Expect a clear improvement over 141 MiB/s at this
size; if the pipeline is slower, profile before changing the design (likely suspects:
channel per-line overhead — hence batches; `Vec<u8>` per line — consider shipping
`Bytes`-like slices into the batch's single buffer, i.e. store one `Vec<u8>` of raw bytes
per batch plus `(offset_in_batch, len)` per line, so a batch is one allocation).

## When done

Reply with: test summary lines (`cargo test -p jld-engine`), the before/after build
MiB/s, peak RSS if you measured it, and anything in the spec you found ambiguous.
