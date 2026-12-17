# jld-tui — session picker and read-only conversation inspector

The MCP stdio server for agents is the separate top-level [`mcp/`](../mcp/README.md) package (`jld-mcp`).

A keyboard-first terminal app built with [`vercel-labs/tui`](https://github.com/vercel-labs/tui)
for finding a past conversation in configured session directories. It browses **configured
source catalogs only** — it is not the project-approved `jld recall` view and it never broadens
recall scope.

## The default screen

One selection, one active query, one visible scope. No permanent sidebar and no metadata dump
above the conversation.

```text
 JLD   Sessions                                     3 of 42 · All sources
 ──────────────────────────────────────────────────────────────────────────
 Today
 › Recover migration after timeout
   09:36 · pi · shop · 5 messages

   Investigate billing migration lock
   08:40 · Claude · billing · 3 messages

 Dec 14
   Retry the database backfill
   17:12 · Codex · shop · 2 messages

 ──────────────────────────────────────────────────────────────────────────
 Find  migration lock|                                Tab [All] Here
 ──────────────────────────────────────────────────────────────────────────
 Match   The migration lock timed out again. What fixed it last week?
 Context Raising the timeout would not have helped…
 Last    Migration completed in 4 minutes with no lock timeout.

 ↑↓ Select   Enter Inspect   Ctrl+G Migrate   F4 Sources   F1 Help
```

- **Header** — JLD, view, filtered/available counts and the scope. Shows `partial` or a quiet
  `Refreshing…` indicator; destination and absolute paths stay out of the header.
- **Rows** — title (falling back to the first visible prompt, then “Untitled session”),
  metadata line with local time, agent, directory basename (colliding basenames gain the
  shortest distinguishing parent suffix), visible message count when known and branch only when
  recorded. Missing fields and their separators are hidden. Dates, grouping and recency prefer
  the latest valid recorded conversation activity (`last_activity_at` from the catalog) and fall
  back to `updated_at`/file modification time when missing or malformed, so copying an old
  transcript does not move it to Today. Empty search groups by local day (Today, Yesterday,
  then an unambiguous date; unknown dates last). Search keeps backend order and uses inline
  dates when results cross days.
- **Search** — focused at launch, so typing starts immediately. Placeholder is
  `Search titles and messages…` only when empty. Long queries keep the caret/end in view.
  Positive terms get a bold + underline cue in titles and excerpts; excluded terms are never
  highlighted. Phrase (`"..."`), exclusion (`-term`) and AND semantics match the catalog search.
- **Summary** — empty query shows the first prompt and last visible reply. During search it
  prioritises the matching excerpt, then a neighbouring or first/last turn, deduplicated and
  speaker-labelled. It marks title-only and metadata-only matches honestly and says when terms
  span turns (`Other query terms match in N other turn(s)`); it never infers success.
- **Footer** — only currently usable actions, drawn from the same definitions as `F1` help and
  hidden from lowest priority when space is short. Enter, F1 and F4 Sources always fit.
  Transient status replaces the hints row, never the active input; errors stay until the next
  successful action or Esc dismissal.

## Responsive layout

| Terminal | Layout |
| --- | --- |
| 120+ columns and 24+ rows | List left (~46%, min 48 cols), conversation right (~54%, min 48 kept for list). Search below the list; right pane opens at the match (or first prompt without a query). |
| 80–119 columns and 20+ rows | Stacked list, search, up to three summary lines. 80×24 shows at least four two-line same-day rows plus search, summary and footer. |
| 50–79 columns or 12–19 rows | Compact list: metadata collapses to time · agent; one-line rows when height is tight; one summary line when space permits. |
| Under 50 columns or 12 rows | Minimal picker: input, one-line selection, Enter/F1/F4 Sources; summary hidden. |
| Under 32×8 | Resize hint (`Resize to at least 32×8`) and `Ctrl+C quits`. |

Resizing reflows without resetting query, scope, selection or inspected turn; the reader keeps
its anchored turn by identity when wrapping changes. Dialogs clamp to the screen and scroll.

## Keyboard contract

| Picker key | Action |
| --- | --- |
| Printable text, paste, Backspace, ←/→, Home/End | Edit the query. Typing `q r a x m o` only edits text. |
| ↑ / ↓, Page Up / Page Down | Move selection without moving input focus (no wrap at ends). |
| Enter | Open read-only **Inspect** on the selected session. |
| Tab / Shift+Tab | Toggle the **Here** directory filter: shows only sessions whose normalized working directory equals the startup directory, across the selected source(s). Source selection and query are preserved; missing directory metadata is excluded. Hidden when no selected source has a session in the startup directory. Here is a browsing filter, never a project authorization boundary. |
| F4 | Open the **Sources** drawer (All, names, directories, counts). Arrows browse, Enter applies, Esc cancels. |
| F2 / F3 | Add a source directory / confirm removal of a specific source. F3 on All opens the Sources drawer to choose. Removing a source never deletes transcripts. |
| Ctrl+G | Open **Migrate**. Shows the selected session, target agent and destination, then requires an explicit confirmation step before copying. Sources are never modified. |
| Ctrl+R / Ctrl+O (Ctrl+E alias) | Rename title / edit raw transcript in `$VISUAL`/`$EDITOR`. |
| Ctrl+T / Ctrl+Y / Ctrl+L | Set custom destination / copy session path / refresh catalog. |
| F1 | Contextual, scrollable help (picker or Inspect); includes changed bindings and how to quit. |
| Esc | Close topmost overlay → exit Inspect → clear query (or dismiss error) → quit picker. |
| Ctrl+C | Quit cleanly and restore terminal state. |

**Changed from the sidebar version:** single-letter actions (`a x r o e m g ?`), plain `q` quit,
Tab focus traversal, and the `Ctrl+M` migrate alias are retired. Entries open Inspect with
Enter; `Ctrl+G` is the only migrate shortcut. Dialogs keep normal Tab focus traversal.

### Inspect

Read-only conversation view. Narrow screens show it full-screen; wide screens keep the list
beside an expanded reader. Header shows title, source and `Match N of M` (or `Title-only match`
/ `No message match`). `↑↓ PageUp/PageDown Home/End` scroll, `n`/`N` jump between matching
turns, `i` toggles metadata (path, ID, model, timestamps, source), `Ctrl+G` opens migration,
`F1` opens help, `Esc` returns to the picker with the same selection and scroll position.

## Privacy and data

- The catalog uses the existing bounded
  `jld convert --source DIR --list --json --with-search-text` scan, cached per source in memory
  and `~/.cache/jld-tui/catalog.json` (`$XDG_CACHE_HOME` / `$JLD_TUI_CACHE`, mode 0600).
  Warm starts render immediately, show a quiet `Refreshing…`, keep usable results with a
  persistent `Stale: <source>: <error> (Ctrl+L retry)` warning when a partial or background
  refresh fails, and report hard failures as an error state. `Ctrl+L` retries stale sources;
  the warning clears only when that source recovers or is removed. Previously cached catalogs
  without `last_activity_at` keep working and fall back to `updated_at`.
- Typing searches cached metadata/search text locally — no CLI process is spawned per keystroke.
  A changed query selects the first result when its refresh lands; same-query refreshes and
  Inspect → Esc preserve manual navigation, and obsolete/delayed reads or refreshes are
  discarded (never restoring an older selection or opening the previous session).
- The reader streams the **selected file only** asynchronously in 64 KiB chunks with a bounded
  LRU cache keyed by mtime/size. Small transcripts keep every visible turn (up to 4000 turns /
  2 MiB); larger transcripts keep bounded edge + per-positive-clause evidence windows (up to
  four windows per positive clause, 600 retained turns total) so distributed terms across
  turns remain reachable and a frequent term cannot exhaust the budget before a rare one.
  The whole file is still scanned for accurate total turn/message/match counts. Partial
  coverage is labelled in both summary and Inspect with retained/total counts (and oversized
  records reported separately); navigation away cancels obsolete reads via cancellation
  polling. Single JSONL lines up to a documented 2 MiB are buffered and parsed across chunks;
  larger records are skipped once to the next newline as unsupported size, distinguished from
  malformed JSON, and mark coverage partial. Appending a record invalidates the cache on the
  next read.
- Never shown in the reader or summary: hidden reasoning/thinking, system or developer
  messages, raw tool arguments, tool results/output payloads, images, attachments or injected
  wrappers. Tool calls appear only as collapsed names (`Tool bash`). `Ctrl+O` remains the
  explicit raw-editor escape hatch.
- Unsupported schemas and missing/moved files have their own fallback messages and offer the
  raw editor; they never silently show stale text. Actions revalidate the selected session.

## Install, run and demo

```sh
# from the repository root
cargo build --release -p jld-cli

cd tui
npm ci
npm test
npm run check
npm run build

# disposable first-run demo without touching personal histories
sandbox=$(mktemp -d)
HOME="$sandbox/home" XDG_CONFIG_HOME="$sandbox/config" XDG_CACHE_HOME="$sandbox/cache" \
  ../target/release/jld demo --dir "$sandbox/demo" --yes
HOME="$sandbox/home" XDG_CONFIG_HOME="$sandbox/config" XDG_CACHE_HOME="$sandbox/cache" \
  ./jld-tui --jld ../target/release/jld \
  --source "$sandbox/demo/sessions/pi" \
  --source "$sandbox/demo/sessions/claude-code"
```

Then type `migration lock`, use `↓` to pick the conversation that fixed it, press `Enter`,
read the surrounding exchange, press `Esc`, press `Ctrl+G` to see the copy confirmation (press
`Esc` to cancel), and `Ctrl+C` to quit. `--source` is repeatable; `--dest DIR` sets the custom
migration destination; `--jld PATH` chooses the `jld` binary (default `$JLD_BIN` or repository
`target/{release,debug}/jld`; stale binaries without `jld convert` are skipped). `--help` and
`F1` both derive their picker key list from the same action definitions.

Sources and destination persist in `~/.config/jld-tui/sources.json` (or
`$XDG_CONFIG_HOME/jld-tui/sources.json` / `$JLD_TUI_CONFIG`). First run seeds existing standard
directories (`~/.claude/projects`, `~/.pi/agent/sessions`, `~/.codex/sessions`) when present;
a directory entered with `--source` or F2 is saved the same way.

## Formats and limitations

- **Claude Code, pi, Codex** and inferred generic JSONL schemas are supported for browsing,
  reader turns and rename (Claude Code `ai-title`, pi `session_info`, Codex
  `session_index.jsonl`, generic title/name field). Conversion via `jld convert` remains
  separate; migration copies through `jld convert` after confirmation.
- Message counts and branch appear only when known (reader counts visible user/assistant
  messages for the selected session; unknown values are omitted). No Git metadata, analytics,
  native resume or project-scoped recall is added here.
- Raw editing is still raw JSONL editing in `$EDITOR`; browsing, Inspect and migration never
  invoke the editor or modify source files.
- Reader coverage is bounded (4000 turns / 2 MiB retained; larger files keep bounded edge and
  per-clause match windows, up to 600 turns, and report partial coverage with accurate totals,
  including separate oversized-line counts); unsupported schemas use the explicit fallback.

## Test, measure, capture and build

```sh
npm test                    # backend, config, query, launcher and createTestApp UI tests
npm run check               # typecheck and native compile check
npm run build               # native binary ./jld-tui (needs clang/linker; honors SCRIPTC_LINKER)
node scripts/measure.ts     # 1,000-session warm-catalog timings (informational)
TZ=UTC node scripts/capture.ts   # deterministic terminal captures (fixed clock, synthetic data)
TZ=UTC node scripts/capture-real.ts  # 80x24/130x32 renders with the real jld catalog
node scripts/measure-reader.ts       # cold-read latency + peak RSS on large reader fixtures
python3 scripts/pty-smoke.py     # real-PTY launch → type → Enter → Esc → Ctrl+G smoke test
```

Machine-dependent timings are informational and are not asserted in CI. See
`bench-results/tui-picker-captures.md` for the before/after renders at 48×10 through 130×32
and the measured warm-catalog timings.
