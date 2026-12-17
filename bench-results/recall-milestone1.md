# Recall evidence ranking — development evaluation (milestone 1)

Date: 2026-12-16 · Environment: Linux (`x86_64`), `rustc 1.100.1`, debug builds
(`cargo build -p jld-cli`), local temporary homes (no personal history).

This is a small development comparison on the same synthetic fixtures before and after the
milestone-1 ranking change. It is **separate from the 50-task independent release evaluation**
required by `PRODUCT.SPEC.MD` §7 and makes no release-gate claim.

## Fixtures and labels

- The built-in `jld demo` fixture (5 synthetic session files, two projects sharing a name,
  repeated failures, abandoned fix, confirmed fix, malformed line, symlink).
- A generated synthetic project with 12 topics × 9 sessions = 108 session files: one older
  session with a successful tool result, assistant completion and later user confirmation;
  eight newer distractors per topic (keyword-stuffed failures, repeated-retry errors, short
  passing mentions, an unrelated successful tool call, abandoned attempts, conflicting advice
  and a short mention-equivalent).
- **14 answerable tasks** (12 generated `word1 word2` queries + `migration lock` and
  `billing migration` on the demo) with a labeled expected session; **6 absent queries**
  (terms not present anywhere in the included scope).
- **Repeat-search latency:** 100 fresh CLI processes per binary, each running
  `jld recall <query> --json -k 5` with the freshness check over **113 unchanged session
  files** (108 generated + 5 demo), measured after warm-up on the same machine.
  Both binaries used the same prebuilt sandbox, snapshot and source files; the old binary
  was a copy of `target/debug/jld` taken before the change.

## Results

| Measure | Before | After |
| --- | ---: | ---: |
| First-hit accuracy (14 answerable tasks) | 1 / 14 (7%) | 14 / 14 (100%) |
| Top-five accuracy (14 answerable tasks) | 2 / 14 (14%) | 14 / 14 (100%) |
| Absent-query mistakes (6 absent queries) | 0 / 6 | 0 / 6 |
| Repeat search median (100 processes) | 19.6 ms | 12.0 ms |
| Repeat search p95 (100 processes) | 20.0 ms | 12.4 ms |

Before the change, `migration lock` returned `s5` (billing passing reference) first and
`s3` (the confirmed December 10 fix) second; the generated confirmed sessions were mostly
pushed out of the top five by shorter keyword-stuffed distractor sessions. After the change,
all 14 expected sessions rank first, `migration lock` returns `s3` first, `billing migration`
still returns `s5`, and the six absent queries still return `no_matches` with no sessions.
The latency figures are debug-build development observations on these small fixtures, not
the release p95 targets of `PRODUCT.SPEC.MD` §7.

## Reproduction (summary)

1. Save the pre-change binary (`cargo build -p jld-cli`; copy `target/debug/jld`).
2. Run `jld demo --dir <sandbox>/demo --yes` for the demo fixture and create the generated
   project sessions under `<sandbox>/home/.pi/agent/sessions/<slug>/`; approve it with
   `jld project add --project DIR --source DIR --format pi --no-discover`.
3. For each query run `jld recall QUERY --json -k 5` for both binaries and compare the
   expected session at index 0 / within the first five; run absent queries and count any
   non-`no_matches` report.
4. Time 100 fresh CLI processes per binary on the same unchanged snapshot and report the
   median and 95th percentile.
