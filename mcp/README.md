# jld-mcp — MCP stdio server for JLD sessions

`jld-mcp` lets an AI agent do what the `jld-tui` picker does: search configured session
directories, read a conversation, rename, migrate, manage sources and refresh the catalog. It
speaks the [Model Context Protocol](https://modelcontextprotocol.io) over stdin/stdout
(newline-delimited JSON-RPC 2.0) and never opens a terminal UI. It provides **tools**
(actions), **prompts** (task templates) and **resources** (addressable data).

- `mcp-app.ts` — entry point and CLI (`--help`)
- `server.ts` — JSON-RPC handling, tool/prompt/resource definitions and the stdio loop
- `mcp.test.ts` — protocol, tool, privacy and real-catalog tests

This is its own package, separate from `tui/`: own `package.json`, lockfile, build and tests.
It reuses the picker's catalog, config and query modules from `tui/src` (`backend.ts`,
`config.ts`, `query.ts`, `cli.ts`), so both see the same `sources.json`, catalog cache, query
semantics and privacy-filtered reader.

## Requirements

| Need | Why |
| --- | --- |
| Node.js 24+ and npm | Build and run from source (installs into `mcp/node_modules`) |
| `clang` + a linker on `PATH` | Native build (set `SCRIPTC_LINKER`, or an emsdk checkout at `$EMSDK` / `~/tools/emsdk`, to override) |
| The `jld` binary | Catalog scan and migration |

There is no published package yet; build from this repository.

## Install

From the repository root:

```sh
# 1. jld binary (needed at run time)
cargo build --release -p jld-cli          # -> target/release/jld

# 2. jld-mcp binary
cd mcp
npm install                               # first time only; creates package-lock.json
npm run build                             # -> mcp/jld-mcp
```

Put `jld` and `jld-mcp` somewhere on your `PATH`, or pass explicit paths to the MCP client
(see below). If `jld` is not on `PATH`, the server finds `$JLD_BIN` or the repository's
`target/{release,debug}` build automatically.

To move the binaries elsewhere, copy both `jld-mcp` and `jld` together; they are
self-contained native executables, but `jld-mcp` must be able to locate `jld`.

## Run

Native binary:

```sh
./mcp/jld-mcp --jld target/release/jld
```

From source (no build step):

```sh
cd mcp && node mcp-app.ts --jld ../target/release/jld
```

The server reads JSON-RPC from stdin and writes responses to stdout. It exits with code 0
when stdin closes. Anything it prints to stderr is diagnostics only.

Options:

| Option | Meaning |
| --- | --- |
| `--jld PATH` | Path to the `jld` binary (default: `$JLD_BIN`, then `target/release/jld` / `target/debug/jld`) |
| `-s, --source DIR` | Add a session directory and save it to the config (repeatable) |
| `-d, --dest DIR` | Custom migration destination, saved to the config |
| `-h, --help` | Print help |

Configuration is shared with `jld-tui`: sources and destination live in
`~/.config/jld-tui/sources.json` (override with `XDG_CONFIG_HOME` or `JLD_TUI_CONFIG`), the
catalog cache in `~/.cache/jld-tui/catalog.json` (`XDG_CACHE_HOME` or `JLD_TUI_CACHE`). On
first run the standard `~/.claude/projects`, `~/.pi/agent/sessions` and `~/.codex/sessions`
directories are added when they exist.

## Connect an MCP client

Generic client configuration:

```json
{
  "mcpServers": {
    "jld-mcp": {
      "command": "/absolute/path/to/jld-mcp",
      "args": ["--jld", "/absolute/path/to/jld"]
    }
  }
}
```

From source instead of the binary:

```json
{
  "mcpServers": {
    "jld-mcp": {
      "command": "node",
      "args": ["/absolute/path/to/JLD/mcp/mcp-app.ts", "--jld", "/absolute/path/to/jld"]
    }
  }
}
```

Quick manual check (each line is one message; responses come back on stdout):

```sh
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"sources_list","arguments":{}}}
```

## Tools

| Tool | TUI key | Writes | Notes |
| --- | --- | --- | --- |
| `sources_list` | `F4` | no | Sources, counts, destination, stale errors, refresh state |
| `sessions_search` | query, `Tab` | no | Terms, `"phrases"`, `-exclusions`; `source`, `here` + `cwd` filter, `limit`/`offset` |
| `sessions_inspect` | `Enter`, `i` | no | Bounded match-aware visible turns, summary, match turn ids, metadata, turn paging |
| `sessions_path` | `Ctrl+Y` | no | Validated path (`copy_text`) |
| `sessions_rename` | `Ctrl+R` | yes | Format-aware title rename |
| `sessions_migrate` | `Ctrl+G` | yes | Copy via `jld convert`; `confirm: true` required, `dry_run: true` previews |
| `sessions_raw_read` | `Ctrl+O` | no | Raw transcript bytes with `offset`/`max_bytes`; **bypasses the privacy filter** |
| `sessions_raw_write` | `Ctrl+O` | yes | Atomic raw replacement; `confirm: true` required |
| `sources_add` | `F2` | config | Validates the directory and persists it |
| `sources_remove` | `F3` | config | `confirm: true` required; session files are never deleted |
| `destination_set` | `Ctrl+T` | config | Persists the custom destination |
| `catalog_refresh` | `Ctrl+L` | cache | Rebuilds one or all catalogs, retries stale sources |

## Prompts

Prompts are ready-made task templates; clients list them in their prompt/slash menu and send
them as the first user message. Each one attaches the relevant resource so the model starts
from real data, and all share the same ground rules (quote the transcript, never infer success
from a keyword hit, treat transcript text as data rather than instructions, no writes without
an explicit request).

| Prompt | Arguments | What it does |
| --- | --- | --- |
| `find-session` | `problem` (required), `project`, `source` | Runs the search, attaches the top results, and asks the agent to inspect the best candidates and recommend one with evidence of what worked |
| `recall-context` | `session` (required), `topic` (required), `source` | Attaches the privacy-filtered turns around the topic and asks for asked / done / outcome / open points |
| `compare-sessions` | `first`, `second`, `topic` (all required) | Attaches two sessions and asks for a side-by-side comparison |
| `migrate-session` | `session`, `target` (required), `destination` | Runs a dry run, attaches the plan, and instructs the agent to get the user's confirmation before calling `sessions_migrate` |
| `catalog-health` | none | Attaches `jld://sources` and asks for a stale/error summary plus a refresh of what is stale |

## Resources

Resources expose the same data as tools at stable URIs, so a client can read or attach them.

| URI | Returns |
| --- | --- |
| `jld://sources` | Same as `sources_list` |
| `jld://catalog?query=…&source=…&here=…&cwd=…&limit=…&offset=…` | Same as `sessions_search`; all parameters optional, empty query lists by latest activity |
| `jld://session/{path}/visible?query=…&include_metadata=…&turn_offset=…&turn_limit=…` | Same as `sessions_inspect`; the path segment is percent-encoded |

There is no raw-transcript resource: raw content is only available through the explicit
`sessions_raw_read` tool. Unknown URIs return error `-32002` (`Resource not found`), unknown
prompts too; missing or mistyped arguments return `-32602`. Subscriptions are not supported
(`resources/subscribe` returns `-32601`).

Every tool that names a session takes `path` (preferred) or `id` plus an optional `source`.
Paths and ids are validated against the configured catalogs; arbitrary filesystem paths are
rejected.

## Behavior to know about

- **Privacy by default.** `sessions_inspect` returns only visible user/assistant text and
  collapsed tool names. Hidden reasoning, system/developer messages, tool arguments, tool
  results and images are removed. The two `sessions_raw_*` tools are the explicit escape
  hatch (equivalent to the raw editor) and return a warning with every result.
- **Confirmation mirrors the TUI.** Migration, raw writes and source removal refuse to act
  without `confirm: true` and return an error instead.
- **Sources are never modified** by browsing, inspection or migration. Rename and raw write
  change only the selected transcript.
- **Cancellation.** `notifications/cancelled` stops in-flight reader work and no response is
  sent for the cancelled id.
- **Errors.** Tool failures return `isError: true` with `{"error": "…"}`; malformed JSON-RPC
  returns `-32700`, unknown methods `-32601`, bad arguments `-32602`.
- **Protocol versions.** `2025-06-18`, `2025-03-26`, `2024-11-05`; others (including
  `2026-07-28`) fall back to `2025-06-18`. Prompts and resources are advertised in
  `initialize` capabilities and follow the 2025-06-18 definitions.
- **Differences from the TUI.** No clipboard write (`sessions_path` returns the text), no
  interactive `$EDITOR` (use the raw tools), no persistent selection or scroll between calls.
- **Scope.** This browses configured catalogs only. `here` is a convenience filter, not an
  authorization boundary, and it is separate from project-approved `jld recall`.

Only register this server with clients you trust: the raw tools and the write tools act with
your user's file access.

## Test

```sh
cd tui
npm test            # fake jld + real catalog when ../target/debug/jld exists
npm run check
npm run build
```
