# N · Session picker implementation review

## Re-evaluation · 2026-12-16

**Next assignment for the implementing agent** — Read this section first. Keep findings 1, 2, 3, 5 and 6 closed. The original turn-count and file-size tests for finding 4 pass, but two additional cases below still lose evidence. Address these before closing reader coverage. Preserve the picker design.

The real synthetic demo at 80×24 and 130×32 now opens the December 10 result first for `migration lock`. Here narrows five sessions to four at 80×24. All 44 TUI tests ran and passed, including real catalog integration. The converter and CLI conversion suites passed 17 tests combined. The existing native binary passed the PTY smoke test. The compiler check passed with warnings about unverified type conversions and four potentially hot untyped functions. The warm 1,000-session benchmark over 30 trials measured 44.91 ms p95 input to render and 6.05 ms p95 selection to cached preview. These timings exclude cold scans of large files.

### Remaining work on finding 4

Both cases below reproduced with synthetic pi v3 JSONL. Use a session header and user message records with unique IDs and text content blocks. Run the real Rust catalog with `convert --list --json --with-search-text`, apply `filterSessionList`, and compare with `readVisibleTurns` using the same query. Each catalog returned one matching session while the reader retained none of the queried text.

- [x] **Preserve matches distributed across turns.** Generate 4,010 messages containing “blah” except for zero-based positions 2,200 and 2,201 containing “strontium” and “palladium” respectively. Search for `strontium palladium`. Only four edge turns survive. In [backend.ts](../../tui/src/backend.ts#L972), the reader currently requires every term in one turn before retaining a match window. Keep bounded evidence per positive clause, respect phrases and exclusions, and make both hits reachable in Inspect. Show that the terms span turns. Test that a frequent first term cannot exhaust the budget before a rare second term.
- [x] **Handle valid large JSONL records.** Generate three messages containing “hello”, then `"abc ".repeat(350000) + "needle"`, then “done”. Search for `needle`. The reader returns two turns, counts two malformed lines and reports complete coverage. [The buffer reset](../../tui/src/backend.ts#L1036) discards part of a valid record. Handle this fixture within a documented memory budget, show the matching excerpt with context, and report zero malformed lines. If larger records exceed a supported limit, skip to the next newline exactly once, distinguish unsupported size from invalid JSON, and report partial coverage.

Add backend and rendered picker regression tests at both widths. Verify the matched text, navigation to the evidence, coverage labels and cancellation. Rerun the verification commands below and report peak memory and cold-read latency on these fixtures separately from warm picker timings.

**Agent assignment** — Read this review and [the original picker spec](M-session-picker.md). Fix the six findings below in priority order. Reproduce each issue before editing, add regression coverage, then mark the item complete only after verification. Preserve the current layout, keyboard bindings and performance targets. Keep unrelated work intact.

## Review baseline · 2026-12-16

**Verdict · 8/10.** The redesign makes conversations easier to scan and inspect. Keep immediate typing, two-line results, the Sources drawer, read-only Inspect, responsive split view and separate migration confirmation. The biggest remaining gap is how those interactions behave with real catalog data.

The review passed 31 TUI tests and the native PTY smoke test. The compiler check completed with warnings. On 1,000 synthetic warm sessions across 30 trials, p95 was 90.34 ms for input to render and 15.36 ms for cached selection to preview. These observations describe the reviewed build. Remeasure after the fixes. See the [terminal captures](../../bench-results/tui-picker-captures.md).

## Priority 1 · Open the right conversation

- [x] **1. Make Here filter by session working directory.** Reproduced with the demo. From `work/shop`, Tab left the picker on All and included `other/shop`. In [ui.ts](../../tui/src/ui.ts), `hereSource` compares the startup directory with the source storage directory. Treat source selection and directory filtering as independent state. Compare normalized session `cwd` with the startup directory across the selected sources. Exclude unknown directories from Here. Preserve the query and source when toggling. Update help and the TUI README.

  **Pass when** a fixture with pi and Claude sessions for two identically named projects shows only the correct project's sessions in Here. Test All → Here → All, then repeat with just pi selected. Verify counts, Tab, Shift+Tab and missing cwd. Here remains a browsing filter, never a project authorization boundary.

- [x] **2. Select the first result for a changed query.** In the real demo, searching `migration lock` put the useful session first but kept the fifth result selected. The refresh path in [ui.ts](../../tui/src/ui.ts) reuses `previousPath` even after query edits. Separate query changes from background refreshes.

  **Pass when** a lower-ranked row selected before typing remains among the matches but the new query selects row one. Enter opens that row. Manual navigation survives same-query refresh and Inspect → Esc. A delayed response cannot restore an older selection or open the previous session during debounce.

- [x] **3. Center excerpts on the match.** Reproduced with a message containing `"intro ".repeat(60) + "needle"`. Searching for `needle` produced a Match line without the word. [query.ts](../../tui/src/query.ts) clips the first 220 characters. Use positive match offsets and the actual available terminal width after labels and speaker names. Keep the match visible through final rendering.

  **Pass when** matches near the beginning, middle and end of long turns remain visible at 80×24 and 130×32. Cover quoted phrases, exclusions, split turns and wide Unicode. Assert on the rendered screen as well as the summary helper.

## Priority 2 · Keep evidence accessible and trustworthy

- [x] **4. Reach matches beyond the reader limits.** [backend.ts](../../tui/src/backend.ts) reads the first 4,000 visible turns or 8 MiB. A catalog hit can be outside that prefix. Add bounded, match-aware streaming or seekable windows. Preserve cancellation, memory bounds and visible-content filtering. Make incomplete coverage clear in both summary and Inspect.

  **Pass when** separate fixtures with a unique match after turn 4,000 and after byte 8 MiB both open on the match with surrounding context. Confirm navigation away cancels or discards obsolete reads. Never label a partial count as a complete transcript total.

- [x] **5. Prefer recorded session activity for dates.** Demo conversations from different days displayed the same time. Inspect the timestamp producers in [jld-convert](../../crates/jld-convert/src/) and the picker ordering in [ui.ts](../../tui/src/ui.ts). Prefer the latest valid conversation event time for display, grouping and recency. Fall back to file modification time when needed. Preserve cache invalidation and existing CLI timestamp contracts.

  **Pass when** two sessions with identical file modification times and different recorded dates group and sort correctly. Copying an old transcript must not move it to Today. Test missing and malformed timestamps, timezone boundaries and previously cached catalogs.

- [x] **6. Surface failed background refreshes.** In [backend.ts](../../tui/src/backend.ts), `ensureCatalog` clears the background flag and notifies listeners on failure without retaining the cause. Keep cached results usable, identify the stale source, show a concise error and offer Ctrl+L to retry. Clear the warning only when that source recovers or is removed.

  **Pass when** a warm disk cache followed by a failed background refresh displays a persistent stale warning while another source remains usable. A subsequent successful refresh updates the results and clears the warning. Exercise the real backend's rejection path.

## Verification and handoff

Use temporary HOME, XDG directories, config and cache paths. Generate disposable transcripts with `jld demo` and purpose-built fixtures. Exercise the actual `JldBackend` and Rust catalog in integration tests alongside fast fake-backend tests. Never use personal transcripts. Run from the repository root with Node 24+ and TUI dependencies installed.

```bash
cargo build -p jld-cli
cargo test -p jld-convert
cargo test -p jld-cli --test convert
(cd tui && npm test && npm run check && npm run build)
JLD_BIN="$PWD/target/debug/jld" JLD_TUI_BIN="$PWD/tui/jld-tui" python3 tui/scripts/pty-smoke.py
(cd tui && node scripts/measure.ts)
```

Attach before/after evidence for each finding, updated 80×24 and 130×32 renders using the real synthetic catalog, test totals, compiler warnings and measured p95 timings. Compare against the original targets of 100 ms for search and 150 ms for cached preview. Report unresolved limitations explicitly. Keep native resume, Git scopes, pinning and other new features for a separate change.
