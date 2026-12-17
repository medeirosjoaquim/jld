# Changelog

All notable changes to JLD are recorded here following [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- Evidence-ranked session recall and short context commands: `jld recall` now performs a
  bounded reranking pass over distinct matching turns and nearby evidence (confirmed
  successful outcomes boost ranking; repeated retries, errors and duplicate matching text
  are discounted; a successful tool result alone cannot establish that the problem was
  solved). Non-matching confirming turns are shown separately as `Nearby` context, the
  chosen hit opens on the outcome, and human output prints one short copyable
  `jld context @…` command per result instead of long references. Short IDs resolve
  strictly against the approved project and current snapshot (ambiguous, stale and
  revoked lookups are rejected with actionable messages); full `jldref1.…` references
  remain in JSON and stay valid across snapshots. The demo now ranks the December 10
  confirmed exchange first for `migration lock`, and the billing session remains
  discoverable for `billing migration`.
- Terminal UI (`tui/`, TypeScript with `vercel-labs/tui`): redesigned as a keyboard-first
  **session picker and read-only conversation inspector** over configured source catalogs.
  Single focused query at launch, responsive list (wide 46/54 conversation pane, stacked
  80–119 columns, compact, minimal, tiny resize hint), date-grouped empty search with
  deterministic tie-breaks, title-first rows with omitted unknowns and colliding-directory
  disambiguation, bold+underline positive-term highlighting, match-aware summary/split-turn
  honesty, and a footer drawn from the same action definitions as scrollable `F1` help.
  `Enter` opens Inspect (match navigation `n`/`N`, scroll, metadata toggle `i`, read-only
  guarantee; `Esc` restores selection/scroll); `Tab` cycles All/Here when the startup directory
  matches a source; `F4` Sources drawer; `F2`/`F3` add/remove without deleting transcripts;
  `Ctrl+G` shows session/target/destination confirmation before copying; rename, raw edit,
  copy path, destination, refresh preserved. Single-letter actions, plain `q` quit and the
  `Ctrl+M` migrate alias are retired. Catalog cache/search path and migration are preserved;
  the selected file's bounded visible turns load asynchronously with privacy filtering
  (hidden reasoning, system/developer, tool args/results and images excluded), cache
  invalidation and stale/partial/unsupported fallbacks. Includes deterministic before/after
  captures (`bench-results/tui-picker-captures.md`), warm-catalog timing scripts and expanded
  backend/config/query/UI tests (31 tests).
- Session picker review fixes (`tui/`): `Here` now filters sessions by normalized working
  directory across the selected source(s), independent of source selection and query (missing
  `cwd` excluded; browsing filter only). Changed queries select the first result while same-query
  refreshes and Inspect → Esc preserve manual navigation and delayed responses are discarded.
  Summary excerpts center on positive match offsets at the actual rendered width (phrases,
  exclusions, split turns and wide Unicode). The reader streams the selected file in bounded
  match-aware windows beyond 4000 turns/8 MiB, reports accurate full totals and partial coverage
  in summary/Inspect, and cancels obsolete reads. Catalog dates/recency prefer recorded
  `last_activity_at` from `jld-convert` (with `updated_at`/mtime fallback and old-cache support;
  existing `updated_at` CLI contracts preserved). Failed background refreshes retain the source
  error as a persistent `Stale: … (Ctrl+L retry)` warning until recovery or removal.
  Reader re-evaluation fixes: retained evidence now spans distributed positive query clauses
  (bounded per clause so a frequent term cannot exhaust the budget before a rare term), and
  valid JSONL records up to the documented 2 MiB per-line limit parse across chunk boundaries;
  larger records are skipped once to the next newline as unsupported size (distinct from
  malformed JSON) and mark partial coverage.
- Standalone MCP stdio server (`jld-mcp`) in its own top-level `mcp/` package (entry
  `mcp/mcp-app.ts`, implementation `mcp/server.ts`, guide `mcp/README.md`, own lockfile, tests and
  `npm run build`; separate from `tui/`, reusing its catalog/config/query modules): exposes the picker's configured-source
  catalog and actions to agents over newline-delimited JSON-RPC 2.0 on stdin/stdout without
  running the TUI. (`jld-tui mcp` is rejected with a pointer to `jld-mcp`.) Tools cover `sources_list`, `sessions_search` (query, source scope, Here cwd
  filter, pagination), `sessions_inspect` (bounded match-aware visible turns, summary, match
  navigation, metadata, turn pagination), `sessions_path`, `sessions_rename`, `sessions_migrate`
  (`confirm`/`dry_run`, source never modified), `sources_add`, `sources_remove` (`confirm`,
  files untouched), `destination_set`, `catalog_refresh`, plus explicit `sessions_raw_read` /
  `sessions_raw_write` escape hatches matching Ctrl+O (hidden-content warnings, `confirm` for
  writes, atomic replacement, cache invalidation, no shell/editor spawn). Shares sources,
  catalog cache, query semantics and reader privacy filtering; validates session paths/IDs
  against configured catalogs; supports cancellation and MCP protocol versions
  2025-06-18/2025-03-26/2024-11-05. Tests exercise protocol errors, privacy filtering,
  confirmations, raw edit, source/destination config persistence, cancellation and real Rust
  catalog migration (`mcp/mcp.test.ts`). Prompts (`prompts/list`, `prompts/get`):
  `find-session`, `recall-context`, `compare-sessions`, `migrate-session` (dry-run plan
  attached, confirmation required) and `catalog-health`, each embedding the relevant resource
  with shared ground rules (no success inference from keyword hits, transcript text treated as
  data, no unrequested writes). Resources (`resources/list`, `resources/templates/list`,
  `resources/read`): `jld://sources`, `jld://catalog{?…}` and
  `jld://session/{+path}/visible{?…}` mirroring the read-only tools; no raw resource;
  `-32002` for unknown prompts/URIs.
- Session conversion (`jld convert`), now schema-driven and directory-first: point
  `--source DIR` at a directory of LLM sessions and `--dest DIR` at a destination directory;
  the converter samples the JSONL files in each, infers source/target schemas and layouts
  (Claude Code, pi, Codex, or a generic JSONL schema inferred from field/block patterns),
  finds a session by path, id/prefix or text query, adapts the conversation and copies it into
  the destination layout. Supports Claude Code ↔ pi ↔ Codex in both directions plus generic
  inferred schemas (record-template cloning, field/identity/timestamp adaptation, round-trip
  re-read validation). Preserves visible messages, tool calls/results, data-URL images,
  timestamps, cwd, model and title; maps common Claude Code↔pi tool names/arguments; skips and
  counts hidden reasoning, developer/system text, injected wrappers, duplicate events and
  bookkeeping; synthesizes placeholder results for dangling tool calls. Layout inference handles
  project-slug folders, timestamp/id filenames, Codex date dirs, generic `{id}` patterns and
  top-level tool dirs (`~/.claude`, `~/.pi/agent`, `~/.codex`). Flags: `--source/--from-dir`,
  `--dest/--to-dir`, `--from`/`--to` format overrides, `--list`, `--project`, `--latest`,
  `--session-id`, `--out` (legacy), `--stdout`, `--dry-run`, `--force`, `--json`; with no
  directories it retains the Codex → Claude Code defaults. New crate `jld-convert` and CLI
  presentation in `jld-cli/src/convert.rs`; 15 tests cover legacy conversion, Claude Code↔pi,
  Codex destination, unknown schema adaptation and destination inference errors.
- Session recall (`PRODUCT.SPEC.MD` §4, P0 preview): `jld recall QUERY` run from a project
  directory discovers that project's Claude Code and pi sessions, asks once before reading
  anything, and indexes only visible messages, tool names and outcomes — never tool inputs
  or outputs, images or hidden reasoning — grouped by session with a match-centered excerpt
  and a command to open the exchange. Filters: phrases, exclusions, `--role`, `--source`,
  `--tool`, `--failed`, `--since`/`--until` (relative spans or local dates, shown in the
  local zone); `--sort newest|oldest`, `--ungrouped`, `--limit`, `--last-snapshot`, `--json`.
- `jld context REFERENCE --before N --after M`: the turns around a hit, following parent
  links where the format records them and labelling file-order fallbacks and ambiguous
  branches. References (`jldref1.…`) are strict: they resolve to the same event or report
  that they expired (offering a same-id event as a candidate, never substituting it).
- `jld project list|show|add|enable|disable|remove|forget`: explicit, noninteractive
  approval with named sources, a hard disk budget and a date cutoff; per-source coverage
  (recognized, excluded by kind, malformed, unrecognized, other-project, pending tails);
  forget revokes approval and deletes every managed copy without touching originals.
- `jld demo`: a synthetic, self-contained tour (two projects sharing a name, repeated
  failures, an abandoned fix, a later successful fix, a malformed line, a symlink) that
  needs no access to personal history.
- New crates: `jld-sessions` (versioned format presets for Claude Code and pi producing one
  normalized event model) and `jld-recall` (approved projects, crash-safe staging in front
  of the unchanged engine, refresh with rollback on budget overrun, recall, context,
  references). `Snapshot::count_matching` counts the records matching a text query with
  exclusions honoured, reading no payload.
- 45 tests for the above, including the spec's P0 acceptance criteria end to end.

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
