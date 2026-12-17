# TUI session picker — terminal captures and timings

Environment: Linux, Node 24+, `vercel-labs/tui` 0.5.2, fixed clock
`2026-12-16T10:00:00Z` in `tui/scripts/capture.ts`, synthetic content only (no personal sessions).
Raw captures: [`tui-picker-before.txt`](tui-picker-before.txt) (old sidebar UI) and
[`tui-picker-after.txt`](tui-picker-after.txt) (new picker + query/Inspect).

## Before (sidebar UI, 80×24)

The old screen spent ~18 columns on a permanent Sources sidebar, repeated scope/destination in
the header, truncated the query hint and footer, and put five metadata rows above conversation
turns. Raw file includes 48×10, 64×16, 80×24, 119×30, 120×30 and 130×32.

```text
 JLD sessions scope <all sessions> · 2 sources  →  dest /tmp/out
 Sources           Search sessions in <all sessions>  (title, pro    3 sessions
 <all sessions>    Format      Title                           Updated
 pi                pi          Recover migration after timeout 2026-12-16 09:36
 claude            pi          Investigate billing migration … 2026-12-16 08:40
                   pi          Retry the database backfill     2026-12-14 17:12










                   ────────────────────────────────────────────────────────────
                   Title    Recover migration after timeout
                   Format   pi · Source pi · Id migration
                   Project  /work/shop
                   Model    zai / glm-5 · Updated 2026-12-16 09:36
                   Path     /tmp/jld-demo/migration.jsonl
 tab focus  ↑↓ select  ctrl+r rename  ctrl+o edit  ctrl+g migrate  ctrl+t dest…
 select a source in the sidebar, then type in the search field · 2 sources confi
```

## After (session picker, 80×24)

```text
 JLD  Sessions                                                  3 · All sources
────────────────────────────────────────────────────────────────────────────────
  Today
 › Recover migration after timeout
   09:36 · pi · shop · 5 messages
   Investigate billing migration lock
   08:40 · Claude · billing · 3 messages
  Dec 14
   Retry the database backfill
   17:12 · Codex · shop · 2 messages







 ──────────────────────────────────────────────────────────────────────────────
 Find  Search titles and messages…
 ──────────────────────────────────────────────────────────────────────────────
 First   You: The migration lock timed out again on the December migration. Wh…
 Last    Assistant: Migration completed in 4 minutes with the chunked backfill…

 Enter Inspect F1 Help F4 Sources Ctrl+G Migrate ↑↓ Select
```

## After query and Inspect (80×24 and 130×32)

Query `migration lock` at 130×32 (list left, conversation right):

```text
 JLD  Sessions                                                                                               2 of 3 · All sources
──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
 › Recover migration after timeout                         │ Recover migration after timeout
   09:36 · pi · shop · 5 messages                          │ pi · Match 1 of 2
   Investigate billing migration lock                      │ › You
   08:40 · Claude · billing · 3 messages                   │   The migration lock timed out again on the December migration. What
                                                           │   finally fixed this last week?
                                                           │
                                                           │ Assistant
                                                           │   Raising the lock timeout would not have helped. The fix is to
                                                           │   split it into chunks of 1000 so the lock is released between
                                                           │   chunks.
                                                           │
                                                           │ Tool bash
                                                           │
                                                           │ › Assistant
                                                           │   Migration completed in 4 minutes with the chunked backfill and no
                                                           │   lock timeout.
                                                           │
                                                           │ You
                                                           │   Great, ship it.
                                                           │
                                                           │
                                                           │
                                                           │
 ──────────────────────────────────────────────────────────│
 Find  migration lock                                      │
 ──────────────────────────────────────────────────────────│
 Match   You: The migration lock timed out again on the De…│
 Context Assistant: Raising the lock timeout would not hav…│
 Last    Assistant: Migration completed in 4 minutes with …│
 Enter Inspect F1 Help F4 Sources Ctrl+G Migrate ↑↓ Select Esc Clear
```

Inspect at 80×24 (full-screen read-only reader; metadata toggle `i` is off):

```text
 JLD  Inspect                                              2 of 3 · All sources
────────────────────────────────────────────────────────────────────────────────
 Inspect · Recover migration after timeout
 pi · Match 1 of 2
 › You
   The migration lock timed out again on the December migration. What finally
   fixed this last week?

 Assistant
   Raising the lock timeout would not have helped. The fix is to split it into
   chunks of 1000 so the lock is released between chunks.

 Tool bash

 › Assistant
   Migration completed in 4 minutes with the chunked backfill and no lock
   timeout.

 You
   Great, ship it.



 F1 Help ↑↓ Scroll Ctrl+G Migrate n/N Match Esc Back i Info
```

Raw `tui-picker-after.txt` contains every size at empty search (48×10 minimal, 64×16 compact,
80×24 stacked, 119×30 stacked, 120×30 wide, 130×32 wide) plus query and Inspect at 80×24 and
130×32. Every line in the capture test matrix fits the terminal cell width, including CJK and
combining titles. `colors:"none"` keeps the `›` selection marker and bold/underline cues.

## Reproduce without personal histories

```sh
cargo build --release -p jld-cli
cd tui && npm ci && npm test && npm run check && npm run build

sandbox=$(mktemp -d)
HOME="$sandbox/home" XDG_CONFIG_HOME="$sandbox/config" XDG_CACHE_HOME="$sandbox/cache" \
  ../target/release/jld demo --dir "$sandbox/demo" --yes
HOME="$sandbox/home" XDG_CONFIG_HOME="$sandbox/config" XDG_CACHE_HOME="$sandbox/cache" \
  ./jld-tui --jld ../target/release/jld \
  --source "$sandbox/demo/sessions/pi" \
  --source "$sandbox/demo/sessions/claude-code"
```

Type `migration lock`, choose the fixing conversation with `↓`, press `Enter`, read the
surrounding exchange, press `Esc` to return, press `Ctrl+G` to see the copy confirmation (Esc
cancels), then `Ctrl+C` to quit. No source file is modified by browsing or inspection.

## Warm-catalog timings (informational)

`node scripts/measure.ts` on a synthetic 1,000-session warm catalog (30 trials, default 30 ms
debounce, Node test app, includes debounce and render settle; not asserted in CI):

| Measure | Median | p95 |
| --- | ---: | ---: |
| Input-to-render search feedback | 43.57 ms | 45.07 ms |
| Selection-to-cached-preview | 4.29 ms | 5.42 ms |

The old 180 ms debounce was replaced with 30 ms because filtering is local over cached catalog
text and no CLI process runs per keystroke. Timings are machine-dependent and separate from
release-gate evidence.

## Real PTY smoke

`python3 tui/scripts/pty-smoke.py` runs `node app.ts` in a real pseudo-terminal against an
isolated `jld demo` sandbox and asserts: launch → type `migration lock` → Enter opens Inspect →
Esc returns to the picker → Ctrl+G opens the migrate confirmation (not Inspect) → Esc cancels →
Ctrl+C exits 0, with source and config files byte-identical before and after. Passed locally.


## Review N · before/after evidence for the six fixes

Real-catalog renders below use an isolated `jld demo` sandbox and the actual `JldBackend` +
Rust catalog (`tui/scripts/capture-real.ts`, fixed clock `2026-12-16T10:00Z`, raw output in
`tui-picker-real-catalog.txt`). Fast regression tests live in `tui/test/ui.test.ts`,
`tui/test/backend.test.ts`, `tui/test/query.test.ts` and `tui/test/real-catalog.test.ts`;
Rust timestamp coverage is in `crates/jld-convert/tests/convert.rs`.

| Finding | Before reproduction | After evidence |
| --- | --- | --- |
| 1 · Here filters by session cwd | Failing N1 regression with two identically named projects: Tab showed `8 · All sources` and included `other/shop` + missing-cwd sessions. | N1 passes: All → Here → All and pi-only Here show only `work/shop` sessions across pi/Claude, exclude missing/other cwd, preserve query/source, counts update (`4 · All sources · Here` in real demo below). |
| 2 · Changed query selects row one | Failing N2: selecting billing then typing `migration lock` kept `billing` selected. | N2 passes: changed query selects row one and Enter opens it; manual navigation survives same-query refresh and Inspect → Esc; delayed old response and Enter during debounce no longer open/restore old selection. |
| 3 · Center excerpts on match | Failing query test returned `intro intro …` without `needle` for `"intro ".repeat(60) + "needle"`. | N3 passes: summary helper and rendered 80×24/130×32 screens show `needle` for start/middle/end, quoted phrase, exclusions and wide Unicode; excerpts re-centered at actual label/speaker width. |
| 4 · Matches beyond reader limits | Old reader stopped after first 4000 turns / 8 MiB and omitted the tail. | N4 passes: fixture turn 4100 and a >8 MiB fixture open on the unique match with ±2 surrounding turns; summary/Inspect show Partial + accurate full totals (e.g. `4205 messages`, `Partial N of 4205 turns`), obsolete reads cancel. |
| 5 · Recorded activity dates | Demo conversations with identical file mtimes all displayed the same time/date. | Rust catalog exposes `last_activity_at` (latest valid event; `updated_at`/mtime fallback) while preserving `updated_at`; real demo now groups Dec 11 / Dec 10 / Dec 5 / Dec 3, and a copied old transcript stays on Dec 3 rather than Today. |
| 6 · Failed background refresh | Warm cache background failure cleared the flag without retaining the cause. | `refreshErrors()` retains the source error while cached results stay usable; UI warns `Stale: pi: source unavailable (Ctrl+L retry)`, persists across queries, and clears on recovery via Ctrl+L or source removal; exercised with real `JldBackend` rejection. |

### Updated real synthetic catalog · 80×24 (Here)

```text
 JLD  Sessions                                           4 · All sources · Here
────────────────────────────────────────────────────────────────────────────────
  Dec 11
 › Also check the billing migration lock settings.
   14:01 · pi · shop · 2 messages
  Dec 10
   The migration lock timed out again on the December migration. What finally …
   09:37 · pi · shop
  Dec 5
   The migration lock timed out last night on the shop database. Can you fix i…
   22:00 · Claude · shop
  Dec 3
   Run the December migration for the shop database.
   09:11 · pi · shop



 ──────────────────────────────────────────────────────────────────────────────
 Find  Search titles and messages…                               Tab All [Here]
 ──────────────────────────────────────────────────────────────────────────────
 First   You: Also check the billing migration lock settings.
 Last    Assistant: The billing migration uses a shorter lock; nothing to cha…

 Enter Inspect F1 Help F4 Sources Ctrl+G Migrate ↑↓ Select
```

### Updated real synthetic catalog · 130×32 (query + Inspect)

```text
 JLD  Sessions                                                                                               5 of 5 · All sources
──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
 › The migration lock timed out again on the December migr…│ The migration lock timed out again on the December migration. What …
   Dec 10, 2026 09:37 · pi · work/shop · 5 messages        │ pi · Match 1 of 3
   We rolled back the migration lock change in this shop p…│ › You
   Dec 5, 2026 16:01 · pi · other/shop                     │   The migration lock timed out again on the December migration. What
   Also check the billing migration lock settings.         │   finally fixed this last week?
   Dec 11, 2026 14:01 · pi · work/shop                     │
   Run the December migration for the shop database.       │ Assistant
   Dec 3, 2026 09:11 · pi · work/shop                      │   Raising the lock timeout would not have helped: the backfill held
   The migration lock timed out last night on the shop dat…│   the lock across the entire batch. The fix is to split it into
   Dec 5, 2026 22:00 · Claude · work/shop                  │   chunks of 1000 so the lock is released between chunks.
                                                           │
                                                           │ › Assistant
                                                           │   I'll run the migration in smaller chunks so no batch holds the
                                                           │   lock for the whole run.
                                                           │
                                                           │ Tool bash
                                                           │
                                                           │ › Assistant
                                                           │   Migration completed in 4 minutes with the chunked backfill and no
                                                           │   lock timeout. I'll make --chunk-size the default.
                                                           │
                                                           │ You
                                                           │   Great, ship it.
 ──────────────────────────────────────────────────────────│
 Find  migration lock                        Tab [All] Here│
 ──────────────────────────────────────────────────────────│
 Match   You: The migration lock timed out again on the D… │
 Context Assistant: Raising the lock timeout would not ha… │
 Last    Assistant: Migration completed in 4 minutes with… │
 Enter Inspect F1 Help F4 Sources Ctrl+G Migrate ↑↓ Select Tab All/Here Esc Clear
```

```text
 JLD  Inspect                                                                                                5 of 5 · All sources
──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
 › The migration lock timed out again on the December migr…│ Inspect · The migration lock timed out again on the December migrat…
   Dec 10, 2026 09:37 · pi · work/shop · 5 messages        │ pi · Match 1 of 3
   We rolled back the migration lock change in this shop p…│ › You
   Dec 5, 2026 16:01 · pi · other/shop                     │   The migration lock timed out again on the December migration. What
   Also check the billing migration lock settings.         │   finally fixed this last week?
   Dec 11, 2026 14:01 · pi · work/shop                     │
   Run the December migration for the shop database.       │ Assistant
   Dec 3, 2026 09:11 · pi · work/shop                      │   Raising the lock timeout would not have helped: the backfill held
   The migration lock timed out last night on the shop dat…│   the lock across the entire batch. The fix is to split it into
   Dec 5, 2026 22:00 · Claude · work/shop                  │   chunks of 1000 so the lock is released between chunks.
                                                           │
                                                           │ › Assistant
                                                           │   I'll run the migration in smaller chunks so no batch holds the
                                                           │   lock for the whole run.
                                                           │
                                                           │ Tool bash
                                                           │
                                                           │ › Assistant
                                                           │   Migration completed in 4 minutes with the chunked backfill and no
                                                           │   lock timeout. I'll make --chunk-size the default.
                                                           │
                                                           │ You
                                                           │   Great, ship it.
 ──────────────────────────────────────────────────────────│
 Find  migration lock                        Tab [All] Here│
 ──────────────────────────────────────────────────────────│
 Match   You: The migration lock timed out again on the D… │
 Context Assistant: Raising the lock timeout would not ha… │
 Last    Assistant: Migration completed in 4 minutes with… │
 F1 Help ↑↓ Scroll Ctrl+G Migrate n/N Match Esc Back i Info
```

### Final verification (review N)

- TUI tests: **47 passed, 0 failed** (`npm test`)
- `npm run check`: exit 0; scriptc reported **12 differs-from-Node site warnings** plus existing unverified-type/dynamic-tier diagnostics (no errors)
- `npm run build`: exit 0
- `JLD_BIN=… JLD_TUI_BIN=… python3 tui/scripts/pty-smoke.py`: passed (native PTY; files unchanged)
- `cargo fmt --all -- --check`: passed; `cargo test -p jld-convert`: 7 + 5 + 5 passed;
  `cargo test -p jld-cli --test convert`: 5 passed
- Warm-catalog timings (1,000 sessions, 30 trials, 30 ms debounce): input-to-render p95
  **45.07 ms** (target <100 ms), selection-to-cached-preview p95 **5.42 ms** (target <150 ms).

### Remaining limitations

- Partial reader windows are bounded (4000 turns / 2 MiB complete; up to 600 retained turns/
  windows when partial) and scan the whole file per changed query; huge multi-hundred-MB
  transcripts may still take time proportional to file size, though memory stays bounded.
- Message counts are accurate for fully streamed files; only the selected session gets a
  message count before it has been read.
- Unsupported generic schemas still fall back to the raw-editor hint; no native resume, Git
  metadata, pinning or project-scoped recall was added.


## Re-evaluation · distributed terms and large valid records

Both defects were reproduced with real `jld convert --list --json --with-search-text` +
`filterSessionList` + `readVisibleTurns` and rendered real-catalog picker tests at 80×24 and
130×32 (`tui/test/real-catalog.test.ts`, `tui/test/backend.test.ts`).

| Reader defect | Before reproduction | After evidence |
| --- | --- | --- |
| Distributed terms across turns | Query `strontium palladium` over 4,010 pi messages (terms at zero-based 2,200/2,201): catalog matched one session, but reader required both terms in one turn and retained none of the terms (only edge turns). | Reader tracks each positive clause independently with bounded per-clause windows (4 matches/clause, 600 retained turns total): both turns and ±2 context are retained, `totalMatches=2`, no malformed lines; frequent-first-term query `blah palladium` still retains `palladium`; Inspect shows `Match 1 of 2` (`strontium`) and `n` reaches `Match 2 of 2` (`palladium`); summary says other terms match in another turn. |
| Valid >1 MiB JSONL record | `"abc ".repeat(350000) + "needle"` lost its tail when the 1 MiB remaining-buffer reset dropped part of the valid record; reader reported two malformed lines and complete coverage with only two turns. | Records up to the documented 2 MiB line limit buffer across 64 KiB chunks and parse once: 3 turns, 0 malformed, 0 oversized, complete coverage, `needle` excerpt with `hello`/`done` context at both widths; records over the limit are skipped once to the next newline as `oversized=1` (not malformed) and mark partial coverage, labelled separately in summary/Inspect. |

### Reader memory and cold-read latency

`node scripts/measure-reader.ts` runs each fixture in a fresh Node process with cold reader
cache; RSS includes the ~92 MB Node/import baseline. Documented memory bounds: 64 KiB read
chunks, 2 MiB per-line limit, 2 MiB / 4000-turn complete retention, 600-turn partial window cap.

| Fixture | Cold read | Peak RSS | Baseline RSS | Retained / total turns | Result |
| --- | ---: | ---: | ---: | ---: | --- |
| 4,010 split-term turns | 22.53 ms | 96.2 MB | 91.7 MB | 10 / 4010 | partial, 2 matches, 0 malformed |
| 1.4 MB valid line | 96.27 ms | 181.8 MB | 92.8 MB | 3 / 3 | complete, 1 match, 0 malformed |
| 5 MB oversized line | 98.90 ms | 94.6 MB | 91.5 MB | 2 / 2 | partial, `oversized=1`, 0 malformed |

Warm picker timings remain below the original targets: input-to-render p95 **45.07 ms**
(target <100 ms), cached selection-to-preview p95 **5.42 ms** (target <150 ms).

Re-evaluation verification: **47 TUI tests passed**; `npm run check` exit 0 with the same 12
scriptc differing-site warnings plus existing unverified-type/dynamic diagnostics; `npm run
build` exit 0; native PTY smoke passed; `cargo fmt --all -- --check` passed;
`cargo test -p jld-convert` and `cargo test -p jld-cli --test convert` passed.
