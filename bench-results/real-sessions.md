# Real-world benchmark: 105 agent sessions (277 MB of JSONL)

Source: `~/.pi/agent/sessions` — the coding agent's own session logs: one JSONL file
per session, one entry per line (messages, tool calls and results, model changes,
thinking-level changes, compactions). Lines range from 300 bytes to **1.5 MB** (base64
images), 104→105 files, 21,970 records, all valid JSON. Engine: v0.1.0 + wildcard
pointers (`/message/content/*/text`), release build, NVMe.

## Schema

```toml
include = ["**/*.jsonl"]
mode = "mutable"
text = [
  { path = "/message/content/*/text", boost = 2.0 },
  { path = "/message/content/*/thinking", boost = 0.5 },
]
keyword = ["/type", "/message/role", "/message/toolName", "/message/model", "/message/provider",
           "/message/content/*/type", "/message/content/*/name", "/cwd"]
integer = ["/message/timestamp", "/message/durationMs",
           "/message/usage/input", "/message/usage/output", "/message/usage/totalTokens"]
boolean = ["/message/isError"]
```

`*` is the wildcard pointer token added for this workload: LLM transcripts store
content as an array of parts, so `/message/content/*/text` means "the text of every
content part". Six values were skipped as `oversized_term` (single alphanumeric runs
over 512 bytes — base64 blobs in text parts); the records were still indexed.

## Build

| | |
| --- | --- |
| Wall time | **0.61 s** (452 MiB/s of source) |
| Peak RSS | 180 MiB |
| Index | 17.7 MiB (inverted index + columns) + 229 MiB payload (the compressed copy of every line) |
| Payload ratio | 0.83 of source — base64 images do not compress |

## Queries (fresh process, wall clock to last output byte, median of 20)

| Question | Matches | JLD | streaming reference (`jld-ref`, same semantics) | ripgrep (regex over raw JSON) |
| --- | ---: | ---: | ---: | ---: |
| A. `tantivy merge` said by the assistant | 59 | **2.18 ms** | 120 ms (55×) | 22.5 ms — *0 matches*: an ordered regex cannot express "both words anywhere in text, role = assistant"* |
| B. bash tool calls that failed (`toolName="bash" AND isError=true`) | 584 | **1.75 ms** | 74 ms (42×) | 22.9 ms (13×), 584 ✓ |
| C. responses from one model (`model="glm-5.4"`) | 3,271 | **1.71 ms** | 80 ms (47×) | 22.0 ms (13×) ✓ |
| D. tool calls slower than 100 s (`durationMs>=100000`) | 462 | **1.74 ms** | 77 ms (45×) | not expressible |
| E. the user's phrase `"fix it all"` | 1 | **2.29 ms** | 75 ms (33×) | 22.2 ms — *0 matches* (ordered regex) |
| F. `merge -tantivy` by the assistant (exclusion) | 182 | **2.15 ms** | 111 ms (51×) | not expressible |
| G. `toolName="read"` in a 2-week time window | 0 | **1.74 ms** | 76 ms (44×) | not expressible |

Every count matched between JLD and the independent reference scanner (two early
mismatches of +2 were new messages of the running session arriving between runs).
Ripgrep is a 22 ms scan of the whole tree whatever the question; JLD is 1.7–2.3 ms
with typed semantics, and the gap grows with corpus size.

## Record retrieval

Random `get` by ID, fresh process: **p50 1.81 ms, p95 2.05 ms** (100 random IDs).

## A session growing while you work

One of the files is the live session of this very conversation. After each new line:

| mode | update | source read |
| --- | ---: | ---: |
| mutable | 69 ms | 7.0 MiB (the whole 1,180-record file is re-indexed) |
| append-only | 58 ms | 663 KiB (tail digest + the re-hashed last chunk) |

Both are dominated by fixed costs (startup, stat of 105 files, durable commit).
Append-only is O(new bytes); use it for logs that are only ever appended.

## Analytics beyond the 1,000-record page limit

`--after PATH:LINE` pages a filter-only search: all **10,116** model responses in
12 pages, 317 ms in total. Over them:

| | |
| --- | --- |
| Responses | 10,116 |
| Total tokens | 2,103,463,871 (2.06 B read from cache, 26.9 M input, 8.8 M output, 5.3 M reasoning) |
| Reported cost | $1,042.79 |
| Error rate by tool | bash 8.1 % (584/7,213), edit 8.0 %, codemode 8.8 %, read 1.1 %, write 0 % |
| Slowest tool calls | 4,318 s, 3,000 s, 2,582 s … all `bash`, most of them timeouts (errors) |

## Reproduce

```sh
python3 scripts/cookbook_fixtures.py /tmp/x          # not needed here; point at the real directory
jld collection add sessions ~/.pi/agent/sessions --schema sessions.toml
jld update -c sessions
jld collection metadata sessions
jld search -c sessions 'tantivy merge' --where '/message/role="assistant"'
jld search -c sessions --where '/message/toolName="bash"' --where '/message/isError=true' -k 20
jld-ref scan --root ~/.pi/agent/sessions --schema sessions.toml --query 'tantivy merge' \
  --where '/message/role="assistant"' --format count       # the baseline
rg -c '"model":"glm-5.4"' ~/.pi/agent/sessions                 # the other baseline
```
