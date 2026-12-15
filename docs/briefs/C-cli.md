# Brief: build the `jld` CLI (crate `crates/jld-cli`)

You are building the command-line binary for **JLD**, a fast local JSONL search tool in
Rust (a clone of qmd specialised for JSON Lines). The engine (`crates/jld-engine`) and the
core (`crates/jld-core`) are complete and tested; your job is the thin, polished CLI layer.

Read first, in this order:
1. `/home/joaquim/dojo/qmd/JLD.SPEC.MD` §2 "User contract" — **the authoritative CLI spec**
   (commands, flags, output modes, exit codes). Also skim §3–§4 for semantics.
2. `/home/joaquim/dojo/JLD/crates/jld-engine/src/lib.rs` (public API: `Collection`,
   `Registry`, `Status`, `UpdateOptions`, `UpdateReport`, `ErrorReport`, `commit_payload`),
   `reader.rs` (`Snapshot`, `SearchRequest`, `Hit`, `PayloadMode`, `Explain`) and
   `registry.rs` (`Registry::add/open/list/get/remove`, `CollectionDef`).
3. `/home/joaquim/dojo/JLD/crates/jld-engine/tests/workflow.rs` — shows exactly how the
   engine is driven (schema → registry add → update → snapshot → search/count/get).
4. `/home/joaquim/dojo/JLD/crates/jld-core/src/{filter.rs,query.rs,error.rs}` —
   `parse_filters`, `validate_filters`, `parse_optional_query`, `ErrorKind.exit_code`.
5. `/home/joaquim/dojo/qmd/README.md` lines 1–120 and the "Output Format" section — for
   the *feel* of qmd's CLI (terse, scriptable, agent-friendly `--json`-style output).
   Do **not** copy features that the JLD spec excludes (embeddings, MCP, LLM reranking).

## Commands to implement (clap v4 derive)

```
jld collection add NAME ROOT [--schema FILE]         # validate+copy schema, create empty index
jld collection list                                   # one line per collection
jld collection show NAME                              # definition + status
jld collection remove NAME                            # definition + cached data
jld collection rename OLD NEW                         # definition only (uuid/data untouched)
jld update   -c NAME [--verify] [--strict] [--threads N] [--json]
jld search   -c NAME [QUERY] --where EXPR... [--ids | --raw | --jsonl] [-k N] [--explain]
jld get      -c NAME ID                               # raw record + LF; exit 3 if unknown
jld count    -c NAME --where EXPR...                  # prints the number
jld status   -c NAME [--json]
jld rebuild  -c NAME [--schema FILE] [--verify] [--strict] [--threads N] [--json]
```

- `-c/--collection` is required for every command except `collection …`. Accept a name **or**
  a UUID via `Registry::open_by_name_or_uuid`.
- `search` requires `QUERY` or at least one `--where` (else usage error, exit 2).
  `--ids`, `--raw`, `--jsonl` are mutually exclusive (clap `conflicts_with`).
  `-k/--limit` default 10, must be 1–1000 (exit 2 otherwise). `--where` repeatable.
- `--strict` implies errors abort the update; `--verify` re-hashes committed files.
- Global: `-V/--version`, `-h/--help` (clap defaults). `--json` outputs a JSON object on stdout.
- Diagnostics (progress, `--explain`, error reports, summaries when `--json` is absent for
  `update`/`rebuild`) go to **stderr**; results go to **stdout**. (Exception: `status`
  prints to stdout; `count` prints the number to stdout.)

## Output formats (exactly as the spec requires)

- **Default search line**: `<relative-path>:<line>  <score fixed 3 decimals>  <preview>`,
  separated by two spaces. Filter-only searches print score `0.000`. The preview is the
  record text (it is valid UTF-8), with **terminal control characters escaped**
  (`\n`, `\r`, `\t`, `\x1b`-style for other C0/C1 controls), capped at **240 Unicode
  characters** (count `char`s, not bytes) with a trailing `…` when truncated.
- **`--ids`**: one record ID per line, nothing else. `PayloadMode::None` (no payload reads).
- **`--raw`**: original record bytes followed by `LF` (strip nothing, re-encode nothing).
- **`--jsonl`**: one envelope per line, in rank order:
  `{"id":"…","path":"app.jsonl","line":1,"offset":0,"score":3.21,"record":<raw object>}`.
  **The record must be the original bytes spliced in verbatim** (never re-serialised with
  serde_json — numeric spelling like `1.0e3` or `-0` must survive). Build the envelope by
  hand: serde_json-encode the five scalar fields, then write `,"record":`, the raw bytes,
  then `}` and `\n`. Stream line by line (do not buffer all hits).
- **`--explain`** (search): print `serde_json::to_string_pretty(&Explain)` to stderr after
  the results.
- **`get`**: raw bytes + `LF`; exit 3 when the ID is unknown/invalidated.
- **`count`**: the number + `LF`.
- **`status`**: human-readable key: value lines covering everything in `Status`
  (uuid, snapshot update id, created time as ISO-8601 UTC, schema fingerprint, mode,
  analyzer/format versions, files, live records, skipped lines, blank lines, record/field
  error counts, pending tails, segments, index/payload/manifest bytes). `--json` →
  `serde_json::to_string_pretty(&status)`.
- **`update`/`rebuild`** (no `--json`): one summary line to stderr like
  `update 7: files 100 (1 added, 98 unchanged, 1 replaced), records 1,000,000 live (+1,000), 3 skipped lines, 0.42 s, 1.2 MiB read`
  followed by up to 20 error reports (`path:line:offset: kind: message`) to stderr.
  `--json` → the full `UpdateReport` as JSON on stdout.
- **`collection list`**: `name\troot\tuuid\tfiles\tlive records` (tab-separated, sorted by name).

## Exit codes (map in ONE place)

| Code | When |
|---|---|
| 0 | success, including empty search results |
| 2 | usage/schema errors: bad args, invalid schema file, malformed `--where`/query, undeclared filter path, `k` out of range |
| 3 | index unavailable, or `get` on an unknown ID |
| 4 | I/O, corruption, failed ingestion, traversal failure, writer locked |
| 5 | update/rebuild succeeded **and** `report.skipped_lines > 0` (print the counts first) |

Convert every error to `jld_core::error::JldError` (use `EngineError::kind()` /
`From<EngineError> for JldError`); print `jld: error: {message}` to stderr for non-zero
exits. Filter/query validation errors (`FilterError`, `QueryError`, `SchemaError`,
`PointerError`) are exit 2. Keep clap's own usage errors at exit 2 (its default).

## Rules

- Work only inside `/home/joaquim/dojo/JLD/crates/jld-cli/` (`Cargo.toml`, `src/**`,
  `tests/**`). Do not modify other crates, the workspace `Cargo.toml`, or `Cargo.lock`
  (beyond what cargo does for your own crate's deps). Do not commit to git.
- `cargo` is at `~/.cargo/bin` — `export PATH="$HOME/.cargo/bin:$PATH"` first. Rust 1.100,
  edition 2024. Dependencies available via `workspace = true`: `clap` (derive + env),
  `serde`, `serde_json`, `anyhow`, `directories`, `uuid`, `thiserror`, `humantime`;
  `tempfile` as dev-dependency. Add small extra deps (e.g. `chrono` or `time` for ISO
  dates — or format ISO-8601 from the unix-ms by hand) only if needed.
- Use `jld_engine::Registry::new()` for real runs (it honours `XDG_CONFIG_HOME` /
  `XDG_CACHE_HOME`, which is how the tests will isolate state).
- Split the code: `main.rs` (clap definitions + dispatch), `output.rs` (formatting:
  preview escaping/truncation, envelopes), `cmds.rs` (one function per command),
  `error.rs` (the single exit-code mapper). Keep `main.rs` small.
- Use a `BufWriter<Stdout>` and flush before exiting with a non-zero code too.
- **Tests** (`crates/jld-cli/tests/cli.rs`): drive the real binary via
  `std::process::Command::new(env!("CARGO_BIN_EXE_jld"))` with `XDG_CONFIG_HOME` and
  `XDG_CACHE_HOME` pointed at temp dirs. Cover at least:
  1. The full §2 example from the spec: the two records, `logs.toml`, the exact nine
     commands. Assert the first search prints only `app.jsonl:1`, the second (`--raw`)
     prints exactly `LINE1\n`, the phrase `--ids` search prints exactly one line, `count`
     prints `1`, a repeated `update` reports zero records indexed, `status` exits 0,
     `update --verify` and `rebuild` exit 0.
  2. `--jsonl` output: parse each line with serde_json, assert `record` round-trips to the
     original object and `score` is a number; assert numeric spelling is preserved with a
     record like `{"x":1.0e3,"y":-0,"big":12345678901234567890}`.
  3. Exit codes: 2 for a malformed `--where`, 2 for `--where` on an undeclared pointer,
     2 for `-k 0`, 2 for `--ids --raw` together, 2 for `search` with no query and no
     `--where`; 3 for `get` with a bogus ID; 5 for an update that skips an invalid line
     (and stdout/stderr mention the skipped count); 0 for an empty search.
  4. Preview escaping + 240-char cap: a record with `\n`, `\u{1b}` and a 500-char message
     yields a single output line ≤ 240 chars + `…` with no raw control bytes.
  5. `collection list` / `show` / `rename` / `remove` lifecycle.
- Run `cargo test -p jld-cli` and `cargo clippy -p jld-cli -- -D warnings` until green.

## When you are done

Reply with: the test summary line, the exact `jld --help` output, and any spec ambiguity
you resolved (e.g. the exact wording of summary lines).
