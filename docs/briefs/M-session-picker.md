# M · JLD session picker and conversation inspector

**Next assignment for the implementing agent** — Read [N · Session picker implementation review](N-session-picker-review.md) before making further changes. Address its six findings and verify the fixes against the real catalog backend.

**Assignment** — Redesign the existing terminal app in `tui/`. Ship a keyboard-first picker where a developer can type a fragment, recognize the right session from its conversation, inspect the exchange and choose what to do next. Preserve source management, search semantics, cache behavior and migration. Use the existing TypeScript TUI framework and Rust CLI. This is a product and interaction change, not a new app.

**Success test** — From a cold launch with configured sources, type `migration lock` immediately. Without changing focus, identify which conversation fixed it, open the matching turn with Enter, read the surrounding exchange, and return with Esc to the same selection and scroll position. Repeat at 80×24 and 130×32. No file mutation, external editor, agent launch or migration should occur during this path.

## Reference and scope

The supplied Atuin Threads screenshot puts titles first, metadata second, search beside the active scope, and short conversation excerpts below. Its restrained header and footer leave room for the work. [Atuin's picker documentation](https://docs.atuin.sh/latest/ai/threads/) describes incremental search, scope cycling, match highlighting and a side-by-side conversation on wide screens. See also the [product demo](https://atuin.sh/threads).

Adopt that hierarchy while keeping JLD's own identity, existing shortcuts where safe, and the user's terminal theme. The screenshot's window frame, cream background and turtle belong to the demo presentation. Do not reproduce them. No Atuin installation or shell integration is needed.

At 80×24 the current JLD render uses roughly 18 columns for Sources, repeats scope information, truncates the search instructions and footer, and spends the first five preview rows on metadata. A user looking for a past decision should see what was said before seeing a file path.

**Scope boundary** — This picker browses configured source catalogs. “All sources” means those directories only. A directory filter is a convenience, never a project privacy boundary. Keep the separately approved project recall view in [brief K](K-agent-history.md) distinct. Do not silently broaden recall through the catalog. Keep native resume, Git metadata collection, analytics, sync and new indexing engines outside this change.

## 1. Design the default screen

Use one selection, one active query and one visible scope. No permanent sidebar. Search receives input immediately. A thin divider separates sections. Reserve a small left gutter for the selected marker. Align titles and their metadata. Use the following as a layout target, with synthetic content. The vertical bar in the query represents the caret.

```text
 JLD   Sessions                                    3 of 42 · All sources
 ──────────────────────────────────────────────────────────────────────────
 Today
 › Recover migration after timeout
   09:36 · pi · shop · 7 messages

   Investigate billing migration lock
   08:40 · Claude · billing · 12 messages

 Yesterday
   Retry the database backfill
   17:12 · Codex · shop · 23 messages

 ──────────────────────────────────────────────────────────────────────────
 Find  migration lock|                                Tab  [All]  Here
 ──────────────────────────────────────────────────────────────────────────
 First   The migration lock timed out again. What fixed it last week?
 Match   Migration completed in 4 minutes with no lock timeout.
 Last    Great, ship it.

 ↑↓ Select    Enter Inspect    Ctrl+G Migrate    F4 Sources    F1 Help
```

- **Header** — Show JLD, a short source label and filtered/available counts. Use “3 of 42” for result count, never cursor position. Report partial catalogs explicitly. Omit unset destinations, absolute paths and static instructions. Put destination details in Migrate.
- **Rows** — Primary line is the title, falling back to the first visible user prompt, then “Untitled session”. Secondary line is local time, agent, directory basename and visible message count when known. Only show branch if actually recorded. Never use JSONL line count for messages. Disambiguate colliding directory names with the shortest distinguishing parent suffix. Hide missing fields and their separators.
- **Order** — On empty search use most recent activity first. Group by local calendar day with Today, Yesterday, then an unambiguous date. Unknown dates go last. Use a deterministic source/path tie-breaker. Search preserves the backend's ordering. If ranked results cross dates, use inline dates instead of regrouping. Headers cannot receive focus. Keep a selected row and its metadata together when scrolling.
- **Search** — Keep the caret and end of long queries visible. Use “Search titles and messages…” only when empty. Highlight positive terms in titles and excerpts with an additional underline or bold cue. Respect phrases and exclusions. Do not highlight excluded text or promise fuzzy matching.
- **Summary** — Empty query shows first prompt and last visible reply. During search prioritize the matching excerpt, then neighboring evidence or first/last turns. Deduplicate identical excerpts. Mark title-only and metadata-only matches honestly. If terms occur across turns, show the strongest excerpt and state that other terms match elsewhere. Keep original text and speaker identity. Avoid inferring success.
- **Footer** — Only currently usable actions. Hide lower priority hints before they clip. Keep Enter, F1 and a way to discover Sources. Transient status replaces secondary hints, never the active input. Errors remain until resolved or dismissed.
- **Style** — Default terminal background, normal text, muted metadata, one theme accent for selection, and theme warning/error styles. Selected row has a marker even with no color. Use light separators sparingly. No nested boxes, persistent key legends in every pane or decorative emoji. Respect NO_COLOR. Clip by terminal cells at grapheme boundaries, including combining marks and wide characters. Sanitize transcript and title control sequences before rendering.

## 2. Adapt to the terminal

| Terminal | Layout | Required behavior |
|---|---|---|
| 120+ columns and 24+ rows | List left, conversation right, approximately 46/54 | Keep at least 48 columns for the list. Search below list. Right pane opens at the match with surrounding speakers, or first prompt without a query. |
| 80–119 columns and 20+ rows | Stacked as above | At 80×24 show at least four two-line session rows when four same-day results exist, plus query, summary and footer. |
| 50–79 columns or 12–19 rows | Compact list | Collapse metadata to time and agent. Use one-line rows when necessary. Keep one match line when space permits. |
| Under 50 columns or 12 rows | Minimal picker | Prioritize input, selection, Enter and F1. Hide summary. Below 32×8 show a resize hint and allow quitting. |

Resolve height restrictions before enabling wide mode. Reflow on terminal resize without resetting selection, query, source or inspected message. Preserve the selected message by identity when wrapping changes. Modals must fit or scroll. Test 119→120→119 columns.

## 3. Keyboard contract

Route keys by active modal, inspector, then picker. Consume a key once. Render help and footer from the same action definitions.

| Key in picker | Action |
|---|---|
| Printable text, paste, Backspace, arrows left/right, Home/End | Edit query. Typing `q`, `r`, `a`, `x`, `m` or `o` must never run an action. |
| ↑ / ↓ and Page Up / Page Down | Navigate results without moving input focus. No wrap at ends. |
| Enter | Open read-only Inspect on the selected match. No selection means no action. |
| Tab / Shift+Tab | Cycle All and Here forward/backward. Here matches the normalized startup working directory exactly. Keep selected source and query. Hide cycling if no useful second scope exists. |
| F4 | Open Sources drawer. Show All sources, names, directories and counts. Arrows browse, Enter applies, Esc cancels. Return to query. |
| F2 / F3 | Add source / confirm removal of a specific source. F3 on All opens the drawer to choose a source. Removing a source never deletes transcripts. |
| Ctrl+G | Open Migrate. Describe it as copying to a destination. Confirm the selected session, target agent and destination before writing. |
| Ctrl+R / Ctrl+O | Preserve rename / raw editor. Label raw editing clearly. Do not overload these with Atuin shortcuts. |
| Ctrl+T / Ctrl+Y / Ctrl+L | Set custom destination / copy path / refresh catalog. Keep existing editor alias Ctrl+E if supported. |
| F1 | Contextual, scrollable help. Include changed bindings and how to quit. |
| Esc | Close topmost overlay, else exit inspector, else clear query, else quit picker. |
| Ctrl+C | Quit cleanly. Restore terminal state. Never leave a partial destination write. |

**Critical key conflict** — Current `tui/src/ui.ts` recognizes Ctrl+M for migration. Many terminals encode Enter as carriage return. Remove the Ctrl+M alias and test actual carriage return as well as named Enter. Retire global single-letter actions and plain q-to-quit in the picker. Keep normal Tab focus traversal inside forms. Document shortcuts changed from the sidebar version.

**Inspect** — Full-screen conversation on narrow screens. On wide screens Enter focuses the expanded reader. Show title, source and current match position. Distinguish You, Assistant and collapsed tool names. Arrow keys and Page Up/Down scroll, Home/End jump, n/N navigate matching turns, F4 in the picker remains Sources. Offer a metadata toggle inside Inspect for path, ID, model and timestamps. Esc restores the picker exactly. Never invoke the raw editor for inspection. Keep migration accessible via Ctrl+G. A future native resume action requires a verified agent launcher and a separate explicit choice.

## 4. Data and responsiveness

Read [the TUI guide](../../tui/README.md), [UI controller](../../tui/src/ui.ts), [backend](../../tui/src/backend.ts), [launcher](../../tui/app.ts) and [existing UI tests](../../tui/test/ui.test.ts) before editing.

- [x] Keep source definitions, configuration paths, destination preferences and standard-directory discovery compatible. Preserve the existing cached `convert --list --json --with-search-text` search path. Do not launch a CLI process or scan transcript files per keystroke.
- [x] Separate pure layout, selection and key handling from I/O. Track query, active directory filter, source, selected source/path/session ID, viewport, reader anchor and overlay. Ignore out-of-order results via request generations. Keep selection stable across refresh. If it disappears, choose the nearest valid row and clear stale preview before enabling actions.
- [x] Current `SessionInfo` lacks branch and message counts. Omit unknowns. Current `sessionPreview` samples the head and tail of files. A middle hit therefore needs a match-aware read. Reuse the catalog's query semantics. Load bounded visible turns asynchronously for the selected file only, using a streaming reader or offsets and a bounded cache. Invalidate on file change and source removal. For unsupported formats provide a clear fallback. Avoid duplicating entire raw transcripts in the cache.
- [x] Never expose hidden reasoning, system/developer content, raw tool arguments, tool results or image payloads in the reader or snippets. Test nested content blocks and agent-specific wrappers. Preserve intentional raw editing as a separate user action. Do not execute transcript text.
- [x] Render warm cache immediately with a quiet “Refreshing…” indicator. Keep usable results on a partial failure with a visible stale warning. Give distinct states for no configured sources (F2), empty source, loading, no matches (Esc clears), missing binary, unavailable file and failed migration. No actions on stale or absent targets without revalidation.
- [x] Measure input-to-render and selection-to-preview separately on a synthetic 1,000-session warm catalog. Aim for p95 under 100 ms for search feedback and 150 ms for cached preview. Include debounce in reported timings. The current 180 ms debounce deserves measurement. Avoid strict wall-clock assertions in CI.

## 5. Delivery order and acceptance

1. **Picker first** — Capture the old 80×24 render, then implement the responsive list, immediate typing, scopes, source drawer, help and key routing. Preserve all management workflows. Upgrade existing sidebar tests to assert user outcomes.
2. **Reader next** — Implement match-aware summary and read-only Inspect, with loading, cancellation, privacy and fallback behavior. Verify a unique hit in the middle of a long fixture that the existing head/tail preview misses.
3. **Polish and document** — Update launcher help, TUI README, root README TUI section and changelog. Regenerate `llms-full.txt` if its inputs change. Include before/after terminal captures using the same synthetic sessions and fixed clock. Supply a short demo sequence users can reproduce without personal histories.

### Test matrix

Use `createTestApp`, fake backends, isolated temporary config/cache roots and generated transcripts. Test outcomes as well as deterministic text snapshots. No real editor, agent, personal catalog or migration destination in tests.

- [x] Capture 48×10, 64×16, 80×24, 119×30, 120×30 and 130×32. Verify selection, footer fit, date boundaries, long titles, missing fields, CJK, combining characters, no-color mode and resize while inspecting.
- [x] Type `query migration` at launch. Check all characters appear. Navigate, inspect, return, clear and quit. Assert zero writes and zero editor launches. Verify Enter and Ctrl+G take different paths in a real PTY smoke test.
- [x] Test switching sources with an active query, Here with duplicate directory basenames, cancelling dialogs, refreshing during rapid selection, a removed source, and a delayed response arriving after a newer one.
- [x] Test positive phrases, exclusions, split-turn matches, title-only matches, middle hits, malformed records and no results. Put sentinel secrets in excluded fields and assert they never appear in rendered views or new cache data.
- [x] Retain regression coverage for rename, raw edit, copy path, refresh, destination setting and migration including cancel, failure and successful copy. Confirm original transcripts remain unchanged by browsing and migration.
- [x] Verify first-run installation and launcher help agree with actual shortcuts. Run from `tui/` using Node 24+ and the repository lockfile.

```bash
npm ci
npm test
npm run check
npm run build
```

If Rust contracts change, test affected crates and document compatibility with older binaries. Report test results, terminal captures, measured timings and unresolved limitations. Do not claim native resume, full transcript coverage or project-scoped recall based on the picker alone.
