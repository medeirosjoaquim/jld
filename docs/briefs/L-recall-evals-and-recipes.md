# L · Prove recall works and teach it through examples

**Assignment** — Close the two known defects from [milestone 1](K-agent-history.md) and make retrieval quality and the first-run experience reproducible. Work through the three changes below in order. Keep feature development, including DuckDB and new agent adapters, in separate changes.

Read the [release criteria](../../PRODUCT.SPEC.MD), [development results](../../bench-results/recall-milestone1.md), [CLI tests](../../crates/jld-cli/tests/sessions.rs) and [recall acceptance suite](../../crates/jld-recall/tests/acceptance.rs). Preserve unrelated edits. Run every automated exercise against synthetic data in disposable directories with isolated HOME, XDG paths and agent source overrides. Never traverse personal sessions.

## 1. Make failures visible before adjusting ranking

Add regression tests first. Show the failing assertion for each reproduced defect, fix the behavior, and keep the tests.

| Scenario | Expected behavior |
|---|---|
| Replace “Great, ship it” with “No, this still fails” in an otherwise identical session | A rejection earns no confirmation bonus. The verified fix outranks the failed attempt. |
| Follow a successful tool result with a question, topic change, or “thanks, but it still fails” | Turn order alone cannot establish success. Ambiguous feedback stays neutral. |
| A later failure contradicts an earlier success, or a sibling branch succeeds | Show the relevant branch and evidence. Do not borrow success from an unrelated branch. |
| Run demo or recall with an explicit project from a different directory | The exact printed Open command works from that directory, including project paths containing spaces and apostrophes. Also exercise Expand. |
| The matching turn is near the end of a 1,000-event session | Show nearby evidence around that hit within a bounded read budget. A cap on the first 400 events must not hide the ending. |
| A copied ID collides with a different snapshot's prefix | Never open the wrong turn. Use a deterministic collision fixture. Exercise eviction and project removal. |
| Two processes issue different short IDs simultaneously | Both commands still resolve after both writers exit. Exercise contention deterministically where possible. |

Start in `crates/jld-recall/src/recall.rs` (`analyze_evidence`, `load_session_pairs`, `build_nearby`, `context_command`), `context.rs` and `short.rs`. Inspect the CLI's demo renderer too. Avoid hard-coded demo vocabulary. If reliable positive confirmation cannot be inferred, label the evidence conservatively and reduce its weight. Test the scoring component directly as well as end-to-end ordering. Preserve query filters, full references, machine-readable output and project isolation.

## 2. Ship a repeatable retrieval evaluation

The [current report](../../bench-results/recall-milestone1.md) gives aggregate numbers and a reproduction summary. Supply the actual cases, labels, generator and runner for future comparisons. If the original fixtures cannot be recovered, label the new baseline separately.

- [ ] Add versioned synthetic fixtures and a JSONL task manifest under `evals/recall/`. Include task ID, format, project, query, filters, acceptable session and turn IDs, forbidden evidence and category. Use stable fixture IDs independent of generated paths, snapshots and short references.
- [ ] Add one documented command, for example `python3 scripts/eval_recall.py --candidate target/debug/jld`. Accept an optional baseline binary, seed and output path. Give each binary its own clean index built from identical input. Record the binary digest, fixture version, build profile, host, timing method and seed.
- [ ] Cover pi and Claude Code, paraphrased clues, sparse keywords, successful retries, abandoned fixes, contradictory advice, large sessions and near-identical project names. Test at least ten negative cases. Include queries where the words occur but nobody solved the problem. A useful unresolved match is legitimate. A false claim of resolution is an error.
- [ ] Score top-one and top-five session hits, reciprocal rank, and whether the default context window contains the labeled evidence. Report wrong-project results, incorrect references, false confirmations and exact misses by task ID. Separate absent terms from unresolved matches. Report denominators by format and category.
- [ ] Probe ranking around the existing limits of 32 reranked sessions, 24 matches per session and 400 events. Compare the first hit for limits 1, 5 and 20. Record any instability and distinguish candidate retrieval misses from reranking failures.
- [ ] Keep a small deterministic regression suite in CI. Measure median and p95 on release builds separately, including startup and refresh. Follow the workload definitions in the product spec. Keep machine-dependent timings informational in shared CI.
- [ ] Publish a compact Markdown report and machine-readable results with per-case changes. Fail CI on broken references, scope leaks, false confirmations in the regression suite or lost required cases. Verify the runner catches an intentionally wrong label and a failing CLI process.

**Release evidence** — Reserve at least 50 independently labeled answerable tasks across the two supported formats for the product spec's 80% top-five target. Freeze labels before evaluation and keep them separate from tuning. If independent review is unavailable, ship the development harness and clearly mark release validation pending. Do not count template variations as independently labeled tasks.

## 3. Turn the README and cookbook into tested workflows

### README

- [ ] Give new users a short path from installation to `jld demo` to opening the confirming exchange. Put it above benchmark tables and architecture. Show a short excerpt with a note that IDs vary. Keep structured log search discoverable.
- [ ] Add a “What can I do with JLD?” table linking each question to a runnable cookbook recipe. Include a compact capability matrix for Claude Code, pi, Codex and generic JSONL. Distinguish project recall, catalog browsing, conversion and native resume. Check actual support in the current build.
- [ ] Explain which data each workflow reads and persists. Recall, TUI catalog caching and conversion have different scopes. Document the limits of project forget and how to remove the demo. Avoid implying that raw methodology benchmarks measure an end-to-end session lookup.
- [ ] Replace the sibling-repository spec link with a reachable reference or a self-contained explanation. Check local links and section anchors.

### Cookbook

Extend [the cookbook](../COOKBOOK.md) with a session section near the top or a prominent link to it. Keep the existing raw JSONL examples. For every recipe include a question, fixture setup, commands, the expected evidence, one common failure and cleanup.

| Developer question | What the recipe demonstrates |
|---|---|
| What fixed the migration lock? | Search the demo, open the top hit, verify the completion and distinguish a passing mention. |
| What did we try that failed? | Use tool and outcome filters, then open the surrounding explanation. Explain which payloads recall omits. |
| What did I ask for originally? | Combine role, quoted phrases, exclusions and a fixed fixture date range. |
| Is the result current? | Compare an unchanged snapshot with a newly appended turn. Explain stale short IDs and durable full references. |
| Can I use this in a script? | Extract a full reference from actual JSON, handle no matches and open context from another directory. |
| Can I move this conversation to another agent? | List, dry-run, convert to a temporary destination, inspect skipped records and verify the source hash. State what round-trip validation proves. |
| What is stored locally? | Inspect coverage and exclusions, forget the disposable project and verify original files remain intact. |

Use [the existing log fixture generator](../../scripts/cookbook_fixtures.py) where applicable and the built-in demo for session examples. Replace personal absolute paths in example output with synthetic paths. Keep future commands out of usage docs until shipped.

### Verify published examples

- [ ] Make runnable snippets share a single source with smoke tests. For example, maintain reviewed shell scripts under `examples/`, render designated blocks into Markdown and check for drift. Never execute arbitrary Markdown blocks. Resolve dynamic IDs from the actual output.
- [ ] Test from an empty temporary home with spaces in its path. Pin timezone for timestamp assertions. Verify expected JSON fields, exit codes, visible evidence and cleanup. Avoid snapshotting exact scores, timestamps or machine-specific paths.
- [ ] Add a Linux CI step after building the CLI. Keep the existing Rust checks. For the TUI add a Node 24 job with `npm ci`, `npm test` and `npm run check` in `tui/`.
- [ ] Update `llms.txt` as needed, regenerate `llms-full.txt` with `bash scripts/llms-full.sh` and check for drift in CI.

## Completion report

For each change, list modified files, commands and results, including skipped checks. Run the existing tests as well as the new evaluation and recipe commands.

```bash
cargo test -p jld-recall --test acceptance
cargo test -p jld-cli --test sessions --test convert
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

Include one before-and-after failure example and one remaining limitation. Mark only verified items complete. Do not claim release readiness from synthetic results.
