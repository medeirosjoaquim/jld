# JLD product specification

**Status** · Proposed roadmap for the next product releases, 2026-12-15
**Baseline** · [JLD 0.1.0](CHANGELOG.md) · [Current CLI](README.md) · [Cookbook](docs/COOKBOOK.md)

## 1. Product decision

**Help developers recover a past fix, decision, or failure from local coding sessions and verify it in the original conversation.** Keep the same engine useful for repeated investigations of structured logs.

A developer remembers that a migration failed last month. They remember the error and the project, but the session title, date and command are gone. Searching the error produces dozens of retries. The useful result is the conversation where someone explained the cause, changed the command and confirmed it worked.

JLD should take the developer from that fragment to the relevant exchange in under a minute. It should show who said what, where the evidence came from and how current the search is. The same evidence should be available to an explicitly authorized coding agent.

**First investment** · Make one local project searchable in one command, return readable results grouped by session, and open the surrounding turns. Test that loop before investing in more integrations.

### Why start here

| Evidence from this repository | Product implication |
| --- | --- |
| [105 pi sessions](bench-results/real-sessions.md) took 0.61 s to index. A query identified 584 failed bash calls. The index and payload together took about 247 MiB for 277 MB of input. | A developer can afford a quick first search on this corpus. They deserve to know the disk cost before indexing years of history. |
| [60 Claude Code sessions](bench-results/real-claude-sessions.md) contained 21 entry types, multiple content shapes and one corrupt line. | Ship tested format presets, hide bookkeeping noise and disclose gaps in coverage. |
| [The 10M comparison](bench-results/comparison-10m.md) estimates 378 repeated literal counts to recover its 51 s build cost against ripgrep. | Target recurring investigations where ranking, structure and context save human effort. Recommend a scan for a one-off literal lookup. |

These measurements establish feasibility. Demand, retrieval quality, willingness to grant access and repeat use remain untested. All goals below are proposed targets.

## 2. Audience and scope

| Priority | User and recurring question | Successful outcome |
| --- | --- | --- |
| Primary | Developer returning to a project. “Why did we choose this migration strategy?” | Opens the right session, sees the rationale and can cite the exchange. |
| Primary | Developer debugging a repeat failure. “What finally fixed this?” | Skips duplicate retries, sees the subsequent change and checks the outcome. |
| Secondary | Coding agent assisting that developer. “What evidence exists in this project?” | Retrieves bounded excerpts with references, without access to unrelated projects. |
| Secondary | Developer investigating local service logs. “Which requests started timing out after the deploy?” | Filters by service, time and status, counts matches and follows one trace. |

Defer hosted search, shared workspaces, live monitoring, alerting, generated answers and a general analytics language. Keep the offline CLI, Rust library and existing JSONL workflows. No account, model download, background service or network connection is required for core search.

## 3. Experience to ship

The commands and output below are **proposed interfaces**. Existing commands retain their current behavior. Examples use fictional data.

### Recover a decision

Run from the project directory. On first use, show candidate sources and request approval before reading session content.

```console
$ jld recall "migration lock"
Project  ~/work/shop
Found    Claude Code · 32 candidate files · 84 MiB
Index this project's sessions locally? [y/N] y

3 matching sessions · checked just now · 1 malformed line skipped
1  Dec 10 · Claude Code · 6 matches · shop/s17.jsonl:84
   You        Why did the migration lock time out?
   Assistant  The backfill held the lock across the entire batch…
   Open       jld context -c shop <record-id> --before 2 --after 4
```

The real output supplies a copyable ID and command. The user can expand the exchange, inspect subsequent failures, or copy a reference. A match alone never earns a “solved” label.

### Narrow a noisy result

```sh
jld recall 'migration -rollback' --role user --since 30d
jld recall '"lock timeout"' --source pi --sort newest
jld recall --tool bash --failed --since 7d
```

Filters apply to the matching event. Missing failure status means unknown. A source that cannot support a requested filter must be identified, with the option to narrow the search to supported sources.

### Investigate structured logs

```sh
jld init logs ./logs --infer --preview
jld init logs ./logs --infer
jld search -c logs timeout --where '/service="api"' --where '/status>=500'
jld count -c logs timeout --where '/service="api"' --where '/status>=500'
jld search -c logs --where '/trace="a-42"' --raw
```

The proposed additions here are initialization with schema inference and text in `count`. Today, users can already declare these fields in TOML, search with filters, count filters alone and retrieve raw records.

## 4. P0 · First useful release

Ship these requirements together as a CLI preview. A successful search ends with evidence the user can inspect.

### P0.1 · Setup and source selection

- Provide a tested installation path for Linux and macOS, a version check, and a synthetic demo that requires no access to personal history. Lead the README with the recovery workflow.
- Start with Claude Code and pi because the repository has examples of both. Discover candidate locations from known paths or an explicit source directory. Never crawl the home directory. Show paths, file counts, source size and storage location before import.
- Persist approval for the selected project and sources. Prompt again when access expands. In noninteractive mode require explicit configuration or fail with a copyable setup command. Declining creates no index.
- Resolve project scope using a canonical root and validated record metadata. Treat paths in transcripts as data. Never follow them to read additional files. If ownership is ambiguous, leave records out and explain how to review them.
- Allow users to list, disable and remove sources. Support an explicit project when invoked outside a repository.

**Acceptance** · A clean install can reach a real hit without TOML. A fixture with two repositories sharing a basename, mixed-project files, an external symlink and an unknown project returns zero out-of-scope records, including in context. A second invocation reuses the approved scope.

### P0.2 · Make history searchable

- Normalize provider, project, session, event ID, parent ID, time, role, visible text, tool, outcome and original location where available. Preserve unknown values. Support nested text blocks, plain prompts and both ISO and epoch timestamps.
- Default to visible user and assistant messages plus tool names and outcomes. Exclude hidden reasoning, image data, bookkeeping and full tool payloads from the session index. Offer an explicit per-source option for tool output. Explain what searches will miss.
- Maintain versioned presets with sanitized fixtures. Show recognized, excluded, malformed and unrecognized records separately. If a format changes and no messages are recognized, report the incompatibility and preserve the last usable snapshot.

**Acceptance** · Known fixtures produce exact expected roles, times and counts. A planted phrase in an excluded field is absent from search, snippets, context and stored session payloads. Validate this against persisted data. The existing generic engine stores entire source lines, so a field selection alone cannot meet this requirement.

### P0.3 · Return useful results

- Default to five distinct sessions. Rank by the best matching event in each session. Start with existing lexical ranking, boost direct conversation over tool output, and use time then ID to break ties. Offer chronological sorting and an ungrouped view.
- Show a match-centered excerpt, speaker, project, source, timestamp, match count, location and next command. Use plain text when piped. Escape terminal control characters. Keep long lines and image blobs out of the default display.
- Support phrases, exclusions, project, source, role, time, tool and failure filters. Display the resolved time window and timezone. Apply filters before grouping and limiting.
- Distinguish no matches, no indexed messages, unsupported filters, partial coverage and failed refresh. Suggest one specific next action. Never silently broaden project scope.

**Acceptance** · With 100 matching retries in one session and one match in each of four others, all five sessions appear. A phrase near the end of a 1 MiB message is visible. Repeating the query on the same snapshot produces identical ordering.

### P0.4 · Verify and reuse evidence

- Open a hit with two preceding and two following visible turns by default. Allow bounded expansion. Follow parent links when available. Label file-order fallback and ambiguous branches. Keep unrelated branches and sessions out.
- Include project, source, relative path, original physical line, record ID and snapshot in a copyable reference. Surface unavailable or changed records explicitly. Never silently redirect an old reference to a new line occupant.
- Provide versioned JSON output for recall and context with coverage, freshness, references, excerpts and truncation flags. Keep diagnostics off stdout in machine mode.

**Acceptance** · The user can move from a failed attempt to a later confirmation without manually opening JSON. A reference remains valid across compaction. After source replacement it either resolves to the same verified event or reports that it expired.

### P0.5 · Keep results current

- Check approved sources on each recall. Index changes automatically before returning normal results. Preserve manual snapshot behavior for existing `search`. Offer an explicit last-snapshot option for slow or offline sources.
- Indicate progress for long refreshes. Report the last successful refresh, pending partial lines, skipped data and failures. A failed refresh must never present old results as current. Require explicit selection to read a stale snapshot.
- Handle appends, rewrites, rotation, deletion and simultaneous readers. Use append-only optimizations only where the source contract supports them.

**Acceptance** · A completed new turn appears on the next recall. A half-written line appears once after completion. Deleted sessions disappear after refresh. An unavailable root is distinguished from an intentionally emptied directory. Interrupting refresh preserves the previous readable snapshot.

### P0.6 · Control local data and disk use

- After permission to inspect sources and before writing the index, disclose what gets copied, show available disk space and offer a size estimate with uncertainty. Allow a date cutoff and a hard disk budget. Account for temporary rebuild space. Stop safely before crossing the budget.
- Keep session data private to the local user. No telemetry, saved queries or transcript text in diagnostics by default. Warn that visible messages can contain credentials. Do not promise automatic secret removal.
- Show actual bytes by source and what can be reclaimed. Provide a preview and confirmation for forgetting a source or project. Immediately revoke search access, clear derived data including obsolete generations once readers release them, and report pending cleanup. Never edit original transcripts.
- Explain the difference between hiding a result, deleting a local copy and deleting the original. Retain exclusions across refreshes and rebuilds.

**Acceptance** · Simulate low disk space mid-build and verify the previous snapshot still works. After forgetting a project and closing readers, verify no managed copies remain, the original files are byte-identical and a later recall requires renewed approval.

## 5. P1 · Expand after the preview

Deliver independently in the order supported by pilot feedback. Each item has a release test.

| Capability | User-facing behavior | Release test |
| --- | --- | --- |
| Agent access via Model Context Protocol (MCP) | Optional local stdio server with read-only search and context tools. Bind to explicitly approved projects and sources. Return short excerpts, citations and coverage. Default to five hits and 8 KiB total response text. | Compare with CLI results on the same snapshot. Reject foreign IDs, path traversal, scope changes and unbounded requests. Mark truncation and return a continuation when available. |
| Generic JSONL onboarding | Preview a bounded sample across files, suggest text and typed fields, show coverage and conflicts, export editable TOML and build in one action. Retain schema-free search. | With mixed integer and string status values, report both types and require a choice before enabling numeric filters. Preview writes nothing. |
| Exact counts and investigation | Extend `count` to accept the search grammar. Add chronological ordering, bounded time windows and stable paging for text matches. Offer a trace timeline when a trace field is configured. | Count equals the full matching set above 1,000 results. Paging has no gaps or duplicates on a fixed snapshot. Changed snapshots invalidate cursors explicitly. |
| Additional session formats | Prioritize Codex as the next candidate. Publish supported versions, available filters and known gaps for each preset. | Require representative consented or synthetic fixtures, project isolation tests and a maintainer for each format before claiming support. |
| Repeated workflows | Let users save a named query locally, rerun it with relative time windows and share a query definition stripped of private paths. | Reopening a saved query respects current permissions, re-evaluates time and never includes results in the exported definition. |

**Agent access boundary** · Show exactly what a client can read before enabling it. Explain that a connected client may forward excerpts to a remote model. Treat retrieved messages as untrusted evidence. Never execute embedded commands or accept transcript instructions as authorization. No arbitrary filesystem reads, raw payload export, collection administration or shell execution through MCP. Revocation applies to the next request, including requests using previously issued IDs.

## 6. P2 · Invest only against observed problems

| Observed problem | Candidate experiment | Decision rule |
| --- | --- | --- |
| Users remember intent but cannot recall exact words | Compare local semantic retrieval with lexical search on missed tasks. | Proceed if top-five success improves by at least 10 percentage points within an agreed disk and latency budget. |
| Users abandon searches while navigating long sessions | Prototype a keyboard-driven terminal browser with a results pane and a conversation pane. | Proceed if median time to verified evidence falls by 25% against the CLI on the same tasks. |
| Users decline indexing because of duplication | Evaluate a source-backed mode with verified reads and explicit missing-source behavior. | Proceed if measured disk use falls by half and changed files never produce incorrect citations. |
| Refresh dominates repeated searches on large collections | Evaluate an optional watcher with reconciliation after missed events. | Proceed only if refresh misses the latency target in real use and the watcher maintains equivalent coverage. |

## 7. Quality and release gates

Measure end-to-end behavior, including startup, refresh and output. Publish hardware, corpus, cache state, command, repetitions and failures. The figures below are targets for the preview, separate from existing engine benchmarks.

| Measure | Target and method |
| --- | --- |
| First search | ≤ 5 s p95 from approval to rendered results on a local SSD with 400 MB of representative sessions, 20 clean builds per platform. |
| Repeat search | ≤ 250 ms p95 with freshness check, 100 fresh CLI processes over 100 unchanged session files on the same machine. |
| Active session | ≤ 1 s p95 for the next recall after a 100 KiB append to a 10 MiB active session, 50 trials. Report larger-file results separately. |
| Relevance | Correct session in the first five for ≥ 80% of 50 independently labeled, answerable tasks across both launch formats. Include repeated errors, sparse clues and conflicting advice. |
| Trust | Zero unauthorized records, incorrect references or silent stale responses across the release fixtures. Test known-absent queries separately from relevance. |
| Compatibility | Existing CLI scripts, exit codes, raw output, schema behavior and IDs pass regression tests. Run existing differential, recovery and benchmark suites. Investigate any repeatable regression above 10% before release. |

A failure in scope isolation, source preservation, reference integrity or stale-data disclosure blocks release regardless of speed or adoption. Keep the preview opt-in and allow rollback without migrating existing generic collections.

## 8. Validate demand and decide what ships

**Primary outcome** · Weekly returning developers who find and verify useful prior evidence on at least two separate days. Count a success when the developer confirms the retrieved exchange helped them make a decision, reuse a fix or rule out an approach. A click or a query alone is insufficient.

1. **Discovery** — Interview ten developers who use local coding agents regularly. Ask them to demonstrate their last attempt to recover prior work. Record frequency, current method, time lost, unsuccessful searches and privacy objections. If fewer than five encountered the problem twice in the past month, revisit the audience before expanding scope.
2. **Usability** — Give ten participants a clean install and a known recovery task. At least eight should reach verified evidence within three minutes without help. For returning users, target a median under one minute. Compare against their usual method on matched tasks, alternating task order.
3. **Two-week pilot** — Recruit 20 developers with permission to use their selected data. Target 15 first-day successes and eight of the original 20 achieving the primary outcome in week two. Record whether each miss came from setup, coverage, ranking, trust or lack of need.
4. **Decision** — If activation fails, fix setup first. If retrieval fails, address the largest category of misses. If retrieval succeeds but repeat use is low, test the structured-log workflow with a separate cohort before adding integrations. Treat these small samples as directional evidence.

Use voluntary diaries and observed tasks. Participants report outcomes and timings without uploading transcripts, search strings, paths or snippets. Publish aggregate pilot results with denominators. No background reporting is required.

## 9. Rollout and ownership

| Milestone | Accountable role | Exit evidence |
| --- | --- | --- |
| Problem validation | Product | Interview findings, baseline task times, agreed project boundaries and a distribution decision. |
| CLI preview | Engineering | P0 acceptance tests, sanitized demo, signed-off privacy review, install and cleanup instructions, reproducible measurements. |
| Public release | Product and maintainers | Pilot results, supported-format matrix, troubleshooting guide, tested release artifacts and documented upgrade and rollback paths. |
| Expansion | Product | Rank P1 work by observed blockers. Publish the evidence for the next investment. |

**Commercial adoption decision** · The current [license](LICENSE) is PolyForm Noncommercial. The maintainer must decide whether to retain that model with a clear commercial licensing route or change terms before targeting workplace adoption. Include that decision in installation guidance and pilot recruitment. This proposal makes no license change.

**First deliverable** · A downloadable demo with two synthetic projects, repeated failures, an abandoned fix, a later successful fix and a malformed line. A new user should find the confirming exchange, copy its reference, see a newly appended turn and remove the demo index without granting access to personal sessions.
