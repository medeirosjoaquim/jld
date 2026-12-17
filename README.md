# JLD — JSON Lines Dex

> **The index at the back of your logs.** Index once, search in milliseconds.

`JLD` — *JSON Lines Dex* — builds one index for a directory of `.jsonl` / `.ndjson`
files, then answers searches as lookups instead of scans: ranked text, exact phrases,
exclusions and typed filters (`/status>=500`, `/service="api"`) over millions of log
lines, events or conversation turns, offline, with no daemon. Where a scan re-reads
every byte every time, JLD reads each file once — a query that takes a JSON-aware
scanner 3 seconds or ripgrep 140 ms takes JLD **5 ms**.

One physical line is one independently retrievable record, with a stable ID. JLD is a
Rust clone of [qmd](https://github.com/tobi/qmd) specialised for the JSONL workload
described in [`JLD.SPEC.MD`](../qmd/JLD.SPEC.MD): new records keep arriving between
searches.

## Recover a past fix, decision or failure

The same engine, pointed at your coding-agent sessions. Run `jld recall` from a project
directory; it finds the session sources of that project (Claude Code, pi), asks once before
reading anything, indexes **only visible messages, tool names and outcomes** — never tool
inputs or outputs, images or hidden reasoning — and answers in milliseconds, grouped by
session, with the exchange around each match one command away.

```sh
$ cd ~/work/shop
$ jld recall "migration lock"                 # first run: shows what it found and asks to index
Project   shop (~/work/shop)
4 matching sessions · checked just now
Note      1 malformed line(s) were skipped
1  Dec 10 09:36 · pi · 3 matches · sessions/2026-12-10T09-30-00-000Z_s3.jsonl:6
   Assistant  Migration completed in 4 minutes with the chunked backfill and no lock timeout. I'll make --chunk-size the default.
   Nearby     Tool bash → ok
   Nearby     You Great, ship it.
   Open       jld context @34f274
2  Dec 11 14:00 · pi · 2 matches · sessions/2026-12-11T14-00-00-000Z_s5.jsonl:2
   You        Also check the billing migration lock settings.
   Open       jld context @4d1642
3  Dec  5 22:00 · claude-code · 2 matches · claude-code/s4.jsonl:2
   You        The migration lock timed out last night on the shop database. Can you fix it?
   Nearby     Tool Bash → error
   Open       jld context @a55149
4  Dec  3 09:01 · pi · 5 matches · sessions/2026-12-03T09-00-00-000Z_s1.jsonl:4
   Assistant  I'll run the migration in smaller chunks so no batch holds the lock for the whole run.
   Nearby     Assistant Running bin/migrate --all now.
   Nearby     Tool bash → error
   Nearby     You Run the December migration for the shop database.
   Open       jld context @bceae5

$ jld context @34f274                            # who said what, in order, around the hit
Project   shop (~/work/shop)
Record    pi · line 6 · session s3
File      sessions/2026-12-10T09-30-00-000Z_s3.jsonl
Snapshot  1 · reference is current · sources not checked (last snapshot)
Session   s3 · 7 of 7 events · parent links recorded
Window    before: parent links · after: parent links
      4  Dec 10 09:32 UTC Assistant      I'll run the migration in smaller chunks so no batch holds the lock for the whole run.
              4                tool call → call
      5  Dec 10 09:36 UTC Tool bash →    ✓ ok
>     6  Dec 10 09:36 UTC Assistant      Migration completed in 4 minutes with the chunked backfill and no lock timeout. I'll make --chunk-size the default.
      7  Dec 10 09:37 UTC You            Great, ship it.
Reference @34f274
Expand    jld context @34f274 --before 4 --after 4

$ jld recall 'migration -rollback' --role user --since 30d   # narrow: phrases, exclusions, role, time …
$ jld recall --tool bash --failed --since 7d                 # … tool, failures
$ jld project show                                           # coverage, exclusions, disk, freshness
$ jld project forget                                         # revoke and delete every local copy
```

Short `@…` commands resolve against the approved project and its current snapshot; ambiguous,
stale or forgotten IDs are rejected with an actionable message and never opened as another
turn. Full `jldref1.…` references stay available in `--json` and remain valid across snapshots.

Every recall checks the sources first, so a turn appended a moment ago is already there
(`--last-snapshot` skips the check for slow or offline sources and says so). Scope is strict:
only records whose working directory is inside the project are indexed — another project with
the same directory name, a symlink to a file outside the sources, or a sub-agent thread never
leaks in, not even through `context`. Nothing is sent anywhere; there is no daemon, account or
model. Try it without touching your own history: `jld demo`.

See the [documentation](docs/DOCUMENTATION.md#session-recall-productspec-p0) for the commands,
the guarantees and how the staging layer works.

## Move a session between agents

Point the converter at a directory of LLM sessions and at a destination directory. It
**infers the schema of each directory from the sessions already in it** — Claude Code, pi,
Codex, or a generic JSONL session schema — finds the session you want in the source, adapts
the conversation to the destination schema and copies it into the destination layout:

```sh
$ jld convert --source ~/.claude/projects --dest ~/.pi/agent/sessions "migration lock"
Source    claude-code · Migration lock · 093f3a4c-1b51-4502-a734-1fde938e3646
          ~/.claude/projects/-home-you-work-shop/093f3a4c-….jsonl
Project   /home/you/work/shop
Schema    source claude-code (inferred, 32 files sampled / 1200 records; layout <project-slug>/<session-id>.jsonl; content blocks; timestamps iso8601)
          target pi (inferred, 32 files sampled / 900 records; layout <project-slug>/<timestamp>_<session-id>.jsonl; content blocks; timestamps mixed; version 3)
Format    pi 3 · sampled 32 local sessions / 900 entries · 755 entries checked, valid
Round-trip 50 user messages · 151 assistant messages · 275 tool calls · 275 tool results
Converted 50 user messages · 151 assistant messages · 275 tool calls · 275 tool results · 22 images
Skipped   264 reasonings · 2108 bookkeeping records
Wrote     ~/.pi/agent/sessions/--home-you-work-shop--/2026-12-08T13-58-39-535Z_1058….jsonl
Resume    pi --session ~/.pi/agent/sessions/--home-you-work-shop--/….jsonl
```

**How it decides.** The source directory is sampled (bounded reads, no network) for its format
markers, message/content shape, timestamp style, version and filename/project-folder layout. The
destination directory is inspected the same way; new files follow its observed naming and
`cwd` slug conventions (including `~/.claude/projects/<slug>/<id>.jsonl`, pi's
`<slug>/<timestamp>_<id>.jsonl`, Codex's `YYYY/MM/DD/rollout-….jsonl`, or an inferred generic
layout). Pointing at a tool's top directory (`~/.claude`, `~/.pi/agent`, `~/.codex`) also works:
the converter descends into `projects/` or `sessions/`. An empty destination needs an explicit
target format (`--to claude-code|pi|codex`).

Supported known formats are **Claude Code ↔ pi ↔ Codex**, plus an **inferred generic JSONL
schema** for other directories: it learns role/kind paths, content and text/tool/image block
shapes, record ids and parent links, timestamps, `cwd`, model/provider and header fields from
the sampled records, clones the destination's record templates, fills in the conversation and
then re-reads the generated lines with the same inferred schema to verify the round-trip before
writing. Unknown formats without recognizable user/assistant roles and content fields are
rejected with a clear error rather than guessed.

```sh
$ jld convert --source ~/.claude/projects --dest ~/.pi/agent/sessions --list "migration"
$ jld convert --source ~/.claude/projects --dest ~/.pi/agent/sessions "migration" --dry-run
$ jld convert --from-dir SRC --to-dir DST "migration" --stdout | head   # JSONL on stdout
$ jld convert --source SRC --dest DST "migration" --json                # versioned report
$ jld convert --source SRC --to pi --dest DEST "migration"              # explicit format override
```

`--source`/`--from-dir` and `--dest`/`--to-dir` are the directory options; `--from`/`--to`
force a known format, `--project DIR` filters by working directory, `--latest` picks the newest
match, `--session-id UUID` sets the new id, `--out DIR` is a legacy alias for `--dest` (defaults
to Claude Code), `--force` replaces an existing target, `--dry-run` validates without writing,
`--stdout` prints JSONL and `--json` prints the report with both inferred schemas, checks and
skipped counts. With no directories it keeps the Codex → Claude Code defaults.

Conversion preserves visible messages, tool calls/results, data-URL images, timestamps, model
and `cwd`; common Claude Code ↔ pi tool names/arguments are mapped (`Bash`↔`bash`, `Read`↔`read`,
`Edit`↔`edit`, `Write`↔`write`). Hidden/encrypted reasoning, developer/system instructions,
injected wrappers and bookkeeping are skipped and counted. Tool calls without a recorded result
get a placeholder result so the session stays resumable; target files are written atomically
with mode `0600`, never overwrite without `--force`, and sources are never modified. `--json`
reports source/target schema summaries, format check, round-trip counts and skipped records.
More: [docs](docs/DOCUMENTATION.md#session-conversion-schema-driven-directory-adaptation).

## Terminal app: `tui/`

A keyboard-first session picker and read-only conversation inspector built on
[`vercel-labs/tui`](https://github.com/vercel-labs/tui):

```sh
cargo build --release -p jld-cli
cd tui && npm ci && npm run build
./jld-tui
```

Type a fragment immediately — `migration lock`, for example — then press `Enter` to open
**Inspect** at the matching turn and read the surrounding exchange. `Esc` returns to the same
selection and scroll position; an empty query plus `Esc` quits (or `Ctrl+C` anywhere). No
permanent sidebar: the list shows titles first, metadata second (local time · agent · directory
basename · visible message count when known), date-grouped on empty search, with search,
match-aware summary and a fitted footer below. At 120+ columns a conversation pane sits beside
the list (46/54, minimum 48 columns for the list); 80–119 columns stack the list and summary;
narrower terminals collapse metadata and hide the summary; tiny terminals show a resize hint.

`Tab` toggles the `Here` directory filter (sessions whose normalized working directory matches the startup directory, across selected sources; independent of the source selection), `F4` opens
the Sources drawer (names, directories, counts), `F2` adds a source and `F3` removes one after
confirmation (files are never touched). `Ctrl+G` opens a copy-to-another-agent confirmation
showing session, target and destination before writing; `Ctrl+R` renames, `Ctrl+O` edits the raw
transcript, `Ctrl+T` sets the custom destination, `Ctrl+Y` copies the path, `Ctrl+L` refreshes
and `F1` opens scrollable contextual help. Single-letter actions and plain `q` quit are retired;
`Ctrl+M` is not migrate. The full-screen/key contract, responsive rules, privacy boundary and
demo sequence are in [`tui/README.md`](tui/README.md).

The app browses only **configured source catalogs** (`<all sessions>` means those directories)
through the cached `jld convert --source DIR --list --json --with-search-text` scan
(`~/.cache/jld-tui/catalog.json`); it is separate from project-approved `jld recall`. Dates and
recency prefer recorded conversation activity over file modification time (falling back when
needed), changed queries select the first result, and failed background refreshes keep cached
results usable with a persistent `Stale: source: error (Ctrl+L retry)` warning until recovery or
removal. The reader streams only the selected file asynchronously in bounded match-aware windows
and never shows hidden reasoning, system/developer text, raw tool arguments/results, images or
attachments; large transcripts label partial coverage in both summary and Inspect. Catalog and
destination settings persist in `~/.config/jld-tui/sources.json`. The same catalog and actions
are available to agents over MCP stdio with the standalone `jld-mcp` binary
(own top-level `mcp/` package, separate from `tui/`; tools, five task prompts such as `find-session` and
`recall-context`, and `jld://sources`, `jld://catalog` and `jld://session/…/visible`
resources; `initialize`, `tools/list`,
`tools/call`, cancellation): read-only search/inspect/path/source listing plus explicit
format-aware rename, confirmed migration, source management, destination, refresh and raw
transcript escape hatches, sharing the same scopes, reader bounds and config. See
[`mcp/README.md`](mcp/README.md) and [`tui/README.md`](tui/README.md)
and the [before/after captures](bench-results/tui-picker-captures.md).

## Results — JLD.SPEC.MD §6 gates

Also measured on a real corpus — 105 coding-agent sessions, 277 MB, 22k records:
indexed in **0.6 s**, every question below answered in **1.7–2.3 ms** in a fresh
process, 33–55× faster than a schema-aware streaming scan and 10–13× faster than
ripgrep — which cannot express most of the questions ([details](bench-results/real-sessions.md),
[cookbook recipe](docs/COOKBOOK.md#13-your-own-agent-sessions)).

10,000,000 records · 9.5 GiB · 100 files · seed 42 · release build · NVMe (ext4) ·
Intel Core Ultra 9 275HX, 24 threads, 60 GiB RAM · Linux 7.0 · Rust 1.100.1

| Operation | Target | Measured |
| --- | --- | --- |
| Warm library, unique keyword lookup, ids only | p95 ≤ 2 ms | **0.006 ms** |
| Warm library, term matching 0.1 % of records, K=10, ids only | p95 ≤ 10 ms | **0.20 ms** |
| Warm library, 10 % term AND 1 % service AND 1 % time window, K=10, jsonl | p95 ≤ 25 ms | **4.1 ms** |
| Fresh CLI process, mixed query through last output byte | p95 ≤ 50 ms | **16.2 ms** |
| First build including durable commit | ≥ 75 MiB/s, RSS ≤ 1 GiB | **269 MiB/s** (35.5 s), **867 MiB** |
| No-change update on 100 trusted files | zero source bytes read | **0 bytes**, 10 ms |
| Append 100 MiB to one large file | ≤ 102 MiB read, ≤ 3 s | **98.7 MiB, 0.64 s** |
| ID-only query or count | zero payload blocks fetched | **0 blocks** (`--explain`) |
| `get` by id (random, warm) | — | 0.035 ms p50 / 0.06 ms p95 |

Scale check — **30M records / 28.6 GiB**: 173 MiB/s at 967 MiB peak (memory stays bounded;
merge groups are capped in bytes as well as in documents).

More classes ([`bench-results/`](bench-results/README.md)): **file-count sensitivity**
(1 / 100 / 10,000 files: build 162–246 MiB/s, keyword p95 0.003–0.014 ms, mixed query
3.7–7.3 ms) · **cold cache** (after `POSIX_FADV_DONTNEED`, fresh process: keyword lookup
p50 26 ms) · **8 concurrent readers during an update** (38,729 consistency checks, 0
errors, mixed query p95 5.6 ms) · **large payloads** (8 KiB records: build ~400 MiB/s,
K=10 `--jsonl` p95 0.06 ms) · **payload block size** (64 KiB → 0.028 ms vs 4 MiB →
0.89 ms per random `get`; 64 KiB is the default: 2.3× faster `get` than 256 KiB for 6 %
build time and 1.6 % size).

**Baseline comparison** (same corpus, warm, median of 5, counts verified equal):

| Case | JLD | streaming parser (`jld-ref`) | `rg -F` | break-even vs ref / rg |
| --- | ---: | ---: | ---: | --- |
| count of a 0.1 % term | 4.9 ms | 3,046 ms | 140 ms | 17 / 378 queries |
| count of a 10 % term | 17.7 ms | 2,637 ms | 145 ms | 20 / 401 queries |
| typed filter count `/status>=500` | 9.8 ms | 2,117 ms | 149 ms* | 25 / 368 queries |
| ranked top-10 for a 0.1 % term | 5.0 ms | 4,861 ms | — | 11 / — |

\*`rg` cannot express typed predicates; its number is a substring regex. Build cost:
35.5 s and 5.4 GiB of index. Exact figures: `bench-results/comparison-10m.md`.

## License

JLD is **source-available under the [PolyForm Noncommercial License 1.0.0](LICENSE)**.
You may use, study, change and share it for any noncommercial purpose — personal
projects, research, education, nonprofits and government are all fine — and you may
distribute it to others for their noncommercial use. **Commercial use requires a
separate license from the author**; see `LICENSE` for the exact terms. The licenses
of its dependencies are unaffected (permissive; `cargo deny check licenses` passes).

## Installing

**For AI agents:** [`llms.txt`](llms.txt) is a one-read brief of the CLI, schema, query
and filter grammar; [`llms-full.txt`](llms-full.txt) appends this README, the Cookbook and
the CHANGELOG for a single-pass deep dive (regenerate with `scripts/llms-full.sh`).

Download the archive for your platform and `SHA256SUMS` from the
[GitHub releases](https://github.com/medeirosjoaquim/jld/releases) page when available.
From the download directory, run `shasum -a 256 --check --ignore-missing SHA256SUMS`
and check that your archive reports `OK`. Extract it and place `jld` on your `PATH`.

From a checkout, use `cargo install --locked --path crates/jld-cli` with stable
Rust and a C compiler, or run `nix build` and use `./result/bin/jld`.

See the [changelog](CHANGELOG.md) for release history.

## Releasing

Replace the repository placeholder in this file and the workspace manifest.
Move the release notes from Unreleased to a dated heading such as
`## [0.1.0] - YYYY-MM-DD` and leave a fresh Unreleased section above it.
Run the Release workflow on a branch to test packaging, dependency policy and
crates.io dry runs. Pushing a matching tag such as `v0.1.0` publishes the
GitHub release with archives, checksums and the matching notes.

Crates.io publication is a manual, commented-out job. The workspace dependencies
carry version requirements, but a dry run of `jld-engine` or `jld-cli` can only succeed
once `jld-core` 0.1.0 exists on crates.io: publish in order from `jld-core` to
`jld-engine` to `jld-cli`.

## Quick start

More worked examples — schemas, every filter operator, append-only logs, storage
tuning, jq pipelines for agents, troubleshooting — in the **[Cookbook](docs/COOKBOOK.md)**.

```sh
cargo build --release            # binary at target/release/jld
export PATH="$PWD/target/release:$PATH"

cat > logs.toml <<'EOF'
include = ["**/*.jsonl", "**/*.ndjson"]
mode = "mutable"                           # or "append-only"
text = [{ path = "/message", boost = 2.0 }]
keyword = ["/service", "/trace"]
integer = ["/ts", "/status"]
datetime = []                 # ISO-8601 or epoch-ms timestamps, range-filterable
boolean = []
# storage knobs (optional; not part of the schema fingerprint):
# payload_codec = "lz4"        # or "zstd": ~3-4x compression at ~0.2 ms per block
# payload_block_bytes = 65536   # 16 KiB .. 64 MiB; smaller = faster random gets
EOF

jld collection add logs ./logs --schema logs.toml
jld update -c logs
jld search -c logs 'timeout' --where '/service="api"' --where '/status>=500' --jsonl
jld search -c logs --where '/trace="a-42"' --raw
jld search -c logs '"upstream timeout" -recovered' --ids -k 10
jld count -c logs --where '/status>=500'
jld status -c logs
jld collection metadata logs                 # fields, types, top values → write filters
jld update -c logs --verify
jld compact -c logs
jld rebuild -c logs --schema logs.toml
jld get -c logs "$ID"                         # or: jld get -c logs app.jsonl:42
jld multi-get -c logs 'app.jsonl:1:100' '2024/*.jsonl:7' --raw
```

Exit codes: `0` success (including empty results) · `2` usage/schema · `3` index
unavailable or unknown ID · `4` I/O, corruption, failed ingestion · `5` update succeeded
but invalid lines were skipped.

**Query syntax** — whitespace-separated terms are ANDed across every text field; `"a b"`
is an exact phrase; a term containing separators (`multi-agent`, `2026.4.10`) matches as
the phrase its parts form; `-term` and `-"a b"` *exclude* (AND NOT, as in qmd) and a query
made only of exclusions is a usage error. Tokenisation is lowercased Unicode-alphanumeric,
no stemming, no stop words. `--where` filters: `/pointer=VALUE`, `<`, `<=`, `>`, `>=` on
integers, `=` on keywords and booleans, with JSON-quoted pointers (`"/a>=b"=5`) and
JSON-quoted string values. A `*` token in a pointer matches every element of an array
or object (`/message/content/*/text` — the shape of LLM transcripts), `datetime`
fields accept ISO-8601 strings or epoch integers and filter with either
(`/timestamp>=2026-12-14`), and filter-only searches accept `--after PATH:LINE` to
page past the 1,000-result limit.

Data lives under `$XDG_CACHE_HOME/jld/<uuid>/` (fallback `~/.cache/jld`), collection
definitions under `$XDG_CONFIG_HOME/jld/` (fallback `~/.config/jld`). Both are created
owner-only. With no `--schema`, every string leaf of every record is indexed into one
shared text field (no typed filters); typed filters require declarations.

## What JLD takes from qmd

| qmd feature | In JLD |
| --- | --- |
| `collection add/list/remove/rename/show` with a per-collection root and include mask | ✅ `jld collection …` (mask = `include` globs in the schema) |
| `search` is pure BM25 with **no LLM, no daemon, no network** | ✅ model-free keyword path only |
| FTS5 with field weights (path 1.5 / title 4 / body 1) | ✅ per-field `boost`; max over fields per clause, summed over clauses |
| Unscoped queries LIMIT inside FTS; **scoped queries keep the full match set** so stronger out-of-scope hits never crowd out in-scope ones (#922) | ✅ filters are non-scoring constraints applied *before* the bounded top-K heap — 10,000 stronger matches failing a filter cannot hide the one weak hit that passes |
| Separate typed indexes for string / number / boolean metadata; never coerce `"500"` to `500` | ✅ `keyword`, `integer`, `boolean` declarations; type mismatches are counted field errors, never coerced |
| Collection scan skips trusted unchanged files by (size, mtime); hash comparison avoids redundant updates | ✅ plus: coarse or racy timestamps are *not* trusted (file is hashed in the same pass as indexing), `--verify` re-hashes everything, append-only mode resumes from a byte checkpoint with per-chunk digests |
| Stable short docids (`#abc123`) for `get` | ✅ reversible URL-safe IDs (collection uuid, path, generation, offset); appends keep IDs, replacement invalidates them |
| `--format json/csv/md/xml/files` agent-friendly output | ✅ `--ids`, `--raw` (original bytes), `--jsonl` (envelope with the raw object spliced in verbatim), `--explain` timings |
| Query terms with separators (`multi-agent`, `2026.4.10`, `src/lib/i18n.ts`) match as the phrase they form | ✅ same analyzer at index and query time; `"…"` is an exact phrase and never bridges two values |
| `-term` negation | ✅ AND-NOT semantics, verified against the reference oracle for terms and phrases |
| Wildcard JSON Pointers for array-of-parts content (`/content/*/text`) | ✅ in schemas and filters, verified against the reference oracle |
| `collection metadata`: discover fields, types and values to filter on | ✅ `jld collection metadata NAME [--limit N] [--json]` from index statistics only |
| `get` by path/line and `multi-get` by glob | ✅ `jld get PATH:LINE`, `jld multi-get ID\|PATH:LINE\|PATH:FROM:COUNT\|GLOB` |
| `status` / `cleanup` | ✅ `status` (snapshot, schema fingerprint, files, live records, skipped lines, pending tails, segments, deleted fraction, dead payload bytes, disk) and `compact` |
| LLM query expansion, embeddings, reranking, MCP server, context tree, chunking | ❌ out of scope for v1 by the spec |

## Architecture

```
crates/jld-core     pure logic: schema (TOML), Unicode analyzer, JSONL record validation
                    (duplicate keys, depth 128, UTF-8) + JSON Pointer extraction, IDs,
                    --where parser, query parser, exit-code vocabulary
crates/jld-engine   Tantivy 0.27 storage engine: framing, parallel ingestion pipeline,
                    payload blocks, manifests, updater (mutable + append-only + verify),
                    compaction, snapshot reader, XDG registry
crates/jld-sessions format presets (Claude Code, pi) → one normalized, visible-text-only event model
crates/jld-recall   the session product layer: approved projects and sources, crash-safe staging,
                    refresh with disk budget, recall grouped by session, context, references
crates/jld-convert  schema-driven session conversion between directories (Claude Code, pi,
                    Codex, inferred JSONL): infer source/target schema + layout, adapt, check, copy
crates/jld-cli      the `jld` binary (clap): commands, output formats, exit codes
tools/corpus        jld-gen (deterministic §6 corpus, seed 42, planted terms with known
                    frequencies) and jld-ref (independent brute-force reference scanner)
```

**Storage layout** — `$XDG_CACHE_HOME/jld/<uuid>/CURRENT → g-<n>/{schema.toml, index/,
manifests/, payload/}`. Each generation is self-contained, so a schema change builds a
sibling generation and switches `CURRENT` with one atomic rename.

* **Text**: one Tantivy field per declared pointer with positions (phrases), fieldnorms and
  the shared `jld` tokenizer (Unicode alphanumeric runs, lowercased, no stemming/stop words).
  Tantivy inserts a position gap between values of one field, so a phrase cannot bridge values.
* **Exact values**: untokenized keyword terms, boolean terms, indexed i64 fields for ranges
  (the planner picks term-dictionary enumeration for ≤ 64 distinct values in range, a
  fast-field column scan otherwise — reported by `--explain`).
* **Identity**: `__filegen` term (`file_no:generation`) for point lookups and whole-file
  replacement deletes; `__off` indexed for O(1) `get`; file number, generation, offset,
  line and payload location are u64 columns opened once per snapshot.
* **Payload**: the original line bytes stored once in compressed blocks — LZ4 by default
  (fastest random lookup) or zstd as a schema option; 64 KiB blocks by default (measured
  2× faster `get` than 256 KiB for +1.6 % size), tunable with `payload_block_bytes`. The
  manifest records each file's codec, so files written under different settings mix. Only
  blocks containing winners are decompressed, behind a 16 MiB LRU; `--ids` and `count`
  never touch the payload store. Each payload file is published through a
  `p-<id>.current` pointer so `compact` can rewrite it (dropping dead blocks, keeping
  block ids) atomically.
* **Manifest**: immutable JSON per snapshot (file table, identities, digests, checkpoints,
  error counters, schema/analyzer versions), written and fsynced *before* the engine
  commit; the commit payload names it by `update_id:digest`, so a reader always pairs a
  commit with its own manifest.

**Query execution** — open a memory-mapped reader pinned to one commit (the reader's
document count is checked against the manifest; a mismatch retries) → compile filters to
non-scoring constraints (`BoostQuery(…, 0.0)` contributes zero score) and `-term`
exclusions to forward-only doc-set intersections evaluated in the collector (Tantivy's
phrase scorer cannot serve as a `MustNot` clause) → per-segment bounded heap keyed by
`(score desc, file_no asc, offset asc)` → merge into a global top K → fetch payloads
grouped by block → stream output.

**Update** — one writer per collection (engine lock + `writer.lock`). Discover regular
files (no symlinks, sorted), abort on incomplete traversal *before* inferring deletions.
Per file: carry forward on trusted stat (zero reads) → re-hash on uncertain stat → append
from checkpoint (append-only) → replace (delete old generation, index new). Records are
framed on a reader thread, parsed on a pool of workers through a 64 MiB byte-budgeted
queue, and committed in file order; digests are computed in the same pass. Unstable inputs
restart the whole update (never a per-file retry, which could commit duplicates); after
three attempts the update fails with the previous snapshot intact. `--strict` aborts on the
first invalid record.

**Merges and compaction** — Tantivy's background merges republish `meta.json` on their
own, with the *previous* commit's payload and a segment list that can reflect uncommitted
deletes; a reader pairing that commit with its manifest could see a torn (even empty)
index. So merges never overlap with indexing: after the commit, small segments are merged
in bounded groups (≤ 16-way, ≤ 12.5 % of the documents *and* ≤ 96 MiB of input per merge,
four in parallel) and published under the update's own payload. Memory stays bounded
however large the collection grows (30M records, 28.6 GiB: 980 MiB peak, 132 MiB/s).
Letting Tantivy's own policy merge in the background was measured too: barely faster
overall and +700 MiB regardless of how its merges were capped, so it stays disabled
during updates; `jld compact` remains the explicit, full merge. `jld compact` merges everything into one segment and
rewrites payload files without the blocks of replaced or removed records, atomically,
without re-indexing a single document — IDs and filter results are unchanged.

## Correctness gates

`cargo test --workspace` — 242 tests (plus two opt-in helpers: the randomized crash harness and a compaction fixture):

* unit tests for every core module;
* engine end-to-end tests for every §5 fixture: the rare hit that passes a filter while
  10,000 stronger ones fail it, identical events, typed values, CRLF/blank/invalid/oversized
  lines, replacement + ID invalidation, hidden-edit `--verify`, append-only checkpoints,
  concurrent readers during update, schema rebuild, rotation, shrink, failed traversal;
* **crash tests**: the writer is killed (`exit(99)`, no destructors) after the payload
  files, after the manifest, and after the commit — readers see the complete old or new
  snapshot, and the next update cleans the staging garbage;
* **compaction tests**: forced merge with tied scores keeps order and IDs, dead blocks are
  reclaimed, interrupted compaction and disk exhaustion leave a complete snapshot, pinned
  readers survive;
* **pipeline tests**: identical results and manifests for 1, 3 and 8 parse workers,
  strict abort, append resume through the pipeline, a 1 MiB queue budget;
* **differential test**: 30 query cases (terms, phrases, negations, every filter kind and
  combinations) × 4 K values through the engine *and* `jld-ref` (an independent
  re-implementation of the analyzer, `--where` grammar, pointer extraction and BM25)
  compare the complete eligible set, counts, top-K sets and ordering, plus the generator's
  own expected counts;
* CLI tests for the §2 workflow, output formats, exit codes;
* **session recall** acceptance tests (`PRODUCT.SPEC.MD` §4): scope isolation across projects
  sharing a name, mixed-project files, symlinks and unknown projects — including through
  `context`; excluded fields absent from search, snippets, context and persisted data;
  five sessions surfacing when one holds a hundred matches; a phrase near the end of a
  1 MiB message; references across compaction, appends and replacement; freshness with
  appends, pending tails, deletions, unavailable roots and interrupted refreshes; the disk
  budget; forgetting without touching originals.

CI (`.github/workflows/ci.yml`): `cargo fmt --check`, `clippy -D warnings`, the whole
suite including the differential test, on Linux (the `macos` job is disabled for now);
`.github/workflows/nightly.yml`
runs the fuzz targets, the randomized crash harness and ten differential repetitions.

**Fuzzing** — [Six cargo-fuzz targets](fuzz/README.md) exercise records, pointers, IDs,
filters, queries and schemas. Nightly CI also runs randomized writer kills. To reproduce
a run locally, set `JLD_STRESS_SEED` and `JLD_STRESS_SECS` and run
`cargo test -p jld-cli --test crash_stress -- --ignored --nocapture`.

## Reproducing the benchmarks

Everything is in [`bench-results/`](bench-results/README.md) with the exact commands.
In short: `jld-gen --out corpus/bench10m --records 10000000 --files 100 --seed 42`,
index with the schema above, then `cargo run --release -p jld-cli --example bench --
query --name bench` (warm classes), `… -- matrix` (1 / 100 / 10,000 files),
`… -- concurrent`, `… -- blocksize`, `scripts/cold-cli.sh` (after
`cargo run --release -p jld-engine --example dropcache -- <index dir>`), and
`scripts/compare.sh` for the `jld-ref` / `rg -F` break-even table.

## Known deviations from the spec

* The position gap between values is Tantivy's (1 position), not 100: exact phrases — the
  only phrase mode in v1 — still can never bridge two values.
* Cold-cache numbers use `POSIX_FADV_DONTNEED` on a shared host rather than a dedicated
  cold host; they are labelled as such and never mixed with warm samples.
* BM25 scores are snapshot-relative and can shift slightly when deleted documents are purged
  (Tantivy counts them in its statistics until then). IDs, counts and filter results never do.
