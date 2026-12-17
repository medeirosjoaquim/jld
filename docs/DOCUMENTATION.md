# JLD — Documentation

**JLD ("JSON Lines Dex")** is a command-line tool and Rust library that indexes a directory of
JSON Lines files (`.jsonl` / `.ndjson`) **once** and then answers searches as index lookups
instead of scans: ranked full text, exact phrases, `-exclusions` and typed filters
(`/status>=500`, `/service="api"`) over millions of log lines, events or LLM conversation
turns. It is offline, has no daemon, and ships as one binary. *"The index at the back of your
logs."*

This document is the complete reference: concepts, the CLI, the query and filter languages,
how the storage engine works, how updates stay atomic, the Rust API, the tooling, and
hundreds of verified examples. Every command output below was produced by running the
released binary (v0.1.0) on the fixture built in [§3](#3-a-reproducible-demo-corpus); copy the
fixture script and you will get the same results, modulo the UUID-dependent record IDs.

Companion documents: [README](../README.md) (overview and benchmark results),
[Cookbook](COOKBOOK.md) (task-oriented recipes), [CHANGELOG](../CHANGELOG.md),
[CONTRIBUTING](../CONTRIBUTING.md), [bench-results](../bench-results/README.md),
[fuzzing](../fuzz/README.md).

---

## Session recall (PRODUCT.SPEC P0)

*Implemented from [`PRODUCT.SPEC.MD`](../PRODUCT.SPEC.MD) §4 — the first useful release. P1 and
P2 of that document (MCP access, generic schema inference, more formats, saved queries, and the
experiments gated on pilot feedback) are deliberately not implemented yet.*

JLD can be pointed at **coding-agent sessions** instead of log files, to answer the question
*"what finally fixed this?"* — from a half-remembered fragment to the exchange, with the evidence
to inspect:

```text
~/work/shop $ jld recall "migration lock"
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

~/work/shop $ jld context @34f274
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
```

### Commands

| Command | What it does |
| --- | --- |
| `jld recall [QUERY]` | From the project directory (or `--project DIR`): check the approved sources for changes, index them, list the matching **sessions** best first by evidence-bearing outcomes with a match-centered excerpt, nearby non-matching confirming context, and one short copyable `jld context @…` command per result. Full `jldref1.…` references remain in `--json`. |
| `jld context REF` | The turns around a record: who said what, in order; parent links followed where recorded, fallbacks labelled. Accepts a short `@…` ID (resolved strictly against the approved project and its current snapshot; ambiguous, revoked or stale lookups are rejected with an actionable message), a full `jldref1.…` reference, or a record ID with `--project`. |
| `jld project list` | Approved projects: name, root, key, sources, bytes. |
| `jld project show` | Approval, storage, budget, cutoff, last refresh, per-source coverage and what searches will miss. |
| `jld project add --project DIR [--source DIR --format F]… [--no-discover] [--budget SIZE] [--cutoff DATE] [--include-tool-output SRC]` | Approve without a prompt — the copyable setup command. |
| `jld project enable\|disable SRC` | Stop or resume indexing a source; its data is kept. |
| `jld project remove SRC` | Remove a source and its staged copy; recorded as excluded so discovery never re-adds it silently. |
| `jld project forget [--yes]` | Revoke approval and delete every managed copy. Originals are never touched. |
| `jld demo [--dir DIR] [--append-turn]` | Generate and index a synthetic tour; no personal history is read. |

`recall` flags: `--role user|assistant|tool`, `--source NAME` (repeatable), `--tool NAME`,
`--failed`, `--since`/`--until` (`30d`, `12h`, `2w`, `90m`, `2026-12-01`, or a full instant —
the resolved window is printed in your zone), `--sort relevance|newest|oldest`, `--ungrouped`
(events instead of sessions), `-k/--limit N` (sessions, default 5), `--last-snapshot` (skip the
freshness check; the answer is labelled stale), `--json` (versioned report; progress and
notices go to stderr), `--yes` (approve a first run without prompting).

`context` flags: `--before N` / `--after N` (turns, default 2, max 50), `--refresh` (check
sources first; off by default because a reference names its snapshot), `--json`.

Exit codes are the [same vocabulary](#113-exit-codes): `2` usage (bad filters, unknown
source, ambiguous short ID, unapproved project in a noninteractive run — with the copyable
`jld project add …`), `3` unavailable (never indexed, unknown project, stale or revoked short
ID), `4` I/O or a failed refresh, `0` otherwise — including *no matches*, which the output
states explicitly with a suggested next action.

Short IDs live in a small per-project ledger (`$XDG_CACHE_HOME/jld/projects/<key>/short-ids.json`)
written by `recall` (and when `context` opens a full reference). A short ID names the digest
of a full reference at one snapshot, so it is
deliberately scoped: `project forget` deletes the ledger and revokes it, a refresh that moves
the snapshot makes older short IDs *stale* (use `jld recall` again, or the full reference),
colliding prefixes are rejected as *ambiguous* with longer candidates, and resolution verifies
the same event before opening context — never silently a different turn.

### Guarantees

| Guarantee | How it holds |
| --- | --- |
| **Approval before reading.** | Discovery looks only at paths and metadata (both tools keep sessions under a directory named after the project path). The prompt lists every candidate with its file count and size, the storage location and free space. Noninteractive runs fail with the copyable command; `--yes` approves explicitly. Declining creates no index. |
| **Only visible text is copied.** | Each line goes through a format preset ([`jld-sessions`](#the-two-new-crates)) that keeps user/assistant text, tool names and outcomes. Hidden reasoning, image data, attached documents, tool *inputs*, and bookkeeping entries are dropped before anything is written. Tool *output* is kept only with `--include-tool-output SOURCE`, in a separate field ranked below conversation. Verified against the staging files and every stored record. |
| **Scope is strict.** | A record is indexed only if its working directory (Claude Code: every entry; pi: the session header) lies inside the canonical project root. Paths in transcripts are data: compared lexically, never followed. Symlinks in a source directory are listed as skipped, never read. A project with the same directory name, a sub-agent thread (`isSidechain`), a foreign turn inside a file, or an entry without a working directory never appears — in results or in `context`. |
| **References are honest.** | `jldref1.…` encodes project, record ID, snapshot, source, line, session and event ID. `context` resolves the record and verifies it is still that event. After compaction or appends it is *current* or *same event*; after the source was replaced it is *expired*, and a same-ID event elsewhere is offered as a candidate — never substituted. Short `@…` IDs are snapshot-scoped aliases: ambiguous prefixes, stale snapshots and forgotten projects are rejected with an actionable message, never rebound to another turn. |
| **Freshness is explicit.** | Every `recall` checks sources first (stat, then a 64 KiB tail digest, then only the new bytes). A completed turn appears on the next recall; a half-written line is a *pending tail* until complete; deleted sessions disappear; an unavailable source root is an error (exit 4) and old results are never presented as current — `--last-snapshot` is the explicit way to read them, labelled *stale*. |
| **Disk stays bounded.** | `--budget SIZE` is a hard limit on the project's cache directory. Staging happens in `.tmp` files and appends; if the projection would cross the budget everything is rolled back and the previous snapshot keeps working. |
| **Forgetting is complete.** | `project forget` removes the approval and the whole cache directory (staging, index, payload, obsolete generations) and reports anything still held by open readers. Source files are byte-identical afterwards; a later recall requires renewed approval. |
| **Nothing leaves the machine.** | No telemetry, no saved queries, no transcript text in diagnostics (coverage counters name files, not content). The prompt warns that visible messages can contain credentials and that JLD does not remove secrets. |

### Statuses and next actions

`recall` distinguishes the situations the spec requires, each with one suggested next action
(`Next …` in text, `next` in JSON):

| Status (`--json`) | Meaning | Suggested next action |
| --- | --- | --- |
| `ok` | Matches from fresh sources. | `jld context @…` per result (full reference in JSON) |
| `partial_coverage` | Results, but a source is no longer understood, holds pending tails, or was left out because it cannot support a filter. | Shown as notices. |
| `stale` | `--last-snapshot`: answered without checking sources. | Run without `--last-snapshot`. |
| `no_matches` | Nothing matched (the index has messages). | Widen the window, drop a filter, or try other words. |
| `no_indexed_messages` | The index is empty for this project. | `jld project show` — nothing visible recognized, or sessions recorded under another directory. |

Errors: a failed refresh (exit 4, "nothing was committed"), an unapproved project (exit 2
with the command), a filter no approved source can support (exit 2, naming the supported
source to narrow to).

### The two new crates

```text
crates/jld-sessions   pure: format presets → one normalized event model
  pi           ~/.pi/agent/sessions/<cwd-slug>/<timestamp>_<id>.jsonl
  claude       ~/.claude/projects/<cwd-slug>/<session>.jsonl
crates/jld-recall     the product layer
  store        approved projects ($XDG_CONFIG_HOME/jld/projects/<key>.toml) and their
               bookkeeping ($XDG_CACHE_HOME/jld/projects/<key>/state.json)
  discover     candidates by path and metadata only
  stage        crash-safe normalization of changed files into staging/<source>/<relpath>.jsonl
  refresh      one freshness pass: stage → budget check → commit → engine update → coverage
  recall       filters, adaptive top-K, bounded evidence rerank, grouping, excerpts,
               nearby context, statuses, text/JSON
  context      strict reference resolution, the window over turns, branch labels
  reference    jldref1.… encoding
  short        @… snapshot-scoped IDs, per-project ledger, ambiguity/staleness checks
```

**Staging in front of the engine.** A project's sources live in several directories outside the
project, and the generic engine stores whole source lines — so sessions are not indexed
directly. Instead, every approved source file is normalized into a private **staging** tree
(`$XDG_CACHE_HOME/jld/projects/<key>/staging/<source>/<relative path>`), one compact JSON
event per line in source order, and that tree is an ordinary append-only collection. The
engine's storage format is untouched, so IDs, pinned snapshots, atomic updates, compaction and
concurrent readers are inherited, and rollback to the generic CLI needs no migration.

Per file, the pass is planned from stat and a digest alone:

| Plan | When | Work |
| --- | --- | --- |
| `unchanged` | same size, mtime and trust flag | none |
| `append` | the file grew and the last 64 KiB of the normalized prefix still hash to the recorded digest | only the new bytes are read; the preset is warmed on the previous 256 KiB so tool names and the session header are rebuilt |
| `full` | new, rewritten, truncated, rotated | from byte 0 into a `.tmp`, renamed at commit time |

A `full` pass that recognizes nothing although the previous pass did is an **incompatibility**:
nothing is written, the last usable copy stays, and the source is reported as *format not
understood*. An interrupted pass leaves either the old staging or the new one plus a
`engine_dirty` flag, so the next refresh runs the engine update it owes.

The normalized event carries `format, source, path, line, session, entry, event_id, parent_id,
time_ms, role, kind, speaker, text, tool_text?, tool?, outcome?, project?, model?` and is indexed
with a fixed schema: `text` (boost 3), `tool` (1), `tool_text` (0.5); keywords for session,
role, kind, tool, outcome, source, project, entry and event id; `time_ms` and `line` as
integers (and `time_ms` as a datetime).

**Ranking.** BM25 from the engine, so conversation text outranks tool names and tool output.
Sessions are then reranked by a bounded pass (up to 32 candidate sessions, 24 matching events
and 400 events per session) over distinct matching turns and nearby evidence. The raw
best-event BM25 score is compressed into a bounded lexical prior so corpus-statistics scale
does not drown evidence; a successful tool result followed by an assistant turn and a later
user confirmation adds the strongest boost, a successful result with only a follow-up
assistant turn is weaker, and a successful tool result alone is only a small hint (it cannot
establish that the user's problem was solved). A non-matching assistant explanation adds a
little; distinct matching turns add a little, while duplicate matching text, repeated errors
and repeated retries are discounted. The chosen best event is the latest matching turn at or
before a confirmation when one exists, so default `context` opens on the outcome. Non-matching
nearby turns are shown separately (`Nearby` in text, `nearby` in JSON) and are never counted
as query matches. JSON reports keep the full `reference` and add `short_id` on hits, plus
`rank_score` and `nearby` on sessions. Ties break on time (newest first) then session id — the
same snapshot always yields the same order. Explicit `--sort newest|oldest` and `--ungrouped` retain their own
ordering. Fetching is adaptive: if the top-K is dominated by one noisy session (100 retries,
say), K grows up to the engine's limit so the four other sessions still surface.

**Context.** The session's events are loaded in file order (one source file is one session)
and grouped into turns (one source entry each). The turns *before* the hit are its ancestors
through parent links, the turns *after* follow the branch that leads to the session's last
event. Where a link is missing or a branch is ambiguous the window falls back to file order
and the output says so (`Window before: parent links, then file order`, `Branch …`).

### What is not implemented (yet)

From the spec's later phases: the MCP server (P1), `jld init --infer` schema inference for
generic JSONL (P1), `count` with a text query for the generic CLI (P1), Codex recall
presets and other formats (P1; the separate `jld convert` supports Codex and other formats for conversion),
saved queries (P1), and the P2 experiments (semantic retrieval, a terminal browser, a
source-backed mode, a watcher) which are gated on observed pilot problems. The relevance,
first-search and repeat-search targets of §7 have not been measured on real corpora yet; the
demo indexes in well under a second.

## Session conversion (schema-driven directory adaptation)

`jld convert` works on the sessions themselves rather than on a search index. You point it at
a **source directory** of LLM sessions and a **destination directory**; it infers the session
schema and layout of each from the files already there, finds a session in the source, adapts
it to the destination schema and copies it into the destination folder:

```text
jld convert --source <DIR> --dest <DIR> [SESSION]

source directory ──sample JSONL──▶ infer source schema + layout
        │                         (format markers, fields, blocks, timestamps, version)
        ▼
find session (path · id/prefix · text query · --latest · --project filter)
        │
        ▼
read transcript in the source schema (visible messages, tool calls/results, images, times, cwd, model)
        │
        ▼
destination directory ──sample JSONL──▶ infer target schema + layout + active model
        │                         (Claude Code, pi, Codex, or generic inferred JSONL)
        ▼
adapt the transcript to the target schema (map tool names where known, keep outcomes)
        │
        ▼
check target schema + structural/chain/tool-pair validation + round-trip re-read
        │
        ▼
write atomically into the destination layout (mode 0600; --force to replace)
```

Known formats **Claude Code, pi and Codex** are detected from their record markers and have
full-fidelity readers, writers and checks in both directions (Claude Code ↔ pi ↔ Codex). For
unrecognized JSONL formats (`format: "inferred"`) the converter infers a conservative generic
schema: role/kind path, content path and block kinds (text, tool call, tool result, image),
record id/parent/session/cwd/model/provider/timestamp fields, header record and field
styles, plus the destination filename pattern and project-directory slug transform. Writing
clones the destination sample record templates, replaces semantic fields and re-reads the
generated lines with the inferred schema; a mismatch aborts before writing.

### Schema inference and layout

| Aspect | Learned from the directory |
| --- | --- |
| Format | Codex `session_meta`/`response_item` markers, Claude Code `parentUuid`/`sessionId` or `type: user/assistant` + `message`, pi `type: session` header + `message`/`model_change` entries; otherwise generic role/kind + content inference. Explicit `--from`/`--to` overrides detection. |
| Layout | Existing files' relative paths and filenames: project-slug subdirectories, timestamp/id filename patterns, Codex `YYYY/MM/DD/rollout-*.jsonl`, or a generic `{id}` filename template and learned cwd→folder slug (`--` encoding like pi, `-` slugs like Claude Code, slash transforms). Top-level tool dirs (`~/.claude`, `~/.pi/agent`, `~/.codex`) are descended into `projects/` / `sessions/`. |
| Active target model | pi probes the last `model_change` (or assistant message) and `thinking_level_change` in the most recent destination sessions, and appends a final `model_change` so a resumed pi session uses a model configured for that destination. |
| Schema summary | `report.source_schema` and `report.target_schema` list format, `inferred`/`explicit`, files/records sampled, layout, content/timestamp styles, detected version, and markers/field paths. |

An empty destination with no existing sessions cannot be inferred; pass `--to
claude-code|pi|codex` (or use `--out`, which defaults to Claude Code). An empty/missing target
directory with an explicit format is created on write.

### Commands and flags

| Command / flag | What it does |
| --- | --- |
| `jld convert --source DIR --dest DIR [SESSION]` | Infer schemas/layouts, find the session and copy the adapted conversation into `DIR`. `--from-dir`/`--to-dir` are aliases. |
| `--from FORMAT`, `--to FORMAT` | Force a known source/target format (`codex`, `claude-code`, `pi`) instead of inferring it. With no directories, defaults use the standard directories of those formats (and Codex → Claude Code when omitted). Same flags on `jld migrate`. |
| `--project DIR` | Filter source sessions by working directory and use it as fallback `cwd`. |
| `--latest` | Choose the newest matching session instead of requiring a clear best match. |
| `--list` | Print matching source sessions (id, date, title, cwd, path) without converting; `--json` prints an array; `--with-search-text` adds normalized visible text for local filtering (used by the TUI). |
| `--session-id UUID` | Target session id (default: fresh UUID). |
| `--out DIR` | Legacy alias for `--dest`; assumes `claude-code` when `--to` is omitted. |
| `--stdout` | Emit converted JSONL on stdout (summary on stderr); no file is written. |
| `--dry-run` | Run inference, conversion and all checks without writing. |
| `--force` | Replace an existing target file. |
| `--json` | Print the versioned conversion report on stdout. |

### What conversion preserves and checks

- **Preserved:** visible user/assistant text, tool calls (name + object input), tool results
  (with resolved id, output text/images and error flag where the format has one), data-URL
  images, monotonic RFC 3339/epoch timestamps in the target's style, `cwd`, model/provider,
  title where the format has one (`ai-title` in Claude Code, header title for generic).
  Common Claude Code ↔ pi tool mappings: `Bash`↔`bash` (`command`), `Read`↔`read`
  (`file_path`↔`path`), `Edit`↔`edit` (single edit `old_string`/`new_string` ↔ `edits`),
  `Write`↔`write` (`file_path`↔`path`). Unmapped tool names are preserved.
- **Skipped and counted:** hidden/encrypted reasoning (`thinking`, Codex `reasoning`), developer/
  system messages, injected environment wrappers, duplicate Codex `item_completed` events,
  bookkeeping records, unsupported content, dropped images, unmatched tool results and malformed
  source lines; `warnings` lists adjustments (out-of-order timestamps, synthesized placeholder
  results, lost error flags in Codex output, destination model choice, dropped unrepresentable
  items).
- **Checks before writing:** Claude Code validates the linear `parentUuid` chain, unique UUIDs,
  timestamps, `cwd`, `sessionId`, `version`, message/tool blocks, matched `tool_use`/
  `tool_result` pairs and re-feeds every line through the Claude Code preset. pi validates the
  session header, unique 8-hex ids, `parentId` chain, message roles/blocks, `toolCall`/
  `toolResult` pairing, `model_change`/`thinking_level_change` fields and round-trips through
  the pi preset. Codex validates `session_meta`/`turn_context`/`response_item` records and tool
  call/output pairing. Generic schemas validate JSON, inferred id uniqueness, parent links and
  re-read the generated lines with the inferred schema. Any error aborts before writing.

Exit codes: 2 usage / ambiguous query / unknown format / existing target, 3 no matching session,
4 I/O or failed format check, 0 otherwise. Sources are never modified; target files are written
atomically with mode `0600`; existing target files are never overwritten without `--force`.

**Implementation.** `crates/jld-convert`: `ir.rs` (normalized transcript), `schema.rs` (directory
schema/layout inference), `generic.rs` (inferred-schema reader/writer/check), `codex.rs`,
`claude.rs`, `pi.rs` (format readers, writers, probes and checks), `search.rs` (session lookup),
`util.rs`, and `lib.rs` (orchestration and atomic write); CLI presentation in
`crates/jld-cli/src/convert.rs`. Covered by legacy Codex → Claude Code tests plus directory-
driven tests for Claude Code ↔ pi, Codex destination, unknown schema source→destination
adaptation, listing/dry-run/stdout/out-dir/force, and destination inference errors.

### Terminal UI (`tui/`)

`tui/` is a separate TypeScript app built with [`vercel-labs/tui`](https://github.com/vercel-labs/tui)
(Node 24+, runs directly with `node app.ts` or compiles natively with `npm run build`):

```sh
cargo build --release -p jld-cli
cd tui && npm ci && npm run build
./jld-tui
```

It is a keyboard-first **session picker and read-only conversation inspector** for configured
source catalogs (not the project-approved `jld recall` view):

- **Default screen** — one selection, one active query, one visible scope. Header: `JLD`,
  view, filtered/available counts and scope (`All sources`, `Here · name`, or a source name),
  plus a quiet `Refreshing…` or explicit `partial` indicator when relevant. Rows show title
  first (falling back to the first visible prompt, then “Untitled session”) and metadata second
  (local time · agent · colleague-safe directory basename with shortest distinguishing parent
  suffix on collisions · visible message count/branch only when known). Empty search groups by
  local calendar day (Today, Yesterday, unambiguous date, unknown last) with deterministic
  source/path tie-breaks; search preserves backend order with inline dates when results cross
  days. Headers are not focusable; selected row and metadata scroll together.
- **Search & summary** — the query input is focused at launch; placeholder is
  `Search titles and messages…` only when empty; long queries keep the caret visible. Phrase,
  `-exclusion` and AND semantics match the catalog search; positive terms get bold + underline
  in titles and excerpts and excluded terms are never highlighted. Empty query shows first
  prompt and last reply; search prioritises the matching excerpt then neighbouring/first/last
  turns, deduplicated and speaker-labelled, marks title-only/metadata-only matches honestly and
  states when terms span turns.
- **Responsive layout** — 120+ columns and 24+ rows: list left (~46%, min 48 columns) and
  conversation right (~54%) opened at the match/first prompt, search below the list. 80–119
  columns and 20+ rows: stacked list, search, up to three summary lines; 80×24 fits at least
  four two-line same-day rows plus query/summary/footer. 50–79 columns or 12–19 rows: compact
  list (time · agent metadata, one-line rows when tight, one summary line). Under 50 columns
  or 12 rows: minimal picker (input, one-line selection, Enter/F1/F4 Sources, no summary).
  Under 32×8: resize hint and `Ctrl+C` quit. Resizing preserves query, scope, selection and the
  inspected turn anchored by identity.
- **Inspect** — read-only conversation, full-screen on narrow screens and focused beside the
  list on wide screens. Header shows title, source and `Match N of M` (or title-only/no-message
  match). `↑↓/PageUp/PageDown/Home/End` scroll; `n/N` move between matching turns; `i` toggles
  metadata (path, ID, model, timestamps, source); `Ctrl+G` opens migration; `F1` contextual help;
  `Esc` restores the picker with the same selection and scroll position. The raw editor is never
  invoked by Inspect.
- **Scopes and sources** — `Tab`/`Shift+Tab` toggle the `Here` directory filter: sessions whose
  normalized `cwd` equals the startup working directory across the selected source(s); missing
  or unknown directories are excluded, source selection and query are preserved, and the toggle
  is hidden when no session matches. Here is a browsing filter, never an authorization boundary.
  `F4` opens the Sources drawer with All, names,
  directories and counts (arrows browse, Enter applies, Esc cancels). `F2` adds a source,
  `F3` removes a specific source after confirmation (on All it opens the drawer to choose);
  transcripts are never deleted. Sources and destination persist in
  `~/.config/jld-tui/sources.json` (respecting `$XDG_CONFIG_HOME` and `$JLD_TUI_CONFIG`); first
  run seeds existing standard directories.
- **Other actions** — `Ctrl+R` rename (format-aware), `Ctrl+O`/`Ctrl+E` raw transcript editor,
  `Ctrl+T` custom destination, `Ctrl+Y` copy path, `Ctrl+L` rebuild catalog, `F1` contextual
  scrollable help (same action definitions as the footer, including changed bindings and quit),
  `Esc` closes topmost overlay → exits Inspect → clears query/dismisses error → quits, `Ctrl+C`
  quits cleanly. Single-letter actions and plain `q` quit are retired; `Ctrl+M` is not migrate.
  `Ctrl+G` shows session, target agent and destination and requires a confirmation step before
  copying to Claude Code, pi, Codex or the custom directory; source files are never modified.
- **MCP stdio** — standalone `jld-mcp` (entry `tui/mcp/mcp-app.ts`; `node mcp/mcp-app.ts` from source)
  serves newline-delimited JSON-RPC 2.0 MCP on stdin/stdout without opening the TUI, sharing
  sources/config, catalog cache, query semantics, privacy-filtered reader and mutations with
  `jld-tui` (implemented in `mcp/server.ts`, reusing `tui/src` catalog/config/query modules; guide
  `mcp/README.md`).
  `jld-tui mcp` is not a subcommand and exits with a pointer to `jld-mcp`. Prompts:
  `find-session`, `recall-context`, `compare-sessions`, `migrate-session`, `catalog-health`
  (argument-validated templates that embed the matching resource and shared ground rules).
  Resources: `jld://sources`, template `jld://catalog{?query,source,here,cwd,limit,offset}` and
  `jld://session/{+path}/visible{?query,include_metadata,turn_offset,turn_limit}` (no raw
  resource; unknown URIs/prompts return `-32002`, subscriptions unsupported). Supports
  protocol versions 2025-06-18/2025-03-26/2024-11-05, `initialize`, `ping`, `tools/list`,
  `tools/call`, `notifications/cancelled` and structured + text results. Tools: `sources_list`,
  `sessions_search`, `sessions_inspect`, `sessions_path`, `sessions_rename`, `sessions_migrate`
  (`confirm`/`dry_run`), `sessions_raw_read`/`sessions_raw_write` (explicit `Ctrl+O` raw escape
  hatches with hidden-content warning; no shell/editor spawned), `sources_add`, `sources_remove`
  (`confirm`; files untouched), `destination_set` and `catalog_refresh`. Paths/IDs are validated
  against configured catalogs; raw writes are atomic and cache-invalidating; cancellation stops
  in-flight reads. `Here`/source selection are browsing filters, never a project authorization
  boundary, and this remains distinct from project-approved `jld recall`.
- **Catalog cache and reader** — the catalog is built once per source with
  `jld convert --source DIR --list --json --with-search-text` and cached in memory plus
  `~/.cache/jld-tui/catalog.json` (`$XDG_CACHE_HOME` / `$JLD_TUI_CACHE`, mode 0600). Warm cache
  renders immediately with a quiet `Refreshing…`; partial failures and failed background
  refreshes keep cached results usable with a persistent
  `Stale: <source>: <error> (Ctrl+L retry)` warning that clears only on recovery or removal;
  hard failures show an error state; out-of-order list/read responses are ignored by generation.
  The reader streams only the selected file asynchronously in 64 KiB chunks with a bounded LRU
  cache invalidated by mtime/size and source removal; small files keep all visible turns (up to
  4000 / 2 MiB), larger files scan the whole file and retain per-positive-clause evidence
  windows plus edges while labelling partial coverage in both summary and Inspect with accurate
  totals; lines up to 2 MiB parse across chunks and larger records are skipped to the next
  newline as unsupported size distinct from malformed JSON; obsolete reads are cancelled;
  malformed lines are skipped and reported. Hidden reasoning,
  system/developer messages, raw tool arguments/results, images, attachments and injected
  wrappers never appear in reader or summary output; tool calls collapse to names. Unsupported
  schemas and missing files have explicit fallbacks. Search never spawns a CLI process per
  keystroke.

`jld` discovery validates candidates with `jld convert --help` and skips stale binaries that
predate `convert`; it searches `--jld`, `$JLD_BIN`, the app/repo `target/{release,debug}/jld`
and `PATH`. `--source DIR` is repeatable so a disposable demo can be launched without editing
the config. Tests cover config, backend, query helpers, MCP stdio (fake and real catalog integration),
launcher help and `createTestApp` UI outcomes across 48×10–130×32 (`cd tui && npm test`;
`npm run check`; `npm run build`). Timings
and deterministic captures live in `bench-results/tui-picker-captures.md`; the measurement and
capture scripts are `tui/scripts/measure.ts` and `tui/scripts/capture.ts`.

On the CLI, `jld migrate` is a convenience alias for `jld convert`:
`jld migrate --from codex --to claude-code "query"`, `jld migrate --from claude-code --to pi "query"`,
`jld migrate --from pi --to codex "query"`, with optional `--source`/`--dest` overrides.

## Contents

- [Session recall (PRODUCT.SPEC P0)](#session-recall-productspec-p0) — `jld recall`, `jld context`, `jld project`, `jld demo`
- [Session conversion (schema-driven directory adaptation)](#session-conversion-schema-driven-directory-adaptation) — `jld convert`
1. [What JLD is and is not](#1-what-jld-is-and-is-not)
2. [Installation and build](#2-installation-and-build)
3. [A reproducible demo corpus](#3-a-reproducible-demo-corpus)
4. [Core concepts and terminology](#4-core-concepts-and-terminology)
5. [Records: what gets indexed](#5-records-what-gets-indexed)
6. [The schema](#6-the-schema)
7. [Text search](#7-text-search)
8. [Typed filters (`--where`)](#8-typed-filters---where)
9. [Datetime fields](#9-datetime-fields)
10. [CLI reference](#10-cli-reference)
11. [Output formats, `--explain` and exit codes](#11-output-formats---explain-and-exit-codes)
12. [Keeping the index fresh: the update algorithm](#12-keeping-the-index-fresh-the-update-algorithm)
13. [Storage architecture](#13-storage-architecture)
14. [Query execution](#14-query-execution)
15. [The ingestion pipeline](#15-the-ingestion-pipeline)
16. [Merges and compaction](#16-merges-and-compaction)
17. [Concurrency and crash safety](#17-concurrency-and-crash-safety)
18. [Performance and tuning](#18-performance-and-tuning)
19. [Configuration and environment variables](#19-configuration-and-environment-variables)
20. [Using JLD as a Rust library](#20-using-jld-as-a-rust-library)
21. [Tooling: generator, reference scanner, benchmarks](#21-tooling-generator-reference-scanner-benchmarks)
22. [Testing, fuzzing and CI](#22-testing-fuzzing-and-ci)
23. [Repository layout](#23-repository-layout)
24. [Recipes for scripts and agents](#24-recipes-for-scripts-and-agents)
25. [Troubleshooting](#25-troubleshooting)
26. [Limitations, deviations and non-goals](#26-limitations-deviations-and-non-goals)
27. [Glossary](#27-glossary)

---

## 1. What JLD is and is not

### The problem it solves

A JSON Lines file is a sequence of independent JSON objects, one per line — the format of
application logs, analytics events, LLM transcripts and agent session stores. To ask a
question of such data you normally *scan*: `jq`, a streaming parser, `rg`. Every question
re-reads every byte, and none of those tools can express *typed* predicates (`"status":500`
the number, not `"500"` the string) or scope a match to a nesting level.

JLD reads each file once, builds an inverted index with typed columns, and from then on a
question costs microseconds to a few milliseconds. On the project's 10-million-record,
9.5 GiB benchmark corpus a query that takes a schema-aware streaming scanner 3 seconds or
`rg` 140 ms takes JLD **5 ms**; a unique keyword lookup is **0.006 ms** warm.

### Design goals

| Goal | How JLD meets it |
| --- | --- |
| Search, don't scan | Tantivy inverted index + typed fast columns; BM25 ranking; filters as non-scoring constraints applied **before** top-K |
| One line = one record with a stable ID | Reversible URL-safe ID encoding `(collection uuid, path, generation, byte offset)`; decoding touches no file |
| Never block readers | Snapshot reads: an open reader is pinned to one commit and is unaffected by updates or compaction |
| Atomic updates | Readers see the complete old or the complete new snapshot even if the writer is `kill -9`ed mid-commit |
| Trust nothing racy | Change detection trusts only fine-grained, non-racy mtimes; otherwise the file is hashed in the same pass as indexing; `--verify` re-hashes everything |
| Strict types | `"500"` never matches an integer field; a mistyped value is counted and skipped, never coerced |
| Model-free | No LLM, no embeddings, no network, no daemon (unlike its inspiration, qmd) |
| Cheap to operate | One binary; data under `$XDG_CACHE_HOME/jld`, definitions under `$XDG_CONFIG_HOME/jld`; `cron`-able updates |

### Non-goals (v1)

* No LLM query expansion, embeddings, reranking, MCP server, context tree or chunking.
* No mutation of records: updates add; replaced/removed records are deleted, never edited in place.
* No stemming, fuzzy matching, wildcards in *text* queries (`*` is only meaningful in JSON Pointers), or regular expressions.
* No full-text filter on text fields: a pointer declared only as `text` cannot be filtered on.

### License

PolyForm Noncommercial 1.0.0 — free for personal, research, education, nonprofit and
government use; commercial use requires a separate license from the author. Dependencies are
permissively licensed (`cargo deny check licenses` passes).

---

## 2. Installation and build

### Requirements

* **Rust 1.88 or newer** (stable; `rust-toolchain.toml` pins `stable` with `rustfmt` and `clippy`).
* **A C compiler** — the `zstd-sys` dependency bundles and compiles zstd's C sources.
* Linux. The code also targets macOS (Unix `dev`/`ino`/`mtime`, `flock`), but the macOS CI job
  and the macOS release builds are disabled for now, so macOS is not currently verified
  ([§22](#22-testing-fuzzing-and-ci)).

### Build from a checkout

```sh
cargo build --release                 # → target/release/jld
export PATH="$PWD/target/release:$PATH"
jld --version                         # jld 0.1.0

# or install into ~/.cargo/bin
cargo install --locked --path crates/jld-cli
```

### Nix

```sh
nix build            # flake provided; result/bin/jld
nix develop          # rustup, cargo-fuzz, rust-analyzer, clippy, cargo-deny
```

### Prebuilt archives

Download the archive for your platform (currently Linux `x86_64-unknown-linux-musl` only; the
macOS archives are not built for now) and `SHA256SUMS` from the GitHub releases page, verify,
and put `jld` on your `PATH`:

```sh
shasum -a 256 --check --ignore-missing SHA256SUMS
```

### Build profile

The release profile is `opt-level = 3`, `lto = "thin"`, `codegen-units = 4`, `panic = "unwind"`.
The dev profile optimises dependencies (`opt-level = 3` for `*`) so tests and examples run fast.
Key dependencies: `tantivy 0.27` (mmap, lz4/zstd compression), `blake3`, `serde`/`serde_json`
(`preserve_order`, `float_roundtrip`), `clap 4`, `lz4_flex`, `zstd`, `memmap2`, `directories`,
`globset`, `fs2`, `toml`, `base64`, `uuid`.

---

## 3. A reproducible demo corpus

Every transcript in this document comes from the following fixture. It is deliberately
imperfect — a CRLF file, a blank line, an invalid line, `"500"` as a string, an emoji,
nested objects, an NDJSON transcript with array-of-parts content, a key containing `/`, ISO
timestamps and an epoch timestamp.

```sh
D=~/jld-demo; rm -rf "$D"; mkdir -p "$D/logs/2024" "$D/logs/2025" "$D/events"
export XDG_CONFIG_HOME="$D/xdg/config" XDG_CACHE_HOME="$D/xdg/cache"   # keep the demo self-contained

printf '%s\n' \
'{"ts":1734130800,"level":"INFO","service":"api","status":200,"req":{"method":"GET","path":"/v1/users/42"},"latency_ms":12,"msg":"request completed for user 42","trace":"tr-0001","user_id":42}' \
'{"ts":1734130801,"level":"ERROR","service":"api","status":504,"req":{"method":"POST","path":"/v1/orders"},"latency_ms":5001,"msg":"upstream timeout calling payments after 3 retries","trace":"tr-0002","user_id":7}' \
'{"ts":1734130802,"level":"ERROR","service":"api","status":500,"req":{"method":"GET","path":"/v1/users/99"},"latency_ms":3,"msg":"NullPointer in UserService.remove","trace":"tr-0003","user_id":7}' \
'{"ts":1734130803,"level":"INFO","service":"web","status":200,"req":{"method":"GET","path":"/"},"latency_ms":5,"msg":"index served","trace":"tr-0004","user_id":99}' \
'{"ts":1734130804,"level":"WARN","service":"api","status":201,"req":{"method":"POST","path":"/v1/orders"},"latency_ms":95,"msg":"order created 🎉 for user 42","trace":"tr-0005","user_id":42}' \
'{"ts":1734130805,"level":"ERROR","service":"api","status":502,"req":{"method":"GET","path":"/v1/orders"},"latency_ms":2000,"msg":"upstream timeout: payments did not respond","trace":"tr-0006","user_id":42}' \
'{"ts":1734130806,"level":"INFO","service":"db","status":200,"req":{"method":"GET","path":"/v1/users/7"},"latency_ms":45,"msg":"upstream timeout recovered by retry","trace":"tr-0007","user_id":7}' \
> "$D/logs/2024/app-0001.jsonl"

printf '%s\r\n' \
'{"ts":1734217200,"level":"INFO","service":"web","status":200,"req":{"method":"GET","path":"/"},"latency_ms":7,"msg":"health check ok","trace":"tr-1001","user_id":0}' \
'' \
'{"ts":1734217201,"level":"WARN","service":"payments","status":503,"req":{"method":"POST","path":"/charge"},"latency_ms":5000,"msg":"circuit breaker open: upstream timeout","trace":"tr-1002","user_id":42}' \
'{"ts":1734217202,"level":"ERROR","service":"db","status":500,"req":{"method":"GET","path":"/v1/users/42"},"latency_ms":12,"msg":"deadlock detected, retrying","trace":"tr-1003","user_id":42}' \
'{"ts":1734217203,"level":"ERROR",service:"api","status":500}' \
'{"ts":1734217204,"level":"INFO","service":"api","status":"500","req":{"method":"GET","path":"/v1/users/42"},"latency_ms":8,"msg":"status as a string","trace":"tr-1004","user_id":42}' \
'{"ts":1734217205,"level":"INFO","service":"api","status":200,"req":{"method":"GET","path":"/v1/users/42"},"latency_ms":8,"msg":"ok","trace":"tr-1005","user_id":42}' \
> "$D/logs/2025/app-0002.jsonl"

printf '%s\n' \
'{"timestamp":"2026-12-14T10:15:00Z","type":"message","role":"assistant","model":"glm-5","message":{"role":"assistant","content":[{"type":"text","text":"Use an inverted index such as Tantivy."},{"type":"toolCall","name":"bash","input":{"command":"cargo build"}}]},"cwd":"/home/me/project","ab/test":"variant-b","usage":{"input":10,"output":5,"totalTokens":15}}' \
'{"timestamp":"2026-12-14T10:16:30.250+02:00","type":"message","role":"user","message":{"role":"user","content":[{"type":"text","text":"What about typed filters and multi-agent setups?"}]},"cwd":"/home/me/project","ab/test":"variant-a","usage":{"input":30,"output":1,"totalTokens":31}}' \
'{"timestamp":"2026-12-15T09:00:00Z","type":"tool_result","role":"tool","message":{"role":"tool","content":[{"type":"text","text":"Finished dev [unoptimized] in 0.61s"},{"type":"text","text":"multi-agent orchestration notes"}]},"cwd":"/home/me/other","ab/test":"variant-b","usage":{"input":0,"output":0,"totalTokens":0}}' \
'{"timestamp":1797292800000,"type":"summary","message":{"summary":"session with 日本語 text"},"cwd":"/home/me/other","ab/test":"variant-b"}' \
> "$D/events/session-001.ndjson"

cat > "$D/logs.toml" <<'EOF'
include = ["**/*.jsonl", "**/*.ndjson"]
mode = "mutable"
text = [{ path = "/msg", boost = 2.0 }]
keyword = ["/service", "/trace", "/level", "/req/path"]
integer = ["/ts", "/status", "/latency_ms", "/user_id"]
boolean = []
EOF

cat > "$D/sessions.toml" <<'EOF'
include = ["**/*.ndjson"]
text = [
  { path = "/message/content/*/text", boost = 2.0 },
  { path = "/message/summary", boost = 1.0 },
]
keyword = ["/type", "/message/role", "/message/content/*/type", "/message/content/*/name", "/model", "/cwd", "/ab~1test"]
integer = ["/message/usage/input", "/message/usage/output", "/message/usage/totalTokens"]
datetime = ["/timestamp"]
boolean = []
EOF
```

Register and index both collections:

```console
$ jld collection add logs ~/jld-demo/logs --schema ~/jld-demo/logs.toml
added logs (/home/you/jld-demo/logs); run `jld update -c logs` to index it

$ jld update -c logs
update 1: files 2 (2 added, 0 unchanged), records 12 live (+12), 1 skipped line, 1 field error, 0.01 s, 2.3 KiB read
2025/app-0002.jsonl:5:564: invalid_json: key must be a string at line 1 column 34
field errors (value skipped, record still indexed):
  /status: type_mismatch ×1 — value has another type than the schema declares (strings are never coerced to numbers)
[exit 5]

$ jld collection add sessions ~/jld-demo/events --schema ~/jld-demo/sessions.toml
added sessions (/home/you/jld-demo/events); run `jld update -c sessions` to index it

$ jld update -c sessions
update 1: files 1 (1 added, 0 unchanged), records 4 live (+4), 0 skipped lines, 0.01 s, 1.1 KiB read
```

The first `update` is a miniature of the whole ingestion model:

* **12 records indexed.** The CRLF file and the emoji went in fine. Line 2 of `app-0002.jsonl`
  is blank: counted in line numbers, not indexed, not an error.
* **Line 5 is invalid JSON** (`service` is not quoted) → skipped, reported with path, line and
  byte offset. Everything else in the file was indexed.
* **Line 6 has `"status": "500"`** but `/status` is an integer field → that *value* is skipped,
  the record is still indexed and searchable by its other fields. Strings are never coerced.
* **Exit code 5** means "the update succeeded, but some lines were skipped". It is a notice,
  not a failure. (A field error *alone* is exit 0 — see [§11.3](#113-exit-codes).)

---

## 4. Core concepts and terminology

| Term | Meaning |
| --- | --- |
| **Collection** | A named directory tree of JSONL files plus its index. One root, one schema, one index. Identified by name (1–64 chars of `[A-Za-z0-9._-]`, not starting with `.`) and by a random UUID. |
| **Root** | The directory a collection indexes. Stored canonical and absolute. |
| **Schema** | A TOML document declaring which files to index (`include`), the `mode`, and which JSON Pointers are text / keyword / integer / boolean / datetime, plus two storage knobs. Copied into the collection; fingerprinted into the index. |
| **Record** | One physical line of a file, minus its `LF`/`CRLF` delimiter, whose bytes are a UTF-8 JSON object. The unit of indexing, retrieval and identification. |
| **ID** | An opaque, reversible string encoding `(collection uuid, relative path, file generation, byte offset)`. Stable across appends and compaction; invalidated by replacing the file. |
| **Generation** (of a collection) | A self-contained on-disk index directory `g-<n>/`. `rebuild --schema` creates a sibling generation and switches the `CURRENT` pointer atomically. |
| **Generation** (of a file) | A per-file counter, `1` when first indexed, `+1` on every replacement. Part of every record ID. |
| **Snapshot** | A pinned, consistent pair of (engine commit, manifest). Readers open one and never see it change. `status` reports the current snapshot's `update_id`. |
| **Update** | One atomic snapshot transition: discover files, decide a plan per file, index, publish. One writer at a time per collection. |
| **Manifest** | Immutable JSON describing one snapshot: the file table (identity, size, mtime, digest, checkpoint, error counters), schema fingerprint, analyzer/index format versions, payload bookkeeping. Written and fsynced *before* the commit that references it. |
| **Payload** | The original bytes of every record, stored once in compressed blocks, separate from the inverted index. Fetched only for results that need it. |
| **Segment** | A Tantivy index unit produced by a commit or a merge. Searches run per segment and are merged. |
| **Pending tail** | In `append-only` mode, the bytes after the last complete line of a file; left on disk until the next update. |
| **Field error** | A value that could not be indexed for a declared pointer (wrong type, out of range, oversized term). Counted; the record is still indexed. |
| **Record error** | A line that is not a valid record (invalid JSON, not an object, duplicate key, too deep, not UTF-8, oversized). Counted and skipped. |

### Where things live

```text
$XDG_CONFIG_HOME/jld/                 (fallback ~/.config/jld)   — the registry
  collections/<name>.toml             name, uuid, root, created
  schemas/<name>.toml                 human-readable copy of the schema in use

$XDG_CACHE_HOME/jld/<uuid>/           (fallback ~/.cache/jld)    — one collection
  collection.toml                     uuid, created
  CURRENT                             "g-0\n" — names the active generation
  writer.lock                         flock'd exclusively by update/compact/rebuild
  g-<n>/                              one self-contained generation
    schema.toml                       the schema this generation was built with
    index/                           Tantivy directory (meta.json, .managed.json, <uuid>.{term,pos,idx,fast,fieldnorm,store})
    manifests/m-<update_id:012>.json  one immutable manifest per snapshot
    payload/p-<update_id:012>.dat     compressed blocks (LZ4 raw blocks or zstd)
    payload/p-<update_id:012>.idx     24 bytes per block: raw_size ‖ offset ‖ compressed_size (u64 LE)
    payload/p-<update_id:012>.current generation number after compaction (absent = 0)
```

Both trees are created owner-only (`0700`). `XDG_*_HOME` is honoured on every platform when
absolute; otherwise the platform defaults (`~/Library/…` on macOS) apply.

```console
$ jld collection list
logs      /home/you/jld-demo/logs     8c4437f34e304396a8ddd868960fa1ad  2  12
sessions  /home/you/jld-demo/events   5cb12b8e317a438095986844f3df8ac5  1  4
```

A collection may be addressed by **name or UUID** in every `-c/--collection` argument.

---

## 5. Records: what gets indexed

### 5.1 Framing

A file is a byte stream split into **physical lines** on `LF`. A `CRLF` is accepted and the
`CR` is stripped. Every line has a 1-based **line number** (blank lines count) and a 0-based
**byte offset** of its first byte.

| Line kind | Indexed? | Counted as | Notes |
| --- | --- | --- | --- |
| JSON object | yes | record | Surrounding whitespace is fine. |
| Empty or whitespace-only | no | `blank_lines` | Not an error. Counted in line numbers. |
| Invalid JSON, non-object root, duplicate key, depth > 128, invalid UTF-8 | no | `skipped_lines`, `record_errors[<kind>]` | Reported as `path:line:offset: <kind>: <message>`. |
| Longer than 8 MiB | no | `skipped_lines`, `record_errors[oversized_line]` | **Drained** without being retained, so a corrupt multi-gigabyte line costs bounded memory. |
| Final line without `LF`, `mode = "mutable"` | yes | record | |
| Final line without `LF`, `mode = "append-only"` | not yet | pending tail | Picked up whole by a later update once terminated. |

Line numbers are *physical*: in the fixture, `2025/app-0002.jsonl` line 2 is blank and line 5
is invalid, so `get` on those lines fails while lines 1, 3, 4, 6, 7 resolve.

### 5.2 Validation rules (`jld_core::record`)

* The root must be a JSON **object** (`not_an_object` otherwise).
* **Duplicate keys** in any object are rejected (`duplicate_key`), comparing *decoded* content,
  so `{"a":1,"\u0061":2}` is a duplicate. Objects with more than 32 keys switch to a hash set
  for the check so a hostile line cannot cause quadratic work.
* Nesting deeper than **128** is rejected (`too_deep`); the limit counts arrays and objects.
* Numbers: integers that fit `i64` are integers; non-negative integers above `i64::MAX` are
  kept as `UInt` and are a field error for integer/datetime fields; floats are never integers.

### 5.3 Field extraction with JSON Pointers

Every `path` in a schema and every `--where` pointer is a **JSON Pointer** (RFC 6901) with one
extension: a `*` token.

| Pointer | Selects |
| --- | --- |
| `/a/b` | the value at `a → b` |
| `/a~1b` | the key `a/b` (`~1` = `/`) |
| `/a~0b` | the key `a~b` (`~0` = `~`) |
| `/tags` where `tags` is an **array of scalars** | every scalar element, as independent values, in order |
| `/tags` where `tags` is an array of objects | nothing (objects contribute nothing) |
| `/x` where `x` is `null` or missing | nothing |
| `/message/content/*/text` | the `text` of **every element** of the `content` array — the shape of LLM transcripts |
| `/attrs/*` | every value of the object `attrs` (wildcard fans out over objects too) |
| `/message/content/0/*` | every value of the first content part |
| `""` (empty) | the root object itself |

A pointer with a malformed escape (`~2`) or without a leading `/` is a schema or filter
**usage error** (exit 2).

### 5.4 Type rules (`jld_core::record::extract`)

For every declared pointer, each value produced by the pointer is converted:

| Declaration | Accepted | Rejected with… |
| --- | --- | --- |
| `text` | strings | `type_mismatch` |
| `keyword` | strings up to 512 bytes | `type_mismatch`; `oversized_term` for longer values |
| `integer` | `i64` | `type_mismatch` (string, bool, float, null); `integer_out_of_range` (`> i64::MAX`) |
| `boolean` | `true`/`false` | `type_mismatch` |
| `datetime` | `i64` (taken as **epoch milliseconds**) or an RFC 3339 **string** (parsed to epoch ms) | `type_mismatch` (incl. a string that is not a timestamp); `integer_out_of_range` |

A rejected value is omitted **for that pointer only**; the record is still indexed with its
other values. Text values containing a single token longer than 512 bytes are also a counted
`oversized_term` (this is what happens to base64 blobs inside transcripts).

### 5.5 Error taxonomy and what they mean operationally

```text
record_errors:  not_utf8 · invalid_json · not_an_object · duplicate_key · too_deep · oversized_line
field_errors:   type_mismatch · integer_out_of_range · oversized_term
```

* Record errors **skip the line** → `skipped_lines > 0` → the update reports them and exits **5**.
* Field errors skip a **value** → reported under `field errors (value skipped, record still
  indexed)` with the exact pointer → exit **0**.
* At most **20** per-line reports are printed per update (`… and N more errors not shown`); the
  counters are always complete.
* `--strict` turns either kind into a failure: the whole update aborts **before committing** and
  the previous snapshot stays in place (exit 4). `--strict` only inspects files that are actually
  (re-)indexed in that run — an unchanged file carried forward is not re-read.

---

## 6. The schema

### 6.1 Reference

```toml
include  = ["**/*.jsonl", "**/*.ndjson"]   # globs relative to the root; default shown
mode     = "mutable"                        # or "append-only"

text     = [{ path = "/message", boost = 2.0 }]   # full text, ranked; boost: finite, > 0, default 1.0
keyword  = ["/service", "/trace"]                  # exact, case-sensitive, not tokenised
integer  = ["/ts", "/status"]                      # i64; equality and ranges
boolean  = ["/isError"]                            # equality
datetime = ["/timestamp"]                          # ISO-8601 string OR epoch-ms integer → epoch ms

payload_codec      = "lz4"     # "lz4" (default) | "zstd" — storage knob
payload_block_bytes = 65536    # 16 KiB … 64 MiB, default 64 KiB — storage knob
```

Rules:

* Unknown keys are rejected (`deny_unknown_fields`). Typos like `bost` fail at parse time.
* A pointer must be well-formed and may appear **once per list**; it may appear in **several**
  lists (e.g. both `text` and `keyword`).
* `boost` must be a finite number `> 0`.
* `include` patterns must be non-empty. They are gitignore-style globs (`globset` with
  `literal_separator`): `*` and `?` do not cross `/`, `**` does.
* Empty `include` means `["**/*.jsonl", "**/*.ndjson"]`.
* The schema is copied into `$XDG_CONFIG_HOME/jld/schemas/<name>.toml` and into each
  generation's `schema.toml`. `jld collection show NAME` prints it.

### 6.2 The default schema (no `--schema`)

Without a schema file every **string leaf** of every record (depth-first, document order,
array elements addressed as `/tags/0`) is indexed into one shared text field `t:*` with boost
1.0. No typed filters are available.

```console
$ jld collection add chat ~/jld-demo/chat          # no --schema
$ jld update -c chat
update 1: files 1 (1 added, 0 unchanged), records 3 live (+3), 0 skipped lines, 0.01 s, 446 B read
$ jld search -c chat 'inverted index'
conversations.jsonl:2  2.081  {"ts":1734130020,"session":"s-alpha","turn":2,"role":"assistant","content":"Use an inverted index such as Tantivy and index each line as a document.","model":"glm-5","tokens":22}
$ jld collection show chat | sed -n 4,5p
include: **/*.jsonl, **/*.ndjson
text fields: (all strings)
$ jld search -c chat --where '/role="user"'
jld: error: field "/role" is not declared as a filterable keyword field (declared: nothing)
```

The default schema is fine for exploring; add a schema as soon as you want filters, boosts,
or a smaller, faster index.

### 6.3 The fingerprint

`Schema::fingerprint()` is a BLAKE3 digest over the index-format version, analyzer version,
`mode`, the effective `include` patterns, and every pointer/boost in every list. It is stored in
every manifest. Consequences:

* Spelling out the default `include` does not change the fingerprint.
* The two storage knobs (`payload_codec`, `payload_block_bytes`) are **not** part of it: changing
  them needs a `rebuild` to take effect for existing data but does not make the collection
  incompatible.
* `update` refuses to run if the manifest's fingerprint differs from the generation's schema
  (`index format is incompatible …; run jld rebuild`). Changing a schema therefore means
  `jld rebuild -c NAME --schema FILE`.

### 6.4 Schema examples

**Application logs** (the `logs` collection above): nested request path as a keyword, latencies
and statuses as integers for range filters, message as boosted text.

**NDJSON with a key containing `/`:**

```toml
include = ["**/*.ndjson"]
keyword = ["/ab~1test"]        # the key "ab/test"
```

```console
$ jld search -c sessions --where '/ab~1test="variant-a"' --raw
{"timestamp":"2026-12-14T10:16:30.250+02:00","type":"message","role":"user","message":{"role":"user","content":[{"type":"text","text":"What about typed filters and multi-agent setups?"}]},"cwd":"/home/me/project","ab/test":"variant-a","usage":{"input":30,"output":1,"totalTokens":31}}
```

**LLM transcripts (array-of-parts content)** — the `sessions` collection above. The wildcard
pointer `/message/content/*/text` selects the text of every content part regardless of the
part's position or siblings:

```console
$ jld search -c sessions --where '/message/content/*/name="bash"' --raw
{"timestamp":"2026-12-14T10:15:00Z","type":"message","role":"assistant","model":"glm-5","message":{"role":"assistant","content":[{"type":"text","text":"Use an inverted index such as Tantivy."},{"type":"toolCall","name":"bash","input":{"command":"cargo build"}}]},"cwd":"/home/me/project","ab/test":"variant-b","usage":{"input":10,"output":5,"totalTokens":15}}

$ jld search -c sessions --where '/message/content/*/type="text"' --where '/cwd="/home/me/other"' --ids
1.XLErjjF6Q4CVmGhE89-KxQ.c2Vzc2lvbi0wMDEubmRqc29u.AAAAAQAAAAAAAAKF
```

**Append-only live log:**

```toml
include = ["**/*.jsonl"]
mode = "append-only"
text = [{ path = "/msg", boost = 1.0 }]
keyword = ["/service"]
integer = ["/ts"]
```

**Claude Code sessions** (ISO-8601 timestamps, tool results as string *or* list of blocks):

```toml
include = ["**/*.jsonl"]
text = [
  { path = "/message/content/*/text", boost = 2.0 },
  { path = "/message/content/*/thinking", boost = 0.5 },
  { path = "/message/content", boost = 1.5 },                  # prompts that are a plain string
  { path = "/message/content/*/content", boost = 0.3 },         # tool results: string form
  { path = "/message/content/*/content/*/text", boost = 0.3 },  # tool results: block form
]
keyword = ["/type", "/message/role", "/message/content/*/type", "/message/content/*/name",
           "/message/model", "/cwd", "/gitBranch", "/version"]
integer = ["/message/usage/input_tokens", "/message/usage/output_tokens",
           "/message/usage/cache_read_input_tokens"]
datetime = ["/timestamp"]
boolean = ["/isSidechain"]
```

### 6.5 Validating a schema by hand

```console
$ cat > bad.toml <<'EOF'
text = [{ path = "/a", bost = 1.0 }]
EOF
$ jld collection add x ./dir --schema bad.toml
jld: error: schema is not valid TOML: TOML parse error at line 1, column 18 … unknown field `bost`   [exit 2]

$ printf 'text = [{ path = "/a", boost = 0 }]\n' > bad.toml
$ jld collection add x ./dir --schema bad.toml
jld: error: text: boost of "/a" must be a finite number greater than 0 (got 0)                 [exit 2]

$ printf 'integer = ["/a", "/a"]\n' > bad.toml
$ jld collection add x ./dir --schema bad.toml
jld: error: integer: duplicate pointer "/a"                                                     [exit 2]

$ printf 'keyword = ["a"]\n' > bad.toml
$ jld collection add x ./dir --schema bad.toml
jld: error: keyword: invalid JSON Pointer "a": must be empty or start with '/'                 [exit 2]
```

---

## 7. Text search

### 7.1 Tokenisation

The same analyzer runs at index and query time (`ANALYZER_VERSION = 1`, recorded in manifests):

* Tokens are maximal runs of **Unicode alphanumeric** characters (`char::is_alphanumeric`).
  Everything else is a separator: `multi-agent` → `multi agent`, `2026.4.10` → `2026 4 10`,
  `src/lib/i18n.ts` → `src lib i18n ts`, `🎉` → nothing, `日本語` → one token.
* Lowercased with the **per-character** Unicode lowercase mapping (no context-sensitive
  final-sigma rule, no `İ` special case beyond its natural mapping).
* **No stemming** (`running` ≠ `run`), **no stop words** (`the` is indexed).
* A single token longer than **512 bytes** (after lowercasing) is rejected: a field error at
  index time, a usage error in a query.
* A query may contain at most **64 tokens** (excluded tokens count).
* At index time Tantivy's `SimpleTokenizer + LowerCaser` is registered under the name `jld`;
  it splits on the same predicate and lowercases per character by design, so the two
  implementations agree (the differential test in `tools/corpus` asserts it end to end).

### 7.2 Query syntax

| You type | Meaning |
| --- | --- |
| `timeout error` | **AND**: records containing both words, anywhere in any text field |
| `"upstream timeout"` | **phrase**: the words adjacent, in that order, **inside one value** |
| `multi-agent`, `2026.4.10`, `src/lib/i18n.ts` | a word with separators becomes the **phrase** its tokens form |
| `-term`, `-"a b"` | **exclude** (AND NOT) |
| `"single"` | a one-token quoted phrase is just a term |
| `日本語`, `Ünïcödé` | Unicode tokens |

A phrase never bridges two values of one field: Tantivy inserts a one-position gap between
consecutive values, so `"orders payments"` does not match a record whose only text is the
two separate values `"orders"` and `"payments"`.

Rejected (exit 2): empty analyzed text; unmatched quotes; more than 64 tokens; a query made
**only** of exclusions.

```console
$ jld search -c logs timeout
2024/app-0001.jsonl:7  1.961  {"ts":1734130806,"level":"INFO","service":"db","status":200,…,"msg":"upstream timeout recovered by retry",…}
2025/app-0002.jsonl:3  1.961  {"ts":1734217201,"level":"WARN","service":"payments","status":503,…,"msg":"circuit breaker open: upstream timeout",…}
2024/app-0001.jsonl:6  1.798  {"ts":1734130805,"level":"ERROR","service":"api","status":502,…,"msg":"upstream timeout: payments did not respond",…}
2024/app-0001.jsonl:2  1.660  {"ts":1734130801,"level":"ERROR","service":"api","status":504,…,"msg":"upstream timeout calling payments after 3 retries",…}

$ jld search -c logs TIMEOUT -k 3                 # case-insensitive; -k caps the results
2024/app-0001.jsonl:7  1.961  …
2025/app-0002.jsonl:3  1.961  …
2024/app-0001.jsonl:6  1.798  …

$ jld search -c logs '"upstream timeout"'         # a phrase scores higher than its parts
2024/app-0001.jsonl:7  3.923  …
2025/app-0002.jsonl:3  3.923  …
2024/app-0001.jsonl:6  3.596  …
2024/app-0001.jsonl:2  3.320  …

$ jld search -c logs 'timeout -payments'          # AND timeout, NOT payments (quoted: QUERY is one argument)
2024/app-0001.jsonl:7  1.961  …upstream timeout recovered by retry…
2025/app-0002.jsonl:3  1.961  …circuit breaker open: upstream timeout…

$ jld search -c logs 'timeout -"upstream timeout"'  # (empty: every 'timeout' record also has the phrase)
$ jld search -c logs multi-agent                  # (empty in logs: the term lives in sessions)

$ jld search -c sessions multi-agent --raw        # a compound term is a phrase
{"timestamp":"2026-12-14T10:16:30.250+02:00",…,"text":"What about typed filters and multi-agent setups?"…}
{"timestamp":"2026-12-15T09:00:00Z",…,"text":"multi-agent orchestration notes"…}

$ jld search -c sessions 'filters -"multi agent"' --raw    # exclude the phrase, keep the rest
(no output — the only 'filters' record also contains 'multi-agent')

$ jld search -c logs -timeout
jld: error: query has only negated terms; add at least one term to match                 [exit 2]
$ jld search -c logs '"unclosed'
jld: error: unmatched double quote in query                                             [exit 2]
```

**`QUERY` is a single argument.** A multi-word query must be quoted, or the shell splits it
into several positionals and `jld` rejects the second one (exit 2) — whether or not it starts
with `-`:

```console
$ jld search -c logs timeout error
error: unexpected argument 'error' found

Usage: jld search [OPTIONS] --collection <NAME> [QUERY]
$ jld search -c logs timeout -payments
error: unexpected argument '-p' found

  tip: to pass '-p' as a value, use '-- -p'
$ jld search -c logs 'timeout error'               # one argument: fine (here: no record has both words, exit 0)
```

A single-word query that starts with `-` (such as `-timeout`) *is* accepted as the query —
and then rejected by the query parser, because a query made only of exclusions is an error.

### 7.3 How ranking works

* Each clause (term or phrase) becomes a **disjunction-max** over the text fields, each
  field's BM25 score multiplied by its `boost`: the clause's score is the **best** boosted
  field score (the `max` over fields).
* Clauses are ANDed in a boolean query, so scores **sum** over clauses.
* Tantivy's BM25 rewards rarer terms and shorter fields (a long message scores lower than a
  short one for the same term); `boost` is how you say "a hit in the title matters more".
* Filters never change the score: they are added as `BoostQuery(filter, 0.0)` must-clauses.
* Order of equal scores is deterministic: **score desc, then file number asc, then byte offset
  asc** (i.e. path order, then line order). Filter-only searches use the same order with score 0.
* Scores are snapshot-relative: purging deleted documents (`compact`) can shift them slightly
  because Tantivy counts deleted documents in its statistics until then. IDs, counts and filter
  results never change.

---

## 8. Typed filters (`--where`)

### 8.1 Grammar

```text
filter   := pointer ws* op ws* scalar
pointer  := json-quoted-string | (run of chars other than whitespace, '=', '<', '>', '"')
op       := '=' | '<=' | '>=' | '<' | '>'
scalar   := json-quoted-string | '-'? [0-9]+ | 'true' | 'false' | RFC 3339 timestamp (bare)
```

Filters are repeatable and **ANDed**. Each predicate independently requires that **at least one**
value of that pointer in the record satisfies it (there is no correlation between array
elements across predicates).

### 8.2 Binding to the schema

Validation happens **before anything is read**; there is never a fallback to scanning files.

| Literal | Targets a pointer declared as… | Operators allowed |
| --- | --- | --- |
| `"string"` | `keyword` — or `datetime` if the string is an RFC 3339 timestamp | `=` (and `< <= > >=` on datetime) |
| `123` | `integer`; `datetime` only if the pointer is **not** also an integer | `= < <= > >=` |
| `true` / `false` | `boolean` | `=` |
| bare `2026-12-14` | `datetime` | `= < <= > >=` |

Rejected at parse time: floats (`1.5`, `1e3`), `null`, bare words (`api`), out-of-`i64` integers,
`+5`, leading zeros, non-ASCII digits. Rejected at validation: undeclared pointers, literal
type ≠ declaration, `< <= > >=` on keyword or boolean fields.

### 8.3 Examples

```console
$ jld search -c logs timeout --where '/service="api"' --where '/status>=500'
2024/app-0001.jsonl:6  1.798  …"service":"api","status":502…"upstream timeout: payments did not respond"…
2024/app-0001.jsonl:2  1.660  …"service":"api","status":504…"upstream timeout calling payments after 3 retries"…

$ jld search -c logs --where '/level="ERROR"' --where '/latency_ms<50'      # filters alone: score 0.000
2024/app-0001.jsonl:3  0.000  …"level":"ERROR",…,"latency_ms":3,"msg":"NullPointer in UserService.remove"…
2025/app-0002.jsonl:4  0.000  …"level":"ERROR","service":"db","status":500,…,"latency_ms":12,…

$ jld search -c logs --where '/req/path="/v1/users/42"'                     # nested pointer, quoted value with slashes
2024/app-0001.jsonl:1  0.000  …
2025/app-0002.jsonl:4  0.000  …
2025/app-0002.jsonl:6  0.000  …
2025/app-0002.jsonl:7  0.000  …

$ jld search -c logs --where '/trace="tr-1005"' --raw                        # unique keyword: the fastest lookup
{"ts":1734217205,"level":"INFO","service":"api","status":200,"req":{"method":"GET","path":"/v1/users/42"},"latency_ms":8,"msg":"ok","trace":"tr-1005","user_id":42}

$ jld search -c logs --where '/user_id=42' --where '/status<300' -k 3
2024/app-0001.jsonl:1  0.000  …
2024/app-0001.jsonl:5  0.000  …
2025/app-0002.jsonl:7  0.000  …

$ jld count -c logs                                     # 12
$ jld count -c logs --where '/service="api"'            # 7
$ jld count -c logs --where '/status=500'               # 2   (the string "500" on line 6 does not count)
$ jld count -c logs --where '/ts>=1734130800' --where '/ts<1734130900'    # 7   a time window
```

A pointer containing operator characters or spaces is JSON-quoted: `"/a>=b"=5`, `"/weird key"=7`.

### 8.4 Error messages (all exit 2)

```console
$ jld search -c logs timeout --where '/status="500"'
jld: error: field "/status" is not declared as a filterable keyword field (declared: integer)

$ jld search -c logs timeout --where '/user_id=42' --where '/foo=1'
jld: error: field "/foo" is not declared as a filterable integer field (declared: nothing)

$ jld search -c logs --where '/service<5'
jld: error: field "/service" is not declared as a filterable integer field (declared: keyword)

$ jld search -c logs --where '/ok=true'
jld: error: field "/ok" is not declared as a filterable boolean field (declared: nothing)

$ jld search -c logs --where '/service<="x"'
jld: error: operator <= is not valid for field "/service" (keyword)

$ jld search -c logs timeout --where '/service=api'
jld: error: unsupported filter literal in "/service=api": expected a JSON-quoted string, an integer, an RFC 3339 timestamp, true or false
```

The last one is what the shell does to an unquoted `--where`: quote the **whole** argument.

### 8.5 How a filter executes

Each bound filter becomes a non-scoring query:

| Field kind | Operator | Query | Plan note (`--explain`) |
| --- | --- | --- | --- |
| keyword | `=` | exact term query | `… = "x" [keyword term]` |
| boolean | `=` | boolean term query | `… = true [boolean term]` |
| integer / datetime | `=` | i64 term query | `… = 500 [integer term]` / `[datetime term]` |
| integer / datetime | `< <= > >=` with **≤ 64 distinct values** in range | inverted-index range query | `[inverted range: N distinct values]` |
| integer / datetime | range with more values | fast-field column scan | `[column scan: N distinct values]` |

The planner counts distinct terms in the range across segments, stopping at 65, so the decision
is cheap and visible:

```console
$ jld search -c logs --where '/status>=500' --ids -k 5 --explain
…
  "plan": [ "/status >= 500 [inverted range: 5 distinct values]" ]

$ jld search -c logs --where '/ts>=1734130800' --where '/ts<1734130900' --ids -k 5 --explain
…
  "plan": [ "/ts >= 1734130800 [inverted range: 12 distinct values]",
            "/ts < 1734130900 [inverted range: 7 distinct values]" ]
```

On a 10M-record corpus a `/ts` window covering thousands of distinct values shows
`[column scan: …]` instead.

Because filters are **must**-clauses of the boolean query, they are evaluated *before* the
bounded top-K heap: 10,000 stronger text matches that fail a filter cannot crowd out the one
weak match that passes it.

---

## 9. Datetime fields

A `datetime` pointer accepts two spellings at ingestion and indexes the result as epoch
**milliseconds** in an `i64` column, so range filters work whichever way the data is spelled.

| In the data | Meaning |
| --- | --- |
| `1734130800` (integer) | epoch milliseconds, taken literally |
| `"2026-12-14T10:15:00Z"` | RFC 3339 → epoch ms |
| `"2026-12-14"` | bare date → midnight UTC |
| `"2026-12-14 10:15:00Z"` | a space may separate date and time |
| `"2026-12-14T10:16:30.250+02:00"` | offsets honoured; fractions truncated to ms |
| `"2026-12-31T23:59:60Z"` | leap second accepted (mapped to the next minute) |
| `"yesterday"`, `"14:49"`, `"2026-12-15T14:49:35"` (no offset) | **not** timestamps → `type_mismatch` |

Filter literals on a datetime field accept the same forms, quoted or bare:

```console
$ jld count -c sessions --where '/timestamp>=2026-12-14' --where '/timestamp<2026-12-15'
2
$ jld count -c sessions --where '/timestamp>=2026-12-14T10:00:00Z' --where '/timestamp<2026-12-14T12:00:00Z'
1
$ jld count -c sessions --where '/timestamp>=1797292800000'         # epoch ms, same as 2026-12-15
2
$ jld count -c sessions --where '/timestamp="2026-12-14T10:15:00Z"'  # equality on an instant
1
$ jld search -c sessions --where '/timestamp>=2026-12-15' --raw      # both spellings of the data match one filter
{"timestamp":"2026-12-15T09:00:00Z","type":"tool_result",…}
{"timestamp":1797292800000,"type":"summary",…}
$ jld count -c sessions --where '/timestamp>=yesterday'
jld: error: unsupported filter literal in "/timestamp>=yesterday": expected a JSON-quoted string, an integer, an RFC 3339 timestamp, true or false   [exit 2]
```

`collection metadata` shows a datetime field's range as ISO dates. If a pointer is declared
both `integer` and `datetime`, an integer literal uses the integer kind and a timestamp string
the datetime kind.

---

## 10. CLI reference

`jld <COMMAND>`. `-c/--collection NAME` accepts a name or a UUID for every command that
targets one.

### 10.1 `jld collection`

| Command | Effect | Exit |
| --- | --- | --- |
| `collection add NAME ROOT [--schema FILE]` | Validate the schema, canonicalise `ROOT`, mint a UUID, write the definition and schema copy, create an empty committed snapshot | 0; 2 for a bad name, a bad/missing schema file, or `NAME` already taken; 4 if `ROOT` cannot be resolved or is not a directory |
| `collection list` | `name⇥root⇥uuid⇥files⇥live records`, sorted by name; a broken collection prints `-` and a warning, never hides the others | 0 |
| `collection show NAME` | Definition, schema in use, and the `status` block | 0 |
| `collection metadata NAME [--limit N] [--json]` | Fields, types, coverage, distinct counts, min/max, top values — **from index statistics only** | 0 |
| `collection remove NAME` | Delete the definition, schema copy and all cached data. Source files are untouched | 0; 3 if unknown |
| `collection rename OLD NEW` | Rename; the UUID, index and record IDs are kept | 0; 2 if `NEW` exists |

```console
$ jld collection metadata logs --limit 3
records 12 in 2 files

/service  keyword  12 records  4 distinct
  api  7
  db   2
  web  2
  … 1 more value (see --limit)

/trace  keyword  12 records  12 distinct
  tr-0001  1
  tr-0002  1
  tr-0003  1
  … 9 more values (see --limit)

/level  keyword  12 records  3 distinct
  INFO   6
  ERROR  4
  WARN   2

/req/path  keyword  12 records  6 distinct
  /v1/users/42  4
  /v1/orders    3
  /             2
  … 3 more values (see --limit)

/ts  integer  12 records  12 distinct  min 1734130800  max 1734217205
  1734130800 (1)  1734130801 (1)  1734130802 (1)

/latency_ms  integer  12 records  10 distinct  min 3  max 5001
  8 (2)  12 (2)  3 (1)

/user_id  integer  12 records  4 distinct  min 0  max 99
  42 (7)  7 (3)  0 (1)

/status  integer  11 records  6 distinct  min 200  max 504
  200 (5)  500 (2)  201 (1)

/msg  text (boost 2.0)  12 records  39 distinct terms
  timeout (4)  upstream (4)  42 (2)
```

Read this as "what can I filter on, and with which values". `/status` has **11** records, not
12: the `"500"` string was skipped. Every count is a count of live records, not of values;
terms of replaced records are not shown until `compact` purges them. `--limit` (1–1000, default
10) caps values per field. `--json` emits the same as JSON (`text`, `keyword`, `integer`,
`datetime`, `boolean`, `records`).

`collection metadata` is also the quickest way to catch a wrong pointer: in the demo the
`/message/usage/*` integer pointers report `0 records` because `usage` is a sibling of
`message` in the fixture, not a child of it.

### 10.2 `jld update`

```text
jld update -c NAME [--verify] [--strict] [--threads N] [--json]
```

| Flag | Effect |
| --- | --- |
| `--verify` | Re-read and hash every committed file (mutable: whole file; append-only: every 1 MiB chunk of the committed prefix) and repair what differs. Counts `verified` / `repaired`. |
| `--strict` | Abort the whole update on the first invalid record **or** field error; nothing is committed; exit 4. |
| `--threads N` | Tantivy writer threads (0 = all CPUs, capped at 8). Parse workers are set with `JLD_PARSE_THREADS`. |
| `--json` | Print the full `UpdateReport` as JSON on stdout instead of the summary on stderr. |

Safe to run repeatedly (cron). Only files that are new, changed, removed or untrusted are read;
an unchanged, trusted file costs zero source bytes.

### 10.3 `jld search`

```text
jld search -c NAME [QUERY] [--where EXPR]... [--ids | --raw | --jsonl] [-k N] [--explain] [--after PATH:LINE|ID]
```

| Flag | Effect |
| --- | --- |
| `[QUERY]` | Free-text query ([§7](#7-text-search)); optional if at least one `--where` is given. |
| `--where EXPR` | Typed filter, repeatable, ANDed ([§8](#8-typed-filters---where)). |
| `--ids` | Print record IDs only. No payload block is ever read. |
| `--raw` | Print the original line bytes exactly, one per line. |
| `--jsonl` | Print one envelope per hit: `{"id","path","line","offset","score","record"}`. |
| `-k/--limit N` | 1–1000 results, default 10. |
| `--explain` | Print the plan, timings and counters as JSON on **stderr** after the results. |
| `--after X` | Resume a **filter-only** search just past a record (`PATH:LINE` or an ID). |

`--ids`, `--raw`, `--jsonl` are mutually exclusive. `QUERY` is **one** argument: quote a
multi-word query (`'timeout error'`, `'merge -tantivy'`), otherwise the shell splits it into
several positionals and the second is rejected. A single-word query may start with `-`
(`-timeout`). Stdout is pipe-tolerant: `jld search … | head -1` exits cleanly.

### 10.4 `jld get`

```text
jld get -c NAME <ID|PATH:LINE> [--raw]
```

Prints one original record. `PATH` is relative to the root and `LINE` is the 1-based physical
line. `--raw` is accepted for symmetry and is the default behaviour. Exit 3 if there is no
record there (blank/invalid line, unknown path, stale ID) or the ID belongs to another
collection.

### 10.5 `jld multi-get`

```text
jld multi-get -c NAME <SPEC>... [--raw | --jsonl] [--lines N] [--max-bytes N]
```

Each `SPEC` (comma-separated or repeated) is one of:

| Spec | Meaning |
| --- | --- |
| `ID` | a record ID from `search --ids` |
| `PATH:LINE` | the record at a 1-based line |
| `PATH:FROM:COUNT` | the first `COUNT` **records** (not lines) at or after line `FROM` |
| `PATH:FROM:` | like above with `COUNT` = `--lines` |
| `PATH` | the first `--lines` records of the file |

`PATH` may contain `*`/`?` (same glob rules as `include`; only `**` crosses `/`) and selects
every matching indexed file in path order. Numbers are split off from the **right**, so a
path may contain colons. `--lines` (1–1000, default 10) is the default `COUNT`; `--max-bytes`
(default 10 MiB) skips **whole-file** specs (bare paths and globs) whose indexed size exceeds
it, with a warning — an explicit `PATH:LINE` or `PATH:FROM:COUNT` is never skipped. A spec
without records is reported on stderr as `not found: SPEC` and the exit code stays 0.

```console
$ jld multi-get -c logs 2024/app-0001.jsonl:1:3 --raw
{"ts":1734130800,…"trace":"tr-0001"…}
{"ts":1734130801,…"trace":"tr-0002"…}
{"ts":1734130802,…"trace":"tr-0003"…}

$ jld multi-get -c logs '2025/app-000*.jsonl:1' --lines 1          # default format: path:line⇥preview
2025/app-0002.jsonl:1	{"ts":1734217200,"level":"INFO","service":"web",…"msg":"health check ok",…}

$ jld multi-get -c logs '2024/*.jsonl:2:2' --jsonl                  # score is null: these were not ranked
{"id":"1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAADA","path":"2024/app-0001.jsonl","line":2,"offset":192,"score":null,"record":{…}}
{"id":"1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAAGV","path":"2024/app-0001.jsonl","line":3,"offset":405,"score":null,"record":{…}}

$ jld multi-get -c logs nope.jsonl:1 1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAASJ --raw
not found: nope.jsonl:1
{"ts":1734130806,"level":"INFO","service":"db",…"msg":"upstream timeout recovered by retry",…}        [exit 0]

$ jld multi-get -c logs 2025/app-0002.jsonl --lines 2 --max-bytes 500
jld: warning: skipped 2025/app-0002.jsonl: 974 bytes is over --max-bytes 500

$ jld multi-get -c logs 2024/app-0001.jsonl:1:0
jld: error: 2024/app-0001.jsonl:1:0: COUNT must be between 1 and 1000                   [exit 2]
```

`COUNT` counts records: blank and invalid lines are passed over, so `app-0002.jsonl:1:2`
returns lines 1 and 3.

### 10.6 `jld count`

```text
jld count -c NAME [--where EXPR]...
```

Prints one number: the records matching every filter (all records with no filter). No heap,
no payload, no ranking — the cheapest way to aggregate.

### 10.7 `jld status`

```text
jld status -c NAME [--json]
```

```console
$ jld status -c logs
uuid: 8c4437f34e304396a8ddd868960fa1ad
snapshot: 1
snapshot created: 2026-12-15T17:57:47.754Z
schema fingerprint: 42be600ad57cc204a452313ed6d493c8e86703ef8a5f3c756250a89771738405
mode: mutable
analyzer version: 1
index format version: 1
files: 2
live records: 12
skipped lines: 1
blank lines: 1
record errors: 1 (invalid_json 1)
field errors: 1 (type_mismatch 1)
pending tails: 0 files (0 B)
segments: 8
deleted docs: 0
deleted fraction: 0.0%
index bytes: 28,076 B (27.4 KiB)
payload bytes: 853 B
payload dead bytes: 0 B
payload files: 1
manifest bytes: 1,525 B (1.5 KiB)
```

`deleted docs` and `payload dead bytes` tell you when `compact` is worth running;
`pending tails` shows append-only files with an unterminated last line.

### 10.8 `jld rebuild`

```text
jld rebuild -c NAME [--schema FILE] [--verify] [--strict] [--threads N] [--json]
```

Re-indexes everything from the root. Without `--schema`, under the current schema. With
`--schema`, the new schema is validated and a **sibling generation** `g-<n+1>` is built and
validated first, then `CURRENT` is switched with one atomic rename, then old generations are
removed: searches keep working throughout, and a failed rebuild leaves the old index in
place. The `update_id` restarts at 1 in the new generation. The human-readable schema copy
under `$XDG_CONFIG_HOME` is replaced after success.

A rebuild re-indexes every file at generation 1, so IDs issued before the rebuild keep
resolving only if the file was already at generation 1:

```console
$ jld search -c logs --where '/trace="tr-0007"' --ids      # the file was replaced once: generation 2
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAgAAAAAAAASJ
$ jld rebuild -c logs
rebuild 1: files 2 (2 added, 0 unchanged), records 13 live (+13), 1 skipped line, 1 field error, 0.01 s, 2.5 KiB read
…
$ jld search -c logs --where '/trace="tr-0007"' --ids      # generation 1 again: the pre-rebuild ID no longer resolves
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAASJ
```

### 10.9 `jld compact`

```text
jld compact -c NAME [--json]
```

Merges all segments into one (purging deleted documents) and rewrites payload files without
the blocks of replaced or removed records — atomically, without re-indexing a single document
and without reading source files. IDs and filter results are unchanged; BM25 scores may shift
slightly. Searches keep working meanwhile; an update started before it finishes fails with
*collection is locked*. Needs free disk for a second copy of the index, then of each payload
file it rewrites.

```console
$ jld compact -c logs
compact: segments 13 → 1 (0 deleted docs purged), payload 0 files rewritten, 33.3 KiB reclaimed, 0.0 s
```

---

## 11. Output formats, `--explain` and exit codes

### 11.1 Result formats

| Mode | Line format | Payload read? | Use |
| --- | --- | --- | --- |
| default (search) | `path:line⇥score⇥preview` (two spaces) | yes | humans |
| default (multi-get) | `path:line⇥preview` | yes | humans |
| `--ids` | the ID | **no** | scripts, later `get` |
| `--raw` | original bytes, verbatim | yes | piping to `jq`, byte-exact archives |
| `--jsonl` | `{"id","path","line","offset","score","record"}` | yes | scripts and agents |

* The **preview** is at most 240 characters, plus `…` when cut; control characters are escaped
  (`\n`, `\r`, `\t`, `\x1b`), so a multi-line string still prints on one line.
* `--raw` reproduces the source exactly: `1.0e3` stays `1.0e3`, `\u00e9` stays escaped, key
  order and whitespace survive, a CRLF file's lines lose only `CR LF`.
* `--jsonl` splices those same raw bytes under `"record"` without re-serialising them.
  `offset` is the 0-based byte offset of the line in its file. `score` is a number for ranked
  searches and `null` for `multi-get` and filter-only records fetched by `multi-get`.

```console
$ jld search -c logs timeout --ids -k 3
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAASJ
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNS9hcHAtMDAwMi5qc29ubA.AAAAAQAAAAAAAACo
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAAD-

$ jld search -c logs timeout --jsonl -k 2
{"id":"1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAASJ","path":"2024/app-0001.jsonl","line":7,"offset":1161,"score":1.9612758,"record":{"ts":1734130806,"level":"INFO","service":"db","status":200,"req":{"method":"GET","path":"/v1/users/7"},"latency_ms":45,"msg":"upstream timeout recovered by retry","trace":"tr-0007","user_id":7}}
{"id":"1.jEQ3804wQ5ao3dholg-hrQ.MjAyNS9hcHAtMDAwMi5qc29ubA.AAAAAQAAAAAAAACo","path":"2025/app-0002.jsonl","line":3,"offset":168,"score":1.9612758,"record":{"ts":1734217201,"level":"WARN","service":"payments","status":503,"req":{"method":"POST","path":"/charge"},"latency_ms":5000,"msg":"circuit breaker open: upstream timeout","trace":"tr-1002","user_id":42}}
```

**Anatomy of an ID.** `1.<uuid>.<path>.<tail>`, URL-safe base64 without padding; `tail` is a
4-byte big-endian generation followed by an 8-byte big-endian offset:

```text
1 . jEQ3804wQ5ao3dholg-hrQ . MjAyNC9hcHAtMDAwMS5qc29ubA . AAAAAQAAAAAAAASJ
    └ 8c4437f34e304396a8ddd868960fa1ad   └ 2024/app-0001.jsonl     └ 00000001 0000000000000489
      (collection uuid)                                             generation 1, offset 1161 ✓
```

The offset 1161 matches the `--jsonl` output above. Decoding never touches the filesystem.

### 11.2 `--explain`

Prints the plan and timings to stderr after the results, as JSON:

```console
$ jld search -c logs 'timeout -payments' --ids -k 5 --explain
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAASJ
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNS9hcHAtMDAwMi5qc29ubA.AAAAAQAAAAAAAACo
{
  "open_us": 444,
  "plan_us": 0,
  "match_us": 25,
  "payload_us": 0,
  "serialize_us": 4,
  "candidates": 4,
  "excluded_hits": 2,
  "segments": 8,
  "payload_blocks_fetched": 0,
  "plan": [
    "text: 2 clause(s) (1 excluded) across 1 field(s)"
  ]
}
```

| Field | Meaning |
| --- | --- |
| `open_us` | Opening the snapshot: loading the manifest, building the reader, mapping payloads, opening the system columns once per segment. Usually the dominant cost of a fresh process (~1 ms here, ~15 ms on the 10M corpus). |
| `plan_us` | Building the Tantivy query tree and the range-plan decision. |
| `match_us` | Evaluating the query through the per-segment top-K heaps, including exclusions. |
| `payload_us` | Fetching and decompressing payload blocks for the winners. |
| `serialize_us` | Building the hits (and writing them, for the CLI). |
| `candidates` | Documents that reached the heaps, **before** exclusions. |
| `excluded_hits` | Candidates dropped because a `-term` / `-"phrase"` clause matched them. |
| `segments` | Segments touched. |
| `payload_blocks_fetched` | Blocks decompressed (0 for `--ids`, `count`, and when the 16 MiB block cache already held them). |
| `plan` | One line per filter (`[keyword term]`, `[inverted range: N distinct values]`, `[column scan: …]`) and one summary line for the text query. |

A filter-only search with `--ids` reports `payload_blocks_fetched: 0` — the index never touches
the payload store.

### 11.3 Exit codes

| Code | Meaning | Typical causes |
| ---: | --- | --- |
| 0 | success, including an empty result set | |
| 2 | usage or schema error | unknown command/flag, conflicting flags, malformed query, malformed `--where`, undeclared filter field, invalid schema file, `collection "x" already exists`, bad collection name |
| 3 | index unavailable, or no record for an ID / `PATH:LINE` | no snapshot yet (`jld update` first), unknown collection, `get` on a blank/invalid line, stale or foreign ID |
| 4 | I/O error, corruption, failed ingestion | unreadable root, index written by another version, collection locked, `--strict` rejection, sources kept changing, disk full |
| 5 | update succeeded but invalid lines were **skipped** | `skipped_lines > 0`. Field errors alone are exit 0. |

```console
$ jld update -c sessions                               # every line valid
update 2: files 1 (0 added, 0 unchanged, 1 rehashed), records 4 live (+0), 0 skipped lines, 0.00 s, 1.1 KiB read
[exit 0]
$ jld update -c logs                                   # the fixture has one invalid line
update 6: files 2 (1 added, 0 unchanged, 1 rehashed), records 13 live (+5), 1 skipped line, 1 field error, 0.01 s, 2.5 KiB read
2025/app-0002.jsonl:5:564: invalid_json: key must be a string at line 1 column 34
field errors (value skipped, record still indexed):
  /status: type_mismatch ×1 — value has another type than the schema declares (strings are never coerced to numbers)
[exit 5]
$ jld update -c sessions --json > report.json; echo $?   # --json still sets the exit code
0
```

---

## 12. Keeping the index fresh: the update algorithm

One `jld update` is one **atomic snapshot transition**, implemented in
`jld_engine::writer::Updater::run`:

```text
1. take the collection's writer lock  (writer.lock, flock exclusive; fails fast → "locked")
2. open the index; load the manifest named by the current commit payload; verify digest + fingerprint
3. discover files: regular files only, symlinks never followed, sorted by relative path;
   ANY read error on a directory aborts BEFORE any deletion is inferred
4. pass 1 — decide a plan for every file (hashing happens here too):
     CARRY     identity (dev, ino), size and *trusted* mtime unchanged → zero source reads
     APPEND    append-only, same identity, size ≥ checkpoint, tail digest matches → read from the checkpoint
     REPLACE   everything else: delete the old file generation's documents, index the file
               whole under generation + 1 (old IDs stop resolving)
     (REMOVE)  a path in the manifest that was not discovered → delete its documents
5. pass 2 — index the planned files (framing → parallel parsing → commit in file order),
   computing content digests in the same pass; verify identity/size/mtime again afterwards
6. publish: finish payload files (fsync, rename)  →  write + fsync the manifest  →  commit the
   engine with payload "<update_id>:<manifest digest>"  →  GC old files  →  bounded merges
```

### 12.1 The trust model

A file's stat is **trusted** only if its mtime has sub-second granularity **and** is at least
2 seconds old (`RACY_WINDOW_NS`). Otherwise the file is treated as changed: it is **hashed in
the same pass as indexing** and, if the digest matches, carried forward with a refreshed stat
(`rehashed` in the report). This is why a freshly written file is re-read once on the next
update:

```console
$ jld update -c logs                                  # the fixture was just written → racy mtimes
update 1: files 2 (2 added, 0 unchanged), …
$ jld update -c logs                                  # seconds later: the mtimes recorded were untrusted
update 2: files 2 (0 added, 0 unchanged, 2 rehashed), records 12 live (+0), …, 2.3 KiB read
$ jld update -c logs                                  # now the refreshed mtimes are trusted
update 3: files 2 (0 added, 2 unchanged, 0 rehashed), records 12 live (+0), 0 skipped lines, 0.00 s, 0 B read
```

A file rewritten to the same size with its old timestamp restored is invisible to the fast
path; `--verify` re-hashes everything and repairs what differs.

### 12.2 Replacement and ID invalidation

In `mutable` mode a changed file is re-indexed **whole**. Its `file_no` is kept, its
generation is bumped, and all documents of the old generation are deleted with one term
delete on `__filegen = "<file_no>:<generation>"`. Because the generation is part of the ID,
every ID issued for the previous version stops resolving:

```console
$ OLD=$(jld search -c logs --where '/trace="tr-0007"' --ids)
$ echo "$OLD"
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAASJ      # generation 1
$ echo '{"ts":1734130807,…,"trace":"tr-0008"}' >> ~/jld-demo/logs/2024/app-0001.jsonl
$ jld update -c logs
update 4: files 2 (0 added, 1 unchanged, 1 replaced), records 13 live (+8), 0 skipped lines, 0.02 s, 3.0 KiB read
$ jld search -c logs --where '/trace="tr-0007"' --ids
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAgAAAAAAAASJ      # generation 2
$ jld get -c logs "$OLD"
jld: error: id not found: 1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAASJ   [exit 3]
```

### 12.3 Removed and rotated files

A path that disappears, or is renamed to a name `include` does not match, is removed from the
live view on the next update:

```console
$ mv ~/jld-demo/logs/2025/app-0002.jsonl ~/jld-demo/logs/2025/app-0002.jsonl.1
$ jld update -c logs
update 5: files 1 (0 added, 0 unchanged, 1 rehashed, 1 removed), records 8 live (+0), …
$ jld count -c logs --where '/service="web"'
1
```

`.jsonl.1` does not match `**/*.jsonl`. Add `"**/*.jsonl.*"` to `include` to index rotated
files. Renames are deletion + addition (a new `file_no`, generation 1).

### 12.4 Append-only files

When the producer only appends, say so. JLD commits through the last complete `LF` and keeps a
**checkpoint**: the committed byte count, line count, BLAKE3 digests of every 1 MiB chunk of the
committed prefix, and a digest of the last 64 KiB. On the next update it checks identity, size
≥ checkpoint and the tail digest (one small read), then reads **only the new bytes**:

```console
$ printf '%s\n%s\n%s' '{"ts":1,"service":"api","msg":"first"}' '{"ts":2,"service":"api","msg":"second"}' '{"ts":3,"service":"web","msg":"partial so f' > ~/jld-demo/stream/tail.jsonl
$ jld collection add stream ~/jld-demo/stream --schema stream.toml     # mode = "append-only"
$ jld update -c stream
update 1: files 1 (1 added, 0 unchanged), records 2 live (+2), 0 skipped lines, 0.01 s, 201 B read
$ jld status -c stream | grep -E 'pending|live records'
live records: 2
pending tails: 1 file (43 B)

$ FIRST=$(jld search -c stream first --ids)          # 1.SO3iv1xuSa-acK7Z99kMPg.dGFpbC5qc29ubA.AAAAAQAAAAAAAAAA
$ printf 'ar"}\n{"ts":4,"service":"web","msg":"fourth"}\n' >> ~/jld-demo/stream/tail.jsonl
$ jld update -c stream
update 2: files 1 (0 added, 0 unchanged, 1 appended), records 4 live (+2), 0 skipped lines, 0.00 s, 413 B read
$ jld status -c stream | grep pending
pending tails: 0 files (0 B)
$ jld search -c stream first --ids                   # the same ID: appends never invalidate IDs
1.SO3iv1xuSa-acK7Z99kMPg.dGFpbC5qc29ubA.AAAAAQAAAAAAAAAA
$ jld multi-get -c stream 'tail.jsonl:1:10' --raw
{"ts":1,"service":"api","msg":"first"}
{"ts":2,"service":"api","msg":"second"}
{"ts":3,"service":"web","msg":"partial so far"}
{"ts":4,"service":"web","msg":"fourth"}
```

If the file was truncated or rewritten before the checkpoint, the tail digest mismatches and
the file is **replaced from scratch** (generation + 1, old IDs invalid) rather than corrupted.
Here the 30-byte stub of the old first line and the appended line form a single invalid line
of 72 bytes, so nothing is live afterwards:

```console
$ truncate -s 30 ~/jld-demo/stream/tail.jsonl && echo '{"ts":9,"service":"api","msg":"rewritten"}' >> ~/jld-demo/stream/tail.jsonl
$ jld update -c stream
update 3: files 1 (0 added, 0 unchanged, 1 replaced), records 0 live (+0), 1 skipped line, 0.00 s, 146 B read
tail.jsonl:1:0: invalid_json: EOF while parsing an object at line 1 column 72
[exit 5]
$ jld multi-get -c stream 'tail.jsonl:1:10' --raw
not found: tail.jsonl:1:10
```

`--verify` on an append-only file re-hashes **every** chunk of the committed prefix, not just
the tail. On a 100 MiB append to a large file the spec gate "≤ 102 MiB read, ≤ 3 s" was met
with 98.7 MiB in 0.64 s.

### 12.5 Unstable sources

If a file's identity, size or mtime differs after indexing (it was rewritten while being
read), the **whole update restarts** with a fresh writer and fresh payload staging — never a
per-file retry, which could commit documents already queued by the failed attempt as
duplicates. After three unstable attempts the update fails with `sources kept changing during
update …; nothing was committed` (exit 4) and the previous snapshot intact.

### 12.6 The report

```text
update <id>: files <seen> (<added> added, <unchanged> unchanged[, N rehashed][, N appended][, N replaced][, N removed][, N verified][, N repaired]),
         records <live> live (+<indexed>), <skipped> skipped lines, <field errors> field errors, <secs> s, <bytes> read
<path>:<line>:<offset>: <kind>: <message>          (≤ 20)
… and N more errors not shown
field errors (value skipped, record still indexed):
  <pointer>: <kind> ×N — <explanation>
```

With `--json` the full `UpdateReport` is printed:

```json
{
  "update_id": 7, "committed": true, "files_seen": 2, "files_added": 0, "files_unchanged": 1,
  "files_rehashed": 1, "files_replaced": 0, "files_appended": 0, "files_removed": 0,
  "records_indexed": 0, "records_live": 13, "skipped_lines": 0, "blank_lines": 0,
  "record_errors": {}, "field_errors": {}, "field_error_details": {}, "error_reports": [],
  "bytes_read": 1550, "elapsed": {"secs": 0, "nanos": 2733329},
  "verified_files": 0, "repaired_files": 0, "restarts": 0, "merge_secs": 0.000171277
}
```

---

## 13. Storage architecture

### 13.1 Crates and responsibilities

```text
crates/jld-core     pure logic, no I/O, no Tantivy, no clock — every function deterministic
  schema      TOML schema, validation, canonical re-serialisation, fingerprint
  analyzer    the versioned tokenizer (shared vocabulary of index and query time)
  record      JSONL validation (UTF-8, object root, duplicate keys, depth 128) + pointer extraction
  datetime    RFC 3339 → epoch ms parser
  id          reversible record IDs
  filter      --where grammar + schema binding
  query       text query grammar → analyzed clauses
  error       error kinds and the exit-code vocabulary
crates/jld-engine   the storage engine on Tantivy 0.27
  registry    names → UUIDs under $XDG_CONFIG_HOME; create/open/destroy collections
  fields      JLD schema ⇄ Tantivy schema; the `jld` tokenizer; system columns
  framing     streaming LineFramer (LF/CRLF, blank counting, oversized draining)
  pipeline    reader → parse workers → committer, byte-budgeted
  writer      discovery, stat/hash trust, plans, the atomic publish, failpoints
  payload     compressed payload blocks, generations, LRU block cache
  manifest    the immutable per-snapshot manifest
  reader      Snapshot: query construction, the top-K collector, get
  discovery   metadata, path:line access, cursors, globs
  compact     post-commit bounded merges; `jld compact`
crates/jld-cli      the `jld` binary: clap grammar, one function per command, formatting, exit codes
tools/corpus        jld-gen (deterministic corpus) and jld-ref (independent brute-force oracle)
fuzz                six cargo-fuzz targets over every parser
```

Dependencies point one way: `cli → engine → core`. `jld-core` depends only on `serde`,
`serde_json`, `toml`, `thiserror`, `blake3`, `base64`.

### 13.2 The Tantivy schema

`jld_engine::fields::build_tantivy_schema` maps every JLD declaration to one Tantivy field.
User pointers always start with `/` (or are empty), so the `__` prefix of system fields can
never collide.

| JLD declaration | Tantivy field | Options |
| --- | --- | --- |
| `text = [{path, boost}]` | `t:<pointer>` | tokenizer `jld`, frequencies + positions, fieldnorms |
| default schema | `t:*` (one shared field) | same |
| `keyword = [path]` | `k:<pointer>` | `STRING`: raw, exact, no positions |
| `integer = [path]` | `i:<pointer>` | `INDEXED \| FAST` i64 (term dictionary + column) |
| `datetime = [path]` | `d:<pointer>` | `INDEXED \| FAST` i64, epoch ms |
| `boolean = [path]` | `b:<pointer>` | `INDEXED \| FAST` bool |
| system | `__filegen` | `STRING` term `"<file_no>:<generation>"` — point lookups and whole-file deletes |
| system | `__fg` | `FAST` u64: `file_no << 32 \| generation` |
| system | `__off` | `INDEXED \| FAST` u64: byte offset — an exact term for O(1) `get` |
| system | `__ln`, `__pb`, `__po`, `__pl` | `FAST` u64: line, payload block id, offset in block, length |

Boosts are applied at **query** time (`BoostQuery` per field), not stored in the index, which
is why the fingerprint includes them but Tantivy's schema does not.

### 13.3 Generations and `CURRENT`

A collection directory holds one or more `g-<n>/` directories. `CURRENT` names the active one
(`g-0\n`), written via `CURRENT.tmp` + rename + directory fsync. `rebuild --schema` creates
`g-<n+1>`, indexes into it, then switches `CURRENT` and deletes the other generations. Every
generation is self-contained: its own `schema.toml`, `index/`, `manifests/`, `payload/`.
Readers that opened the old generation keep their files mapped.

### 13.4 The manifest

One immutable JSON file per snapshot, `manifests/m-<update_id:012>.json`, written to a `.tmp`,
fsynced, renamed, directory fsynced — **before** the engine commit. The commit payload
`"<update_id>:<blake3 hex of the manifest bytes>"` names it, so a reader that opens commit *N*
always reads manifest *N*: never a newer one (which would list files it cannot have) nor an
older one (which would miss files it does have). A digest mismatch is reported as corruption.

Per file: `path`, `file_no` (monotonic, allocated in sorted-path order when first seen),
`generation`, `dev`, `ino`, `size`, `mtime_ns`, `mtime_trusted`, `digest` (BLAKE3 of the
indexed content), `committed_bytes`, `lines`, `live_records`, `skipped_lines`, `blank_lines`,
`record_errors`, `field_errors`, `append` (the checkpoint: chunk digests + tail digest;
append-only only), `payload_updates` (which payload files hold this file's blocks).

Snapshot-wide: `update_id`, `created_unix_ms`, `index_format_version`, `analyzer_version`,
`schema_fingerprint`, `mode`, `next_file_no`, `live_records`, `payload_blocks`,
`payload_bytes`, `payload_updates`, `payload_codecs` (per update id), totals of errors,
`skipped_lines`.

Only the manifests of the current and the previous update are retained.

### 13.5 The payload store

The original bytes of every record are stored **once**, compressed, outside the inverted index,
so that `--ids` and `count` never pay for them.

```text
payload/p-<update_id:012>.dat   concatenated compressed blocks (LZ4 raw blocks, or zstd level 3)
payload/p-<update_id:012>.idx   per block: u64 raw_size ‖ u64 offset_in_dat ‖ u64 compressed_size  (little-endian)
```

* Each update writes one pair, to `.tmp` names, then fsyncs and renames both before the
  manifest is written.
* Records are appended to a block until it reaches `payload_block_bytes` (default 64 KiB
  uncompressed; 16 KiB–64 MiB); a single record larger than that gets a block of its own.
* A document stores `(block_id, offset_in_block, len)` in the `__pb`/`__po`/`__pl` columns,
  where `block_id = update_id << 32 | local_block`.
* A hit decompresses **exactly one block**. Decompressed blocks live in a 16 MiB LRU per
  snapshot, so repeated queries over a hot range skip decompression.
* The manifest records which **codec** each payload file uses, so files written under
  different settings mix freely.
* **Compaction generations.** `compact` never modifies a published pair. It writes
  `p-<id>.<gen>.dat/.idx` with the dead blocks removed (block ids are preserved; a dropped
  block has `raw_size = compressed_size = 0`), then atomically switches the pointer file
  `p-<id>.current` (holding the generation number) and deletes the old pair. Both names of a
  pair carry the generation, so a reader can never mix the `.dat` of one generation with the
  `.idx` of another.
* Opening a snapshot **pins** the payload files it needs (mmaps them) *before* re-checking
  that the commit has not moved, so a later update or compaction cannot pull files out from
  under it: unlinking a mapped file leaves the inode alive for the mapping.

Measured trade-offs: 64 KiB blocks give 2.3× faster random `get` than 256 KiB for +6 % build
time and +1.6 % size; zstd nearly halves payload bytes for ~0.2 ms per block decompressed.

### 13.6 Record IDs

`jld_core::id`: `"<1>.<b64url(uuid)>.<b64url(path)>.<b64url(u32 BE generation ‖ u64 BE offset)>"`.
Encoding and decoding are pure; `get` decodes, looks the path up in the manifest, rejects a
generation mismatch (stale ID) or a foreign UUID, then runs a two-term intersection on
`__filegen` and `__off` to find the document and reads its payload location.

---

## 14. Query execution

`jld_engine::reader::Snapshot` is the read side. A snapshot is opened per CLI invocation and
pinned for the life of a library handle.

### 14.1 Opening a consistent snapshot

```text
read the commit payload (meta.json)  →  load + digest-verify its manifest  →  check fingerprint
→  build a reader with Manual reload policy  →  map the manifest's payload files
→  re-read the commit payload: unchanged AND reader.num_docs() == manifest.live_records ?
      yes → open the system columns of every segment once, return
      no  → a concurrent update/compaction landed: sleep 2 ms and retry (≤ 64 attempts)
```

The document-count check exists because Tantivy republishes `meta.json` from background merges
on its own; a reader landing on such a publication could otherwise see a torn index. JLD
disables background merges during updates for the same reason ([§16](#16-merges-and-compaction)).

### 14.2 The plan

```text
text query   →  for each POSITIVE clause: DisjunctionMax over text fields of Boost(Term|Phrase, boost)
                clauses ANDed in a BooleanQuery  → scores sum over clauses, max over fields
exclusions   →  one non-scoring Weight per `-` clause, evaluated in the collector
filters      →  each a non-scoring query (§8.5), ANDed as Must
combined     →  Boolean( Must(text), Must(Boost(filters, 0.0)) )   — filters contribute 0 score
```

Exclusions are not boolean `MustNot` clauses because Tantivy's phrase scorer cannot serve as
one (it reports a hit while positioned past the seek target, which breaks the union's
contract). Instead each `-` clause becomes a forward-only scorer in the collector.

### 14.3 The collector

A custom `TopKCollector` runs per segment with a bounded binary heap of `k` entries keyed by
`(score desc, file_no asc, offset asc, doc address)`, implemented without comparing floats
(the f32 is mapped to a monotone u32). Candidates arrive in doc-id order, so exclusion scorers
are advanced monotonically: `is_excluded(doc)` seeks each scorer to `doc` and tests equality.
A document matching any exclusion is dropped (`excluded_hits`). For filter-only pagination,
documents at or before the `--after` cursor `(file_no, offset)` are skipped. Per-segment heaps
are merged, `select_nth_unstable_by` trims to `k`, and the result is sorted into final order.

### 14.4 Fetching and serialising

Only for the global winners are the `__ln`, `__pb`, `__po`, `__pl`, `__off` columns read.
Records are then fetched **grouped by block** (sorted by `(block, offset)`), so a block is
decompressed once per query and consecutive lines share a block. IDs are built from the
manifest's path for the file number plus the generation and offset columns. `--ids` skips the
payload step entirely.

### 14.5 `count`, `get`, `multi-get`, `metadata`

* `count` builds the filter query (or `AllQuery`) and asks Tantivy for its size: no heap, no payload.
* `get` by ID: decode → manifest path lookup → generation check → two-term intersection → payload.
* `get PATH:LINE` and `multi-get` walk the postings of the file's `__filegen` term, reading the
  `__ln` column to find records at or after a line; a merge may place appended segments out
  of line order, so the scan is complete but bounded by a heap of `count` nearest lines.
* `collection metadata` (`discovery::discover`) streams the merged term dictionaries of each
  field across segments, counting **live** documents per term (walking postings against the
  alive bitset where a segment has deletions), keeps a bounded top-`limit` heap of values,
  and takes min/max from the first and last term. Text/keyword coverage comes from fieldnorms
  (a record with no token has fieldnorm 0); typed coverage from `ExistsQuery`. Memory is
  bounded by `limit`, not by the number of distinct values.

---

## 15. The ingestion pipeline

`jld_engine::pipeline` frames and hashes on one thread, parses on a pool, and commits in file
order:

```text
reader thread ──(seq, Batch)──▶ parse workers ──(seq, ParsedBatch)──▶ committer (calling thread)
 framing, digests               parse, extract, build Tantivy docs    strict sequence order
```

* **Reader**: owns the file and the `LineFramer` (1 MiB chunks; one chunk buffer plus the
  bytes of a line that spans chunks; oversized lines drained). It assigns every line its
  number and offset and feeds the exact raw bytes to the digest `Sink`, so coordinates never
  depend on worker scheduling and hashing is free.
* **Batches**: up to 1 MiB of raw bytes or 2 000 physical lines each; a longer line gets a
  batch of its own.
* **Workers** (`min(CPUs, 8)` by default, `JLD_PARSE_THREADS` to override, clamped 1–64): parse
  the line (`Record::parse`), extract values (`extract`), build the `TantivyDocument` with
  user fields, count record and field errors, apply `--strict`.
* **Committer**: reorders by sequence number, pushes each record's bytes into the payload
  writer, adds the system columns and `__filegen`, and adds the document to the writer. Payload
  blocks therefore group consecutive lines and document ids follow offsets, exactly as in a
  serial loop — results and manifests are identical for 1, 3 or 8 workers (a test asserts it).
* **Memory**: two byte budgets — `queued` (64 MiB, released by workers) and `in_flight`
  (128 MiB, released by the committer). Neither can deadlock: the reader acquires in sequence
  order, and a batch is always admitted into an empty budget whatever its size.
* **Cancellation**: a strict-mode failure, a read error or a panicking worker closes the budgets
  and unblocks every other stage; the first failing sequence number wins so the reported error
  is always the first one in the file.
* Inputs no larger than one batch are processed on the calling thread.

The Tantivy writer itself uses `min(CPUs, 8)` threads and a 256 MiB budget (at least 15 MiB per
thread), and `NoMergePolicy` (see below).

---

## 16. Merges and compaction

### 16.1 Why background merges are off

Tantivy's own merge policy republishes `meta.json` when a background merge finishes — with the
*previous* commit's payload and a segment list that may reflect uncommitted deletes (a fully
deleted single segment publishes as an empty index until the next commit lands). A reader
pairing that publication with its manifest could see a torn snapshot. So JLD runs with
`NoMergePolicy` during updates and merges **after** its own commit, under its own commit payload.
Re-arming Tantivy's log policy with caps was measured and rejected: barely faster and
+700 MiB peak memory regardless of the caps.

### 16.2 Post-commit merges (every update)

After the commit is durable, `compact::merge_small` merges "small" segments — those below
**10 %** of the live documents plus any segment carrying deletes — in bounded groups:

| Constant | Value | Purpose |
| --- | --- | --- |
| `SMALL_SEGMENT_FRACTION` | 0.10 | which segments are candidates |
| `MERGE_MAX_WAY` | 16 | segments per merge |
| `MERGE_GROUP_FRACTION` | 0.125 of live docs | documents one merge may rewrite |
| `MERGE_GROUP_BYTES` | 96 MiB | input bytes one merge may take (keeps memory bounded however large the collection: 30M records peaked at 980 MiB) |
| `MERGE_PARALLELISM` | 4 | concurrent merges |
| `MERGE_MAX_ROUNDS` | 4 | safety bound per update |

Each round publishes one commit carrying the update's payload, so every publication stays
consistent with its manifest. This keeps the segment count moderate without unbounded work
or memory, however many updates a collection has seen.

### 16.3 `jld compact`

Two steps, each published by a single atomic rename, so a crash at any point leaves a complete
snapshot and a rerun finishes the job:

1. **Segment merge.** All segments merged into one; Tantivy switches `meta.json` once the
   merged segment is durable; the commit payload is carried over verbatim, so it is still the
   same snapshot in fewer segments. Stray `.tmp*` files and files of unpublished segments are
   cleaned up.
2. **Payload reclamation.** Every payload file that holds a block no live record refers to is
   rewritten as a new generation (`write_compacted`, copying compressed bytes without
   recompression), published by switching `.current`, and the old generation is deleted.

No record is re-indexed, so IDs and filter results are preserved by construction. Readers
are unaffected: an open `Snapshot` has every file it needs mapped.

---

## 17. Concurrency and crash safety

* **One writer per collection.** `update`, `rebuild` and `compact` take an exclusive `flock` on
  `writer.lock` (plus Tantivy's own writer lock). A second writer fails immediately:
  `collection is locked by another writer` (exit 4). Searches take no lock.
* **Readers never block and are never blocked.** A CLI search opens a snapshot in ~1 ms
  (warm, small index) and reads only memory-mapped files.
* **Atomic publish.** Payload files → manifest → engine commit, each fsynced. A `kill -9`:
  * after the payload files: no manifest names them; the previous snapshot is intact; the
    `.tmp`/orphan files are removed by the next successful update;
  * after the manifest: no commit references it; same outcome;
  * after the commit: the new snapshot is complete and durable; GC may not have run, harmless.
  Deterministic tests do exactly this (`exit(99)` without destructors via `JLD_FAILPOINT`), and
  a randomised SIGKILL harness runs nightly.
* **Compaction crashes** between writing a generation and switching its pointer, or during
  disk exhaustion, leave the previous generation published; `remove_unpublished_generations`
  cleans up under the writer lock.
* **Concurrent readers during an update** were measured: 8 readers, 38 729 consistency checks,
  0 errors, mixed-query p95 5.6 ms.

---

## 18. Performance and tuning

All numbers from `bench-results/` (Linux 7.0, Core Ultra 9 275HX, NVMe/ext4, release build,
seed 42); see that directory for methodology and exact commands.

**10,000,000 records · 9.5 GiB · 100 files**

| Operation | Target | Measured |
| --- | ---: | ---: |
| Warm library, unique keyword lookup, ids only | p95 ≤ 2 ms | 0.006 ms |
| Warm library, term matching 0.1 % of records, K=10 | p95 ≤ 10 ms | 0.20 ms |
| Warm library, 10 % term AND 1 % service AND 1 % window, K=10, jsonl | p95 ≤ 25 ms | 4.1 ms |
| Fresh CLI process, mixed query through last output byte | p95 ≤ 50 ms | 16.2 ms |
| First build incl. durable commit | ≥ 75 MiB/s, RSS ≤ 1 GiB | 269 MiB/s (35.5 s), 867 MiB |
| No-change update on 100 trusted files | zero source bytes | 0 bytes, 10 ms |
| Append 100 MiB to one large file | ≤ 102 MiB read, ≤ 3 s | 98.7 MiB, 0.64 s |
| ID-only query or count | 0 payload blocks | 0 blocks |
| `get` by id (random, warm) | — | 0.035 ms p50 / 0.06 ms p95 |

Scale check: **30M records / 28.6 GiB** — 173 MiB/s, 967 MiB peak. Real corpora: 105 coding-agent
sessions (277 MB, 22k records) indexed in 0.6 s, queries 1.7–2.3 ms in a fresh process;
60 Claude Code sessions (394 MB) indexed in 0.5 s, time-window queries ~2 ms.

**Versus scanning** (same 10M corpus, warm, median of 5, counts verified equal):

| Case | JLD | streaming parser | `rg -F` | break-even vs ref / rg |
| --- | ---: | ---: | ---: | ---: |
| count of a 0.1 % term | 4.9 ms | 3 046 ms | 140 ms | 17 / 378 queries |
| typed filter count `/status>=500` | 9.8 ms | 2 117 ms | 149 ms* | 25 / 368 queries |
| ranked top-10 for a 0.1 % term | 5.0 ms | 4 861 ms | — | 11 / — |

\*`rg` cannot express typed predicates; its number is a substring regex. Build cost: 35.5 s and
5.4 GiB of index for 9.5 GiB of source.

### What to tune

| Knob | Where | Effect |
| --- | --- | --- |
| Declare only what you need | schema | Fewer text fields → smaller, faster index. Keyword fields are far cheaper than text fields. |
| `payload_block_bytes` | schema | Smaller (16–64 KiB) = faster random `get`; larger (≥ 1 MiB) = slightly smaller index, better for append-only archives that are searched, seldom fetched. |
| `payload_codec` | schema | `zstd` ≈ half the payload bytes for ~0.2 ms per block decompressed. |
| `--threads` | `update` | Writer threads (default `min(CPUs, 8)`). |
| `JLD_PARSE_THREADS` | env | Parse workers (default `min(CPUs, 8)`). |
| `--ids` / `count` | query | Never touch the payload store: the cheapest way to ask a question. |
| `compact` | maintenance | After large replacements or deletions, when `status` shows `deleted docs` or `payload dead bytes`. |
| Fresh process vs. library | — | Opening a snapshot costs ~1 ms (small) to ~15 ms (10M) per process; a long-lived library handle answers in microseconds. |

---

## 19. Configuration and environment variables

| Variable | Effect |
| --- | --- |
| `XDG_CONFIG_HOME` | Registry directory (`$XDG_CONFIG_HOME/jld`). Must be absolute; else `~/.config/jld` (platform default). |
| `XDG_CACHE_HOME` | Data directory (`$XDG_CACHE_HOME/jld/<uuid>`). Else `~/.cache/jld`. |
| `JLD_PARSE_THREADS` | Parse workers for `update`/`rebuild` (1–64); overrides the default `min(CPUs, 8)`. |
| `JLD_PARSE_QUEUE_BYTES` | Input queue byte budget (default 64 MiB). |
| `JLD_PAYLOAD_BLOCK_BYTES` | Overrides the schema's `payload_block_bytes` for files written afterwards (16 KiB–64 MiB). Benchmarks only; files of different block sizes mix freely. |
| `JLD_FAILPOINT` | Test-only crash injection: `abort@after_payload` \| `abort@after_manifest` \| `abort@after_commit` \| `abort@payload_switch`, or `error@<point>` to return an error instead; `;`-separated. Unset in production. |
| `JLD_STRESS_SEED`, `JLD_STRESS_SECS` | The randomised crash harness (`cargo test -p jld-cli --test crash_stress -- --ignored --nocapture`). |

There is no config file beyond the per-collection schema. The registry is plain TOML.

---

## 20. Using JLD as a Rust library

The CLI is a thin layer over two crates. Add them to `Cargo.toml`:

```toml
[dependencies]
jld-core   = "0.1.0"      # or { path = "../JLD/crates/jld-core" }
jld-engine = "0.1.0"
```

### 20.1 End to end

```rust
use std::path::Path;

use jld_core::filter::{parse_filters, validate_filters};
use jld_core::query::parse_query;
use jld_core::schema::Schema;
use jld_engine::{PayloadMode, Registry, SearchRequest, UpdateOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let reg = Registry::new()?;                                  // honours XDG_*_HOME
    let schema = Schema::from_file(Path::new("logs.toml"))?;

    // Register once; then refresh whenever the sources change.
    if reg.get("logs").is_err() {
        reg.add("logs", Path::new("./logs"), Some(&schema))?;
    }
    let coll = reg.open("logs")?;
    let report = coll.update(Path::new("./logs"), &UpdateOptions::default())?;
    println!("{} live records, {} skipped", report.records_live, report.skipped_lines);

    // Search: parse → validate against the schema → run against a pinned snapshot.
    let snapshot = coll.snapshot()?;
    let query = parse_query("\"upstream timeout\" -recovered")?;
    let parsed = parse_filters(["/service=\"api\"", "/status>=500"])?;
    let typed = validate_filters(snapshot.schema(), &parsed)?;

    let hits = snapshot.search(
        &SearchRequest::new(Some(&query), &typed, 10, PayloadMode::Record),
        None,
    )?;
    for hit in &hits {
        println!("{}:{}  {:.3}", hit.path, hit.line, hit.score);
    }

    let n = snapshot.count(&typed)?;                              // no ranking, no payload
    if let Some(raw) = snapshot.get(&hits[0].id)? {               // point lookup by ID
        println!("{}", String::from_utf8_lossy(&raw));
    }
    Ok(())
}
```

### 20.2 API overview

| Type / function | Purpose |
| --- | --- |
| `Registry::new()`, `Registry::with_dirs(config, cache)` | Open the registry (XDG or explicit dirs — use `with_dirs` in tests) |
| `Registry::add(name, root, Option<&Schema>)`, `get`, `list`, `remove`, `open`, `open_by_name_or_uuid` | Manage collections; `CollectionDef { name, uuid, root, created }` |
| `Registry::store_schema_copy(name, &Schema)` | Update the human-readable schema copy after a `rebuild --schema` |
| `Collection::create(cache_root, uuid, &Schema)`, `open`, `destroy` | Lower level, by UUID |
| `Collection::update(root, &UpdateOptions) -> UpdateReport` | One atomic update |
| `Collection::rebuild(&mut self, root, Option<&Schema>, &UpdateOptions)` | Re-index, optionally under a new schema, atomically |
| `Collection::compact() -> CompactReport` | Merge + reclaim |
| `Collection::status() -> Status` | The `jld status` block as a struct |
| `Collection::snapshot() -> Snapshot` | Open a consistent snapshot |
| `Collection::schema()`, `fields()`, `uuid()`, `gen_dir()` | Introspection |
| `Snapshot::search(&SearchRequest, Option<&mut Explain>) -> Vec<Hit>` | Ranked or filter-only search |
| `Snapshot::count(&[TypedFilter]) -> u64` | Count |
| `Snapshot::get(id) -> Option<Vec<u8>>` | Bytes of one record, or `None` for unknown/stale/foreign IDs |
| `Snapshot::get_at(path, line)`, `records_in_range(path, from, count)`, `hit_by_id(id)` | Positional access |
| `Snapshot::cursor_at(path, line)`, `cursor_for_id(id)` | Pagination cursors |
| `Snapshot::files_matching(glob)` | Live files matching an `include`-style glob |
| `Snapshot::discover(limit) -> FieldSummary` | The `collection metadata` block |
| `Snapshot::manifest()`, `searcher()`, `num_docs()`, `num_segments()` | The pinned Tantivy view |
| `SearchRequest { query, filters, k, payload, after }`, `SearchRequest::new(q, f, k, payload)` | A search; `payload: PayloadMode::None` skips payload reads; `after: Option<Cursor>` pages filter-only searches |
| `Hit { id, path, line, offset, score, record: Option<Vec<u8>> }` | One result |
| `Explain { open_us, plan_us, match_us, payload_us, serialize_us, candidates, excluded_hits, segments, payload_blocks_fetched, plan }` | Timings and plan |
| `UpdateOptions { verify, strict, threads, threads_parse, writer_budget_bytes, max_line_bytes }` | Update knobs (the CLI exposes `verify`, `strict`, `threads`) |
| `jld_core::schema::Schema::from_toml`, `from_file`, `to_toml`, `validate`, `fingerprint`, `kinds_of` | Schema handling |
| `jld_core::query::parse_query`, `parse_optional_query` | Text query → `TextQuery { clauses: Vec<Clause> }` |
| `jld_core::filter::parse_filters`, `validate_filters`, `Filter::to_string` | `--where` handling |
| `jld_core::id::encode`, `decode` | IDs without touching the index |
| `jld_core::record::Record::parse`, `values`, `string_leaves`, `extract` | Record validation and pointer extraction |
| `jld_core::analyzer::analyze`, `analyze_terms`, `lowercase` | The tokenizer |
| `jld_core::datetime::parse_rfc3339_millis` | Timestamp parsing |
| `jld_core::error::ErrorKind`, `EXIT_OK`, `EXIT_SKIPPED_RECORDS` | Exit-code vocabulary |
| `jld_engine::EngineError` | `CollectionNotFound`, `Unavailable`, `NotFound`, `IncompatibleFormat`, `Corruption`, `Locked`, `Unstable`, `Strict`, `Traversal`, `Schema`, `Io`, `Tantivy`, `Payload`, `Serde`, `Other`; `.kind()` maps to `ErrorKind` |

Ownership note: `validate_filters` borrows the parsed `Filter`s, so keep the `Vec<Filter>` alive
in the scope that uses the `TypedFilter`s (as in the example).

---

## 21. Tooling: generator, reference scanner, benchmarks

### 21.1 `jld-gen` — deterministic corpus

```sh
cargo build --release -p jld-corpus --bins        # target/release/jld-gen, jld-ref
jld-gen --out corpus/bench10m --records 10000000 --files 100 --seed 42
```

Options: `--record-bytes` (target line size, default 1024), `--files`, `--seed`, `--template logs`,
`--expected FILE`, `--invalid-rate`, `--crlf`, `--json`. Records follow a realistic log shape
(`ts`, `service`, `status`, `level`, `message`, `trace`, nested `attrs/http`, `padding`) with
**planted terms of known frequency** — `needle_rare` (10), `needle_thousandth` (0.1 %),
`needle_hundredth` (1 %), `needle_tenth` (10 %), the phrase `needle_phrase_alpha beta`,
`needle_service_api` — each followed by a single-token alias (`zzrare`, `zzthousandth`, …) so a
benchmark can select a frequency with a one-token query. It writes `expected.json` with the
exact counts of every planted term and of seven filter combinations; the differential test
checks the engine against both the oracle and these expectations.

### 21.2 `jld-ref` — independent brute-force oracle

```sh
jld-ref scan --root DIR --schema schema.toml --query 'needle_tenth' --where '/status>=500' --format ids
# --format count | ids | raw | jsonl | scores   --k N   --include GLOB   --files LIST   --threads N
```

A from-scratch re-implementation of the analyzer, the `--where` grammar, pointer extraction
(including `*`) and BM25 that streams every file with Rayon. It never shares code with the
engine (timestamps are parsed with the `time` crate, not `jld_core::datetime`), which is what
makes it a valid oracle. Use it to sanity-check results on a sample or to measure the
break-even on your own data.

### 21.3 The benchmark harness

```sh
cargo build --release -p jld-cli --bins --examples
cargo build --release -p jld-engine --example dropcache
bench query      --name bench --runs 1000 --warmup 50          # warm library classes
bench query      --name bench --classes mixed,get,broad --runs 1000
bench matrix     --scratch "$S"                               # 1 / 100 / 10 000 files, 8 KiB payloads, block sizes
bench concurrent --name bench --seconds 20                    # 8 readers during a live update
bench blocksize  --scratch "$S"                               # four independent builds
scripts/cold-cli.sh "$S/cache/jld/*/g-*"                      # POSIX_FADV_DONTNEED cold approximations
scripts/compare.sh "$S/data" "$S/schema.toml"                 # jld-ref / rg -F break-even table
scripts/final-bench.sh "$S"                                   # re-runs everything into bench-results/
```

`examples/probe.rs` (`cargo run --release -p jld-engine --example probe -- bench`) isolates
where query time goes: dictionary lookup vs scoring vs the custom collector vs column reads.
`examples/dropcache.rs` advises the kernel to drop a generation's page cache.

---

## 22. Testing, fuzzing and CI

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace          # 242 #[test] functions across unit, engine, CLI and differential suites
cargo test -p jld-corpus --test differential      # engine vs jld-ref on the generated corpus
```

| Suite | What it proves |
| --- | --- |
| `jld-core` unit tests | every module: pointer escapes, duplicate detection, depth, wildcard fan-out, type rules, filter grammar and binding, query grammar, ID round trip, RFC 3339 edge cases, schema validation and fingerprint stability |
| `jld-engine` tests | `workflow` (every spec §5 fixture: the rare hit passing a filter while 10 000 stronger ones fail it, identical events, typed values, CRLF/blank/invalid/oversized lines, replacement + ID invalidation, hidden-edit `--verify`, append checkpoints, concurrent readers during update, schema rebuild, rotation, shrink, failed traversal), `recovery`, `compaction` (interrupted compaction, disk exhaustion, pinned readers), `pipeline` (1/3/8 workers identical, strict abort, 1 MiB queue), `negation`, `datetime`, `discovery`, `payload_codec`, `regressions` |
| `jld-cli` tests | `cli` (the spec §2 workflow, output formats, exit codes), `crash` (deterministic `exit(99)` after payload / manifest / commit), `crash_stress` (randomised SIGKILL, opt-in), `metadata`, `negation` |
| differential | 33 query cases (terms, phrases, negations, every filter kind, wildcards, combinations) × 4 `K` values through the engine **and** `jld-ref`, comparing the complete eligible set, counts, top-K sets, ordering and scores, plus `expected.json`; `only_negations_are_rejected_by_both_sides`; `default_schema_matches_reference` |
| fuzz | six cargo-fuzz targets — `record_parse`, `pointer`, `id_roundtrip`, `filter_parse`, `query_parse`, `schema_toml` — with checked-in seeds under `fuzz/corpus/` |

| session recall | `jld-recall/tests/acceptance.rs`: the P0 acceptance criteria of `PRODUCT.SPEC.MD` §4 end to end on the synthetic demo (scope isolation, excluded fields absent from persisted data, grouping, excerpts, references, freshness, budget, forget); `jld-cli/tests/sessions.rs` drives the binary (noninteractive approval, JSON purity, forget round-trip) |

CI (`.github/workflows/ci.yml`): fmt, clippy `-D warnings`, the whole suite and a release build
on `ubuntu-latest`. The workflow also contains a `macos` job, and the release workflow two
`*-apple-darwin` targets; both are commented out for now (uncomment to re-enable).
Nightly (`nightly.yml`): all fuzz targets for 5 minutes
each, the crash-stress harness for 15 minutes, and ten repetitions of the differential test.
`release.yml` builds archives, checksums, runs `cargo deny`, and publishes on a matching tag.
`deny.toml` allows MIT/Apache-2.0/BSD/Unicode-3.0/CC0/MIT-0/Zlib/PolyForm-NC and warns on
duplicate versions.

---

## 23. Repository layout

```text
Cargo.toml                 workspace: jld-core, jld-engine, jld-cli, jld-corpus; shared deps; profiles
crates/jld-core/           pure logic (see §13.1)
crates/jld-engine/         storage engine; examples: probe.rs, dropcache.rs; tests: 9 files
crates/jld-sessions/       format presets (Claude Code, pi) → normalized events; tests: presets + sanitized fixtures
crates/jld-recall/         session product layer: store, discover, stage, refresh, recall, context, reference; tests: acceptance
crates/jld-cli/            the binary; examples/bench.rs; tests: cli, crash, crash_stress, metadata, negation, sessions
tools/corpus/              jld-gen, jld-ref; tests/differential.rs (the oracle comparison)
fuzz/                      cargo-fuzz workspace (own Cargo.lock), targets, seeds, README
tui/                       terminal session picker (TypeScript, vercel-labs/tui): app.ts, src/, test/, scripts/
mcp/                       jld-mcp MCP stdio server, its own package: mcp-app.ts, server.ts, mcp.test.ts, README.md
docs/COOKBOOK.md           14 task-oriented recipes with verified fixtures (scripts/cookbook_fixtures.py)
docs/DOCUMENTATION.md      this document
docs/briefs/*.md           the implementation briefs (A–J) the code was built from
bench-results/             every benchmark: raw outputs, environment, methodology README
scripts/                   compare.sh, cold-cli.sh, final-bench.sh, cookbook_fixtures.py, llms-full.sh
corpus/bench10m/           the generated 10M-record corpus (gitignored except schemas and expected.json)
llms.txt, llms-full.txt    one-read brief for AI agents; regenerated by scripts/llms-full.sh
flake.nix, rust-toolchain.toml, deny.toml, .github/workflows/
```

---

## 24. Recipes for scripts and agents

More in the [Cookbook](COOKBOOK.md); these are the ones that come up most.

### jq pipelines

```sh
# Errors per service, as a ranking
jld search -c logs --where '/level="ERROR"' --jsonl | jq -r '.record.service' | sort | uniq -c | sort -rn

# Total tokens per model
jld search -c chat --where '/model="glm-5"' --jsonl | jq -s 'map(.record.tokens) | add'

# Reconstruct a conversation in order (multi-get honours line ranges)
jld multi-get -c chat 'conversations.jsonl:1:4' --jsonl | jq -r '.record | "\(.role): \(.content)"'

# Feed an agent only what it needs — the record is verbatim, so odd numbers and escapes survive
jld search -c logs timeout --where '/status>=500' -k 5 --jsonl | jq -c '{id, line, msg: .record.msg, trace: .record.trace}'
```

### Paging past 1 000 results

`-k` stops at 1 000. Filter-only searches have a stable order (file number, then offset — i.e.
path then line), so the last hit of a page is the cursor for the next one:

```console
$ jld search -c logs --where '/status>=200' --ids -k 3
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAAAA
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAADA
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAAGV
$ jld search -c logs --where '/status>=200' --ids -k 3 --after 2024/app-0001.jsonl:3
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAAJY
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAAL7
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNC9hcHAtMDAwMS5qc29ubA.AAAAAQAAAAAAAAD-
$ jld search -c logs --where '/status>=200' --ids -k 3 --after 2024/app-0001.jsonl:7     # into the next file
1.jEQ3804wQ5ao3dholg-hrQ.MjAyNS9hcHAtMDAwMi5qc29ubA.AAAAAQAAAAAAAAAA
…
$ jld search -c logs timeout --after 2024/app-0001.jsonl:7
jld: error: --after needs a filter-only search (ranked results have no stable cursor)        [exit 2]
```

`--after` also accepts an ID. A complete aggregation loop:

```sh
after=""; total=0
while :; do
  out=$(jld search -c logs --where '/status>=200' --jsonl -k 1000 ${after:+--after "$after"})
  [ -z "$out" ] && break
  echo "$out" | jq -r '.record.latency_ms' | awk '{s+=$1} END {print s}'   # consume the page
  after=$(echo "$out" | tail -1 | jq -r '"\(.path):\(.line)"')
done
```

### Keep an index fresh from cron

```cron
*/5 * * * *  jld update -c applogs --strict >> /var/log/jld-update.log 2>&1
```

### Fetch a record you already know

```sh
ID=$(jld search -c logs --where '/trace="tr-0007"' --ids -k 1)
jld get -c logs "$ID"                   # by ID
jld get -c logs 2024/app-0001.jsonl:7   # by position: the same record
```

### Discover, then filter

```sh
jld collection metadata logs --limit 20      # what fields exist, which values are common
jld collection metadata logs --json | jq '.integer[] | {pointer, min, max}'
```

### Compare against a scan on your own data

```sh
jld-gen --out sample --records 200000 --files 10 --seed 1
jld collection add big ./sample --schema schema.toml && jld update -c big
jld-ref scan --root sample --schema schema.toml --where '/status>=500' --format count
jld count -c big --where '/status>=500'        # must be equal
```

---

## 25. Troubleshooting

| Message | Exit | Meaning | Fix |
| --- | ---: | --- | --- |
| `field "/x" is not declared as a filterable … field (declared: …)` | 2 | Pointer not declared in a kind compatible with the literal's type | Add it to the right list and `rebuild --schema`; `declared: nothing` means the schema lacks it |
| `unsupported filter literal in "/service=api": expected a JSON-quoted string, …` | 2 | The shell stripped the quotes around the value | Quote the whole argument: `--where '/service="api"'` |
| `operator <= is not valid for field "/service" (keyword)` | 2 | Range operator on a keyword/boolean field (the message names the operator you typed) | Use `=`, or declare the pointer `integer` |
| `query has only negated terms; add at least one term to match` | 2 | `-a -b` with nothing positive | Add a positive term, or use `count --where` |
| `unmatched double quote in query` | 2 | A `"` without a closing `"` | Balance the quotes |
| `unexpected argument 'error' found` / `unexpected argument '-p' found` | 2 | An unquoted multi-word `QUERY` was split into several positionals | Quote the whole query: `'timeout error'`, `'merge -tantivy'` |
| `search needs a QUERY or at least one --where` | 2 | Nothing to search | Give a query or a filter |
| `the argument '--ids' cannot be used with '--raw'` | 2 | Output modes are exclusive | Pick one |
| `collection "x" already exists` | 2 | Name taken | `collection remove` or `rename` first |
| `collection name must be 1–64 chars of [A-Za-z0-9._-] and not start with '.'` | 2 | Invalid name | Rename |
| `collection not found at NAME: no such collection` | 3 | Unknown name or UUID | `collection list`; or `collection add` |
| `no record at path:line` / `id not found: …` | 3 | Blank/invalid line, unknown path, stale ID (file replaced), or ID from another collection | `collection metadata` lists paths; `search --ids` again for fresh IDs |
| `index unavailable: no committed snapshot; run jld update` | 3 | Collection registered but never indexed | `jld update -c NAME` |
| `collection is locked by another writer` | 4 | An update/compact/rebuild is running | Wait, or check for a stale process |
| `strict mode: path:line: invalid_json: …` | 4 | `--strict` refused a record; nothing committed | Fix the line, or drop `--strict` and accept exit 5 |
| `index format is incompatible (…); run jld rebuild` | 4 | Index written by another JLD/analyzer version | `jld rebuild -c NAME` |
| `collection was indexed with a different schema (… ≠ …); run jld rebuild -c NAME --schema FILE` | 4 | Schema in the generation ≠ manifest | `rebuild --schema` |
| `source changed during update: …` → `sources kept changing during update (…); nothing was committed` | 4 | Three attempts saw files change under us | Update when the producer is idle |
| `source traversal failed: cannot read directory …` | 4 | Unreadable root/directory — never mistaken for deletions | Fix permissions |
| `cannot resolve root …` / `root … is not a directory` | 4 | Bad `collection add` root | Check the path |
| `… N skipped line(s) …` | **5** | Invalid/oversized lines skipped; the rest indexed | Read the per-line report; `--strict` to refuse instead |
| `payload block N was reclaimed` / `manifest N digest mismatch` | 4 | On-disk corruption | `rebuild` from sources |

Field errors are always listed after `field errors (value skipped, record still indexed):`
with the exact pointer, so a `type_mismatch` is a one-line schema fix.

---

## 26. Limitations, deviations and non-goals

* **The position gap between values is 1**, not the 100 the spec names. Exact phrases — the only
  phrase mode — still can never bridge two values.
* **Cold-cache numbers** use `POSIX_FADV_DONTNEED` on a shared host, not a dedicated cold host;
  they are labelled as such.
* **BM25 scores are snapshot-relative** and can shift slightly after `compact` purges deleted
  documents (Tantivy counts them in its statistics until then). IDs, counts and filter results
  never change.
* **Text fields cannot be filtered**; only `keyword`, `integer`, `boolean` and `datetime` can.
* **No stemming, fuzzy or wildcard text search.** `*` is a pointer token, not a text wildcard.
* **Unix only** (`dev`/`ino`/`mtime_ns` with `MetadataExt`; `flock`; `0700` directories).
* **One root per collection.** Files outside the root, or symlinks, are never indexed.
* **Schema changes require a rebuild** (by design: the fingerprint is part of the index).
* **Replacing a file invalidates its IDs.** In `append-only` mode IDs are stable for life; in
  `mutable` mode treat IDs as valid until the file changes. IDs survive `compact`, and they
  survive `rebuild` when the file was already at generation 1 (the UUID is kept and the ID
  encodes no file number) — but do not rely on that after a rebuild that follows replacements.
* **A long-lived library `Snapshot` does not see updates** — open a new one (the CLI does this
  per invocation).
* **Index size** is roughly half the source for the benchmark corpus (5.4 GiB for 9.5 GiB),
  dominated by the stored payload plus positions for text fields; declare fewer text fields
  and use `zstd` to shrink it.

---

## 27. Glossary

| Term | Definition |
| --- | --- |
| BM25 | The ranking function: term frequency scaled by inverse document frequency, normalised by field length. Tantivy's implementation with default parameters. |
| Boost | A per-text-field multiplier applied to that field's BM25 score at query time. |
| Carry | The update plan for an unchanged, trusted file: no source bytes read. |
| Checkpoint | Append-only bookkeeping of a file's committed prefix: byte count, line count, chunk digests, tail digest. |
| Clause | One term or phrase of a text query, possibly negated. Clauses are ANDed. |
| Commit payload | The string Tantivy stores with a commit; JLD writes `"<update_id>:<manifest digest>"`. |
| Cursor | `(file_no, offset)` of a record; `--after` resumes a filter-only search past it. |
| Disjunction-max | A query whose score is the maximum over its sub-queries; used to take the best field per clause. |
| Fast field / column | A per-document typed value stored in a columnar form for cheap reads (`__ln`, `__off`, integers, datetimes, booleans). |
| Field error | A value rejected for a declared pointer because of its type, range or size; counted, not fatal. |
| Fieldnorm | Per-document token count of a text field, used by BM25 and by `metadata` for coverage. |
| File number | Stable per-collection `u32` assigned when a path is first indexed; used internally for ordering and `__filegen`. Not part of the ID. |
| Generation (collection) | A self-contained `g-<n>/` index directory; `CURRENT` names the active one. |
| Generation (file) | Per-file counter bumped on replacement; part of the ID. |
| Manifest | The immutable JSON describing one snapshot's files, versions and bookkeeping. |
| Payload | The original record bytes stored in compressed blocks. |
| Pending tail | Unterminated trailing bytes of an append-only file, not yet committed. |
| Plan | Per-file decision for one update: carry, append or replace; or the `--explain` description of a query. |
| Racy mtime | An mtime within 2 s of now or with whole-second granularity; not trusted for change detection. |
| Record | One physical line that is a JSON object. |
| Record error | A line that is not a valid record; skipped and counted. |
| Segment | A Tantivy index unit; searches run per segment and merge their top-K heaps. |
| Snapshot | A pinned (commit, manifest) pair; the unit of consistent reading. |
| Term dictionary | The sorted list of distinct terms of a field with postings; `metadata` and inverted range filters read it. |
| Trusted stat | `(dev, ino, size, mtime_ns)` with a fine-grained, non-racy mtime; the fast path for unchanged files. |
| Update | One atomic snapshot transition; also the CLI command that runs it. |
| `__filegen` | System term `"<file_no>:<generation>"` on every document; whole-file deletes and positional lookups use it. |
