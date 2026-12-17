# K · Make JLD useful across coding sessions

**Assignment for the implementation agent** — Start with milestone 1. Deliver a working change with tests and documentation. Treat the remaining milestones as an ordered backlog for separate changes. All new commands and UI actions below are proposed interfaces. Check the current tree before implementing them.

**User outcome** — A developer who remembers an error can find the exchange that fixed it, verify what happened, and continue in another agent without repeating failed work. The same history should support questions about code changes and patterns across sessions.

Read the [product spec](../../PRODUCT.SPEC.MD), [CLI documentation](../DOCUMENTATION.md) and [TUI guide](../../tui/README.md). Preserve the project's existing privacy, freshness, compatibility and release requirements. Keep unrelated working-tree edits intact. Use generated fixtures and temporary homes for development and tests.

## 1. Find the exchange that solved the problem

Start here because every later feature depends on selecting the right evidence. In the synthetic demo, searching for `migration lock` ranked a passing reference to billing settings above the December 10 conversation that confirmed the fix. The terminal printed each long reference twice.

### Reproduce before changing code

Run the following from the repository root in Bash. Capture the ranking, visible excerpts and context for each hit. Keep the temporary directory isolated from real agent histories.

```bash
cargo build -p jld-cli
(
  sandbox=$(mktemp -d)
  export HOME="$sandbox" XDG_CACHE_HOME="$sandbox/cache"
  export XDG_CONFIG_HOME="$sandbox/config" XDG_DATA_HOME="$sandbox/data"
  export XDG_STATE_HOME="$sandbox/state"
  bin="$PWD/target/debug/jld"
  "$bin" demo --dir "$sandbox/demo" --yes
  cd "$sandbox/demo/work/shop" || exit 1
  "$bin" recall 'migration lock'
  "$bin" recall 'migration lock' --json
)
```

### Implementation checklist

- [x] Add failing integration tests in `crates/jld-cli/tests/sessions.rs`. Inspect the fixture in `crates/jld-recall/src/demo.rs`. Record the expected session and the turn confirming the outcome.
- [x] Inspect grouping and candidate limits in `crates/jld-recall/src/recall.rs`. Compare the current best-event score with a bounded reranking pass over distinct matching turns and nearby evidence. Discount repeated retries. Test whether a follow-up explanation and a confirming outcome improve ranking. A successful tool call alone cannot establish that the user's problem was solved.
- [x] Keep matches faithful to the query. If the confirming turn lacks the search terms, show it separately as surrounding context. Preserve explicit sorts, role and time filters, phrases, exclusions, ungrouped results and generic collection search.
- [x] In `crates/jld-cli/src/sessions.rs`, make the human output easy to scan. Show one short, copyable command per result, for example `jld context @a13fc8`. Keep full references working and available in JSON. Resolve short IDs against the approved project and snapshot. Reject ambiguous, revoked or stale lookups with an actionable message. Never silently open a different turn.
- [x] Add independent cases where the latest session failed, an older attempt succeeded, a tool succeeded on an unrelated task, and a query has no answer. Include a conflicting branch and a negative result. Do not hard-code fixture words, dates or IDs.

### Acceptance

1. The demo ranks the December 10 session first for `migration lock`. One context command reveals the chunked backfill, the four-minute completion and the user's confirmation. The billing session remains discoverable for `billing migration`.
2. The copied command works in a fresh process. Old full references still resolve. Tests exercise collisions, refresh, project isolation and `project forget`.
3. Compare before and after on the same fixtures. Report first-hit accuracy, top-five accuracy, absent-query mistakes and repeat-search latency. Give sample sizes. Keep these development results separate from the independent 50-task release evaluation in the product spec.
4. Update the README example from actual sanitized output. Run the checks below and report regressions or gaps. Leave later features out of this change.

## 2. Unify project recall and session navigation

**Goal** — Search Claude Code, pi and Codex from the same project and open the exact matching turn.

- [ ] Add a Codex adapter in `crates/jld-sessions` and integrate discovery, approval, staging and refresh in `crates/jld-recall`. Inspect `crates/jld-convert/src/codex.rs` for format knowledge. Conversion can read richer content than recall permits.
- [ ] Test malformed and appended records, duplicated event representations, missing or changing working directories, subagents, and same-named projects. Exclude events whose project cannot be established. Report skipped records and unsupported versions.
- [ ] The current TUI uses a source catalog from `convert --list --with-search-text`. Add an explicit project recall view backed by the CLI JSON contract. Keep source browsing separate. Never use the broader catalog to fill missing project results.
- [ ] In `tui/src/backend.ts` and `tui/src/ui.ts`, open the matched turn with Enter, highlight the terms and let users step through matches. Show agent, project, branch when known, and freshness. Support fuzzy title selection for resume while retaining exact search syntax.
- [ ] Add `jld resume` with a preview of the target directory, agent and session. Verify native invocation per supported agent. Pass arguments directly, handle missing executables, and offer a copyable command. Test with stub executables.

**Done when** all three formats return the correct turn in the same fixture project, a second project stays invisible, and a selected result resumes the intended session. Test offline and after revocation.

## 3. Continue work in another agent

Build on `jld convert` and `jld migrate`. Keep their existing interfaces.

```bash
jld handoff @a13fc8 --to codex --compact --budget 8000 --preview
jld handoff @a13fc8 --to pi --full --dry-run
```

- [ ] Compact mode produces editable Markdown with the goal, constraints, recorded decisions, failed attempts, changed files where available, verification, open questions and source references. Start with deterministic excerpts. Mark unknowns and distinguish reported success from observed outcomes.
- [ ] Preview the selected content, omissions, destination and estimated token count. Explain the estimator and preserve references when trimming. Allow Markdown export without starting another agent.
- [ ] Full mode reuses conversion and reports unsupported fields and synthetic placeholders. Require explicit selection of this richer data scope. Preserve the source and record parent and destination IDs for later navigation.
- [ ] Treat transcripts as untrusted data. Never replay recorded commands. Keep preview and dry-run free of destination writes and agent launches.

**Done when** a Claude → Codex → pi fixture retains the goal and failed approaches within the compact budget. Verify full conversion separately. Report native resume as tested only for agent versions actually exercised.

## 4. Export normalized history for DuckDB

**Decision** — Keep Tantivy for interactive retrieval. Ship Parquet first, then an optional DuckDB file writer. Defer an embedded SQL shell until users need it. Start with one approved project. A later multi-project export must enumerate its scope explicitly.

```bash
jld export --project . --format parquet --out ./history
jld export --project . --format duckdb --out ./history.duckdb
```

### Proposed schema v1

Use project-scoped, source-qualified keys that remain stable across unchanged exports. Store timestamps in UTC. Keep missing values null. Document row grain, join keys and source coverage.

| Table | One row per | Key fields |
|---|---|---|
| sessions | Source session | session_id, project_id, agent, branch, started_at, ended_at |
| messages | Visible turn | message_id, session_id, role, time, text, source_ref |
| tool_calls | Tool invocation | call_id, session_id, tool, status, duration_ms, source_ref |
| usage | Measured usage increment | usage_id, session_id, model, input_tokens, output_tokens, cached_tokens |
| file_changes | Observed file operation | change_id, call_id, path, operation, status |
| commands | Recorded command | command_id, call_id, command, exit_code |
| commits | Session-to-commit association | session_id, commit_sha, confidence, evidence_ref |
| session_links | Recorded continuation | parent_id, child_id, relation |

- [ ] First deliver sessions, messages and tool_calls. Add other tables as their evidence becomes available. Publish a manifest with schema version, snapshot, included fields, counts, skips and unavailable data.
- [ ] Export approved recall fields by default. Require separate opt-in for command text, paths from tool inputs and richer fields. Exclude hidden reasoning and raw tool payloads. Warn that visible messages can contain secrets. Use private permissions and atomic publication. Document that user-created exports survive project removal.
- [ ] Stream bounded batches. Prevent duplicate counts from mirrored events, cumulative usage counters, retries and forked prefixes. Document any remaining limitations.
- [ ] Ship runnable DuckDB recipes with a tiny synthetic dataset. Test row counts, joins, nulls, Unicode, interrupted writes, empty tables and repeated exports. Compare Parquet and DuckDB results when both exist.

Example query once file changes are available

```sql
SELECT f.path, count(DISTINCT t.session_id) AS sessions
FROM read_parquet('history/file_changes.parquet') AS f
JOIN read_parquet('history/tool_calls.parquet') AS t USING (call_id)
WHERE f.status = 'success'
GROUP BY f.path
ORDER BY sessions DESC, f.path
LIMIT 20;
```

**Done when** a developer can query the export in stock DuckDB, open the supporting conversation from a result, and verify that excluded fields never appeared in the files. Default search and recall must work without DuckDB installed.

## 5. Trace code back to the conversation

Prototype `jld why src/auth.rs:142`, `jld why --commit SHA` and `jld history --file PATH` against existing history. Resolve the repository and worktree first. Use local Git data and explicitly approved file-operation metadata.

| Evidence | What to display |
|---|---|
| Recorded commit ID tied to a session | Verified commit association |
| Matching edit and diff with supporting chronology | Likely association with the matching evidence |
| Filename or timestamp alone | Possible lead, never line attribution |
| No useful evidence | Unknown, with coverage information |

Show the relevant exchange, diff and verification results. Distinguish the commit that last touched a line from the session that motivated it. Test renames, rebases, dirty trees, overlapping agents, missing history and non-Git directories. A misleading confident answer fails acceptance.

## 6. Recover failed approaches and inspect trends

- [ ] Prototype `jld mistakes --project .` using observed failures. Group similar commands conservatively. Show later successful alternatives as candidates with source links. Test unrelated successes and unresolved failures.
- [ ] Add a TUI analytics view backed by the normalized data. Start with repeated failures, frequently changed files and measured token usage by project and model. Every aggregate should open the contributing records. Show incomplete coverage.
- [ ] Consider read-only MCP retrieval under the product spec's access rules. Evaluate local semantic retrieval against labeled lexical misses before adding a model dependency. Defer cloud sync, hosting and team sharing.

## Checks and handoff for each change

```bash
cargo fmt --all -- --check
cargo test -p jld-cli --test sessions
cargo test --workspace
# For TUI changes, use Node 24 or newer
(cd tui && npm test && npm run check)
```

Run relevant feature-specific tests too. Use disposable fixtures for Git, exports and agent executables. Update the CLI help, relevant guides and changelog for shipped behavior. Report changed files, commands run, results, unsupported cases and a minimal reproduction. Mark only completed checklist items. Keep the existing license unchanged.

## Research context

[Atuin Threads](https://atuin.sh/threads) already covers search, resume and agent switching. The design above prioritizes verifiable outcomes, portable history and SQL access. Developer discussions about [cross-agent handoffs](https://www.reddit.com/r/claude/comments/1uzv9ow/how_do_you_share_codding_session_between_claude/), [lost context](https://news.ycombinator.com/item?id=49222824) and [code provenance](https://news.ycombinator.com/item?id=49550141) motivate the experiments. Validate them with real recovery tasks before expanding scope. See also [DuckDB JSON loading](https://duckdb.org/docs/stable/data/json/loading_json) and [Parquet export](https://duckdb.org/docs/current/guides/file_formats/parquet_export).
