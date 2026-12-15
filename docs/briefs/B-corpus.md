# Brief: build `tools/corpus` — deterministic corpus generator + brute-force reference scanner

You are building the **benchmark corpus generator** and the **independent reference
evaluator** for JLD, a fast local JSONL search tool in Rust (a clone of qmd specialized for
JSON Lines). The crate is at `/home/joaquim/dojo/JLD/tools/corpus` (package `jld-corpus`,
already in the Cargo workspace with two empty bins `jld-gen` and `jld-ref`).

Read first:
- `/home/joaquim/dojo/qmd/JLD.SPEC.MD` — sections **§3 (Record and query semantics)**,
  **§5 (Correctness gates)** and **§6 (Performance gates)**. These define what the corpus
  must contain and what the reference evaluator must compute.
- `/home/joaquim/dojo/JLD/crates/jld-core/src/analyzer.rs`, `filter.rs`, `query.rs`,
  `record.rs` — the *semantics* you must reproduce independently (doc comments + tests).

## Why an independent implementation matters

`jld-ref` is the differential-testing oracle. It must **not** depend on `jld-core` —
re-implement the analyzer, `--where` grammar, JSON Pointer extraction and query parsing
yourself (they are small). A bug shared by both implementations is invisible; a bug in
only one shows up as a diff. Keep your implementation simple and obviously-correct
(`serde_json::Value` is fine); speed only matters enough that 10M records finish in
minutes, so use `rayon` across files and stream line by line — never load a file fully.

## Hard rules

- Work only inside `/home/joaquim/dojo/JLD/tools/corpus/` (sources + its `Cargo.toml`).
  Do not modify other crates, the workspace `Cargo.toml`, or `Cargo.lock` (beyond what
  cargo does automatically for your own crate's deps). Do not commit to git.
- Use `cargo` via `export PATH="$HOME/.cargo/bin:$PATH"`. Stable Rust 1.100, edition 2024.
- Available deps (already in the workspace): `serde`, `serde_json`, `clap` (derive),
  `rand` 0.10, `rayon`, `thiserror`, `anyhow`. Add others to this crate only if essential.
- Both binaries must build with `cargo build -p jld-corpus` and all tests pass with
  `cargo test -p jld-corpus`. Put reusable logic in `src/lib.rs` with unit tests; the
  bins are thin wrappers.

## Part 1 — `jld-gen` (deterministic corpus generator)

```
jld-gen --out DIR --records N --files F --seed 42 [--template logs] [--expected PATH]
        [--invalid-rate 0.0] [--json]
```

Defaults: `--records 10000000 --files 100 --seed 42`. Write files under `DIR` in nested
directories to exercise recursion, e.g. `DIR/logs/app-0001.jsonl` … and some under
`DIR/logs/2024/…`, `DIR/logs/2025/…` (deterministic function of the file index).
Records are distributed across files in contiguous blocks (file *i* gets records
`[i*N/F, (i+1)*N/F)`), so a file is a realistic append-only log. Average record size must
be ≈ 1 KiB (target 900–1200 bytes; pad with a `padding` field of random hex of the
needed length if necessary, but prefer realistic content).

Record template `logs` — every field must be deterministic from `(seed, record index i)`:

```json
{"ts":1735689600,"service":"api","status":504,"level":"error",
 "message":"Upstream timeout after 3 retries while calling payments-svc (req abc123)",
 "trace":"tr-000000000001","pod":"api-7f9c2",
 "attrs":{"region":"us-east-1","attempt":3,"latency_ms":1842,"labels":["retry","timeout"]}}
```

- `trace`: unique per record: `"tr-" + zero-padded base36 of i` (12 chars).
- `service`: skewed — `api` 30%, `web` 20%, `db` 12%, `auth` 10%, `payments` 8%,
  `search` 6%, `cache` 5%, `worker` 4%, `billing` 3%, `ml` 2%.
- `status`: `200` 70%, `404` 10%, `500` 8%, `502` 5%, `503` 4%, `504` 3%.
- `ts`: per file, starts at `1735689600 + file_index*1000` and increases by 0–2 s
  per record (monotonic within a file).
- `level`: `info` 60%, `warn` 20%, `error` 15%, `debug` 5%.
- `message`: pick from ≥12 repeated templates with slots (service name, a request id,
  a duration, a host) so that most messages share shape with different details.
- `attrs` nested object as above with varied values; `labels` is a 1–3 element array.
- Unicode: ~5% of records have a message containing accented Latin (`Ünïcödé façade`),
  ~3% CJK (`日本語 テスト`), ~1% emoji (`🚨 alert`), and some have `\n` or `\"` escapes.
- **Planted terms with exact, analytically known frequencies** (put the term inside the
  message; the same record may carry several):
  - `needle_rare`  : exactly 10 records total (i such that `i % (N/10) == 7`, clamp so the
                     count is exactly 10 even when N is not divisible).
  - `needle_thousandth` : 0.1% (`i % 1000 == 0`)
  - `needle_hundredth`  : 1%   (`i % 100 == 0`)
  - `needle_tenth`      : 10%  (`i % 10 == 0`)
  - `needle_phrase_alpha beta` : 1% (`i % 100 == 13`) — phrase "alpha beta" never appears otherwise
  - `needle_service_api` : `i % 100 == 0 && service == api` — use for AND queries
- **Invalid lines** (`--invalid-rate`, default 0): with that probability emit one of:
  a non-object line `[1,2]`, a truncated JSON line, an invalid UTF-8 line, a duplicate-key
  line, a blank line. These are for correctness fixtures only; keep 0 for benchmarks.
- Each line ends with `\n`. ~2% of lines (when `--crlf` flag is given) end with `\r\n`.

`--expected PATH` (default `DIR/expected.json`) writes a manifest that `jld` tests will
load. **Compute every count by counting while generating** (do not trust arithmetic), and
write:

```json
{
  "seed": 42, "records": 10000000, "files": 100, "bytes": 10737418240,
  "invalid_lines": 0, "blank_lines": 0,
  "planted": { "needle_rare": 10, "needle_thousandth": 10000, "needle_hundredth": 100000,
               "needle_tenth": 1000000, "needle_phrase": 100000 },
  "filters": {
    "/status>=500": 2000000,
    "/service=\"api\"": 3000000,
    "/status>=500 AND /service=\"api\"": 950000,
    "/status>=500 AND /service=\"api\" AND needle_tenth": 95000
  },
  "missing_terms": ["needle_absent", "zzz_not_there"],
  "trace_samples": ["tr-000000000001", "tr-000000000002"]
}
```

Fill `filters` with the exact count of records satisfying each predicate shown above
(you choose the exact set; include at least: `/status>=500`, `/service=\"api\"`,
`/trace=\"<a sample>\"`, a timestamp window covering 1% of records
`/ts>=A AND /ts<B`, and the three AND combinations with `needle_tenth` /
`needle_hundredth` / `needle_rare`). Use the `--where` grammar exactly as JLD spells it.

`--json` prints the expected manifest to stdout at the end.

Generator must be **byte-deterministic** for a given `(seed, N, F, template, flags)`:
use `rand` with `StdRng::seed_from_u64` and derive per-record randomness from the record
index (e.g., `StdRng::seed_from_u64(seed ^ index)`) so generation can be parallel across
files without changing output. Verify with a test that regenerating 2,000 records twice
gives identical bytes, and that `planned == recounted`.

Write files with `BufWriter`, flush and `sync_all` at the end. Print a one-line summary
to stderr (`wrote N records, F files, X bytes in T s`).

## Part 2 — `jld-ref` (brute-force reference scanner)

```
jld-ref scan --root DIR [--include '**/*.jsonl'] [--where EXPR]... [--query TEXT] [--k N]
             [--format count|ids|raw|jsonl|scores] [--files LIST] [--threads T] [--stats]
```

Semantics to reproduce (from the spec, independently):

1. **Files**: recursively discover regular files under `--root` matching the include
   globs (use the `globset` crate — add `globset = "0.4"` to this crate's deps; or implement
   `**/`, `*`, `?` matching yourself). Ignore symlinks. Sort by relative path.
2. **Framing**: split on `\n`; strip a trailing `\r`; blank lines are skipped but still
   count toward the 1-based line number. A line that is not a valid JSON object, has
   duplicate keys (check by walking the raw text with `serde_json`'s `Deserializer` into
   a `Value` is not enough — use a `serde_json::Map` key-preserving check: parse with
   `serde_json::from_str::<serde_json::Value>` and separately detect duplicates by a
   simple recursive scan of the raw text, or simply use `serde_json::Deserializer` with
   a custom visitor) is **skipped** and counted as invalid. Record the byte offset
   (zero-based) of each line's first byte.
3. **Fields**: JSON Pointer (`~1` → `/`, `~0` → `~`). Terminal arrays contribute scalar
   elements. Missing/null contribute nothing. `"500"` (string) is NOT the integer 500.
4. **Text analysis**: tokens = maximal runs of `char::is_alphanumeric()`, lowercased.
   Whitespace-separated query terms are ANDed across all text fields; a term with
   separators inside (like `multi-agent`) is a phrase of its tokens; `"…"` is a phrase
   requiring contiguous tokens within one string value. Text fields come from a
   `--schema FILE` (TOML: `text = [{path, boost}]`, `keyword = [...]`,
   `integer = [...]`, `boolean = [...]`); without `--schema`, all string leaves are one
   text field. A record is eligible iff every clause matches some text value and every
   `--where` filter has at least one matching value.
5. **Filters**: `/pointer=VALUE`, `<`, `<=`, `>`, `>=` on integers, `=` on strings
   (exact, case-sensitive) and booleans. `/pointer="json \"string\""`. JSON-quoted
   pointer `"/a>=b"=1` is allowed. Filters are ANDed.
6. **Output**:
   - `count` → one number.
   - `ids` → `relative/path:line` per line (JLD IDs are opaque; tests will map them).
   - `raw` → the original line bytes + `\n`.
   - `jsonl` → `{"path","line","offset","record"}` with the raw record embedded.
   - `scores` → `path:line<TAB>score` using **exhaustive BM25** with k1=1.2, b=0.75,
     `idf = ln(1 + (N - df + 0.5)/(df + 0.5))`, field-normalised TF, per-field boost,
     max over text fields per clause, summed over clauses. Field length = token count of
     the value(s). N = number of valid records across all files; df = records containing
     the term in that field. (Two passes over the corpus; fine for an oracle.)
     Sort by score desc, then path asc, then offset asc; cut to `--k`.
   - `--stats` additionally prints to stderr: files, records, invalid lines, elapsed,
     bytes read, and whether text/filters were evaluated.
   - Exit 0 even for zero results.

Add `jld-ref id MAP` later if needed — not now.

## Part 3 — Tests

- `src/lib.rs` unit tests for: your analyzer (shared cases with jld-core's tests),
  filter parsing (the cases in `jld-core/src/filter.rs`), pointer extraction, and
  framing with CRLF / blank / invalid lines.
- An integration test (`tests/corpus.rs`) that generates 3,000 records / 5 files to a
  temp dir, asserts byte-determinism, asserts `expected.json` planted counts equal a
  recount done with your own scanner, and checks a few filters' counts match.

## When you are done

Run `cargo build -p jld-corpus && cargo test -p jld-corpus` and reply with:
1. The test summary line.
2. Exact CLI usage of both binaries.
3. The list of `--where` predicates you wrote into `expected.json`.
4. Anything in the spec you found ambiguous and how you resolved it.
