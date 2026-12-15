# Changelog

All notable changes to JLD are recorded here following [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [0.1.0] - 2026-12-15

### Added

- Register, list, rename, inspect and remove local collections. TOML schemas select
  files with globs and declare boosted text, keyword, integer and boolean fields
  by JSON Pointer. Without a schema, search covers all string leaves.
- Search with BM25 ranking, Unicode tokenization, exact phrases and typed
  `--where` filters applied before top-K selection. Use `count` for totals and
  `get` for individual records by ID.
- Inspect snapshots with `status`, refresh files with `update`, switch schemas
  atomically with `rebuild` and reclaim dead blocks with `compact`.
- Emit IDs (`--ids`), original bytes (`--raw`) or JSON Lines envelopes (`--jsonl`).
  Use `--explain` for plans and timings. Exit codes distinguish success including
  empty results (0), usage or schema errors (2), unavailable index or unknown ID
  (3), I/O, corruption or ingestion failure (4), and updates with skipped lines (5).
- Resume append-only files from byte checkpoints with chunk digests. Run
  `update --verify` to rehash even files with unchanged size and timestamps.
- Store original lines in LZ4 blocks. Compaction atomically switches pointer files
  while preserving IDs and pinned readers. Counts and ID-only queries skip payloads.
- Persist an immutable manifest before each commit. The commit payload identifies
  its manifest by update ID and digest.
- Compare eligible records, counts, top-K results and ordering against the independent
  `jld-ref` scanner. Crash and recovery tests cover interrupted commits, interrupted
  compaction, failed traversal, rotation, shrinkage and concurrent readers.
- Add a [benchmark matrix](bench-results/README.md) covering file layouts, large
  records, block sizes, cold-cache approximations and concurrent reads. On the
  10-million-record corpus the final build reached 281 MiB/s at 942 MiB peak RSS.
  In the earlier warm comparison, counting a 0.1% term took 7 ms with JLD,
  3,265 ms with `jld-ref` and 141 ms with `rg -F` (median of five runs).
- Run formatting, Clippy, workspace tests and release builds in CI. Add release
  archives, checksums, dependency checks and a Nix package and development shell.
- `collection metadata` lists fields, types and top values straight from index
  statistics; `get PATH:LINE` and `multi-get` (IDs, lines, line ranges, globs)
  retrieve records without an ID.
- Query negation: `-term` and `-"a phrase"` exclude (AND NOT); a query made only of
  exclusions is a usage error.
- Optional zstd payload compression and a configurable payload block size (default
  64 KiB) as schema storage knobs, excluded from the schema fingerprint.
- Six cargo-fuzz targets over every parser, a randomized SIGKILL crash harness and
  macOS CI, all run nightly.
- `*` wildcard tokens in JSON Pointers (`/message/content/*/text`) for array-of-parts
  content such as LLM transcripts, in schemas and filters alike.
- `search --after PATH:LINE` pages a filter-only search past the 1,000-result limit.
- A real-world benchmark over 105 coding-agent sessions (277 MB): 0.6 s to index,
  1.7–2.3 ms per query in a fresh process, 33–55× faster than a schema-aware
  streaming scan and 10–13× faster than ripgrep, with typed semantics ripgrep cannot
  express (`bench-results/real-sessions.md`).
- `datetime` fields: ISO-8601 strings (RFC 3339, bare dates, offsets, fractions) or
  epoch integers, indexed as epoch milliseconds and range-filterable with either
  spelling, including bare timestamps as filter literals (`/timestamp>=2026-12-14`).
  Verified against a second parser (the `time` crate) in the reference scanner.
- Whitespace-only lines are blank (counted, not indexed, not errors).
- A second real-world benchmark over 60 Claude Code sessions (394 MB, 21 entry
  types, ISO timestamps, one corrupted line): 0.5 s to index, time-window queries in
  ~2 ms (`bench-results/real-claude-sessions.md`).

### Changed

- Licensed under the PolyForm Noncommercial License 1.0.0 (source-available; commercial
  use requires a separate license). Earlier development under MIT was never published.

- Frame and hash input in one pass, parse records in parallel through a
  byte-bounded queue and commit in file order.
- Bound post-commit merges by segment count, document share and concurrency
  to limit update work. Explicit compaction can still merge the entire index.

### Fixed

- Prevent torn snapshots by keeping background merges out of in-flight updates.
  Readers verify the document count against the commit's manifest and retry
  on disagreement.
- Restart the whole update after an unstable read so a retry cannot duplicate
  documents already queued for indexing.
- Include oversized lines in mutable-file digests even when indexing skips them.
- Retain the best matches when more candidates qualify than fit in the top-K heap.
