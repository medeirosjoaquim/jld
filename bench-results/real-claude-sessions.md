# Real-world benchmark: 60 Claude Code sessions (394 MB of JSONL)

Source: `~/.claude/projects` — Claude Code's session logs: one JSONL per session
under a directory named after the project, one entry per line. Compared with the pi
sessions ([real-sessions.md](real-sessions.md)) this corpus is messier: **21 entry
types** (`assistant`, `user`, `data-flow-records`, `api-request`, `attachment`,
`api-request-blob`, `last-prompt`, `session-owner`, `atis-latch`, `permission-mode`,
`mode`, `ai-title`, `system`, `file-history-snapshot`, `file-history-delta`,
`queue-operation`, `tools-used`, …), timestamps as **ISO-8601 strings**, content as
arrays of `text` / `tool_use` / `tool_result` / `thinking` / `image` parts where
tool results are themselves a string *or* a list of blocks, 81 distinct working
directories, and one **genuinely corrupted line** (23 NUL bytes from an interrupted
write — skipped and reported). 44,769 lines, 60 files, up to 143 MB in one session
and 1.37 MB in one line.

## Schema

```toml
include = ["**/*.jsonl"]
mode = "mutable"
text = [
  { path = "/message/content/*/text", boost = 2.0 },
  { path = "/message/content/*/thinking", boost = 0.5 },
  { path = "/message/content", boost = 1.5 },                       # plain-string prompts
  { path = "/message/content/*/content", boost = 0.3 },              # tool results (string)
  { path = "/message/content/*/content/*/text", boost = 0.3 },       # tool results (blocks)
]
keyword = ["/type", "/message/role", "/message/content/*/type", "/message/content/*/name",
           "/message/model", "/cwd", "/gitBranch", "/version"]
integer = ["/message/usage/input_tokens", "/message/usage/output_tokens",
           "/message/usage/cache_read_input_tokens", "/message/usage/cache_creation_input_tokens",
           "/message/usage/output_tokens_details/thinking_tokens"]
datetime = ["/timestamp"]                                             # ISO-8601 → epoch ms
boolean = ["/isSidechain"]
```

The `datetime` field type was added for this corpus: ISO-8601 strings and epoch
integers are both indexed as epoch milliseconds, and filter literals accept either
spelling (`/timestamp>=2026-12-14`, `/timestamp<"2026-12-14T23:00:00Z"`,
`/timestamp>=1797292800000`). Only the declared fields are indexed; the bookkeeping
entry types (`data-flow-records`, `api-request-blob`, …) are never searched.

## Build

| | |
| --- | --- |
| Wall time | **0.50 s** (750 MiB/s of source) |
| Peak RSS | 126 MiB |
| Index | 10.7 MiB + 294 MiB payload |
| Skipped | 1 corrupted line (reported with path, line and offset), 3 over-long terms |

## Queries (fresh process, median of 20; reference = `jld-ref` with the same schema)

| Question | Matches | JLD | reference | ripgrep | JLD vs ref / rg |
| --- | ---: | ---: | ---: | ---: | --- |
| A. `video demo` text, opus model | 16 | **2.25 ms** | 135 ms | 22.5 ms, *0 matches* | 60× / 10× |
| B. `Bash` uses in `game-pixelcore` | 481 | **1.76 ms** | 136 ms | 22.7 ms, *1,151* (counts nested mentions) | 77× / 13× |
| C. tool results that are images | 17 | **1.69 ms** | 128 ms | 17.4 ms, *573* | 76× / 10× |
| D. sub-agent (`isSidechain`) turns on haiku | 301 | **1.73 ms** | 132 ms | 19.4 ms ✓ | 76× / 11× |
| E. `godot` while thinking | 24 | **2.02 ms** | 138 ms | 19.2 ms, *0* | 68× / 10× |
| F. outputs of ≥ 20k tokens | 5 | **1.79 ms** | 132 ms | not expressible | 74× / — |
| G. `error timeout` in tool results, supercrawler | 16 | **2.13 ms** | 135 ms | 35.5 ms, *57* | 64× / 17× |
| H. everything on Dec 14 | 4,508 | **2.06 ms** | 141 ms | not expressible | 69× / — |
| I. one hour on Dec 10 | 998 | **1.96 ms** | 129 ms | not expressible | 66× / — |
| K. opus turns since Dec 12 | 4,214 | **1.91 ms** | 134 ms | not expressible | 70× / — |
| M. ISO lower bound, epoch upper bound | 531 | **1.83 ms** | 134 ms | not expressible | 73× / — |

Every JLD count equals the independent reference scanner's (for time windows the
oracle parses timestamps with the `time` crate, a second implementation). ripgrep
scans the whole 394 MB for every question (≈20 ms), cannot express time windows or
numeric comparisons, and is **wrong on 5 of 7** expressible questions because it cannot
scope a match to the right nesting level.

## What the index says

- **10,506 model turns**: opus 9,976 / haiku 301 / sonnet 218. 3.06 **billion** cache-read
  tokens, 14.1 M output tokens of which 4.26 M thinking. All of it paged with
  `--after` in 11 pages, 0.36 s.
- 81 working directories, 9 branches; `master` 8,893 turns, `main` 4,714.
- Timeline of Dec 14: supercrawler (`git diff --stat …`), betterstack recorder,
  video-demo-skill evals, … — reconstructed in one 2 ms query.

## Reproduce

```sh
jld collection add claude ~/.claude/projects --schema claude.toml
jld update -c claude
jld collection metadata claude
jld search -c claude --where '/timestamp>=2026-12-14' --where '/timestamp<2026-12-15' \
  --where '/message/content/*/name="Bash"' --jsonl -k 1000 \
  | jq -r '[.record.timestamp[:16], .record.cwd, (.record.message.content[0].input.command // "")[:70]] | @tsv'
jld-ref scan --root ~/.claude/projects --schema claude.toml --where '/timestamp>=2026-12-14' --format count
```
