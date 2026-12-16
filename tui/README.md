# jld-tui

A terminal app built with [`vercel-labs/tui`](https://github.com/vercel-labs/tui) for working
with LLM coding-agent sessions through JLD.

## Screens

1. **Sources** — the first screen lists your configured session directories plus
   `<all sessions>`. Select `<all sessions>` to search across every source, or select one
   source (for example `claude`) to search only that directory.
   - `ctrl+a` / `a` — add a source directory (Claude Code, pi, Codex or any inferred JSONL
     session directory)
   - `ctrl+x` / `x` — remove the selected source (asks for confirmation; session files are
     never touched)
   - `enter` — open the selected source's sessions
   - `f1` — help
   - `q` / `ctrl+c` — quit

2. **Sessions** — search sessions in the chosen scope (one source or all sources) by title,
   prompt and visible message text, with a preview pane of metadata and recent turns.
   - `esc` — back to sources
   - `ctrl+r` — rename the selected session title (format-aware)
   - `ctrl+o` — edit the raw transcript in `$VISUAL` / `$EDITOR`
   - `ctrl+g` — move / convert the selected session to the destination directory
   - `ctrl+t` — change destination directory
   - `ctrl+l` — refresh
   - `ctrl+y` — copy the selected session path
   - `f1` — help
   - `ctrl+c` — quit

Sources and the destination are remembered in
`~/.config/jld-tui/sources.json` (or `$XDG_CONFIG_HOME/jld-tui/sources.json` /
`$JLD_TUI_CONFIG`). On first run, existing standard directories (`~/.claude/projects`,
`~/.pi/agent/sessions`, `~/.codex/sessions`) are listed automatically.

## Rename formats

- Claude Code: updates every `ai-title` entry (adds one if missing)
- pi: appends a `session_info` entry with a fresh id and leaf parent
- Codex: updates `session_index.jsonl` (`thread_name`, `updated_at`)
- inferred schemas: updates the observed `title`/`name` field

## Run

```sh
# build the jld binary first (or point --jld / JLD_BIN at one)
cargo build --release

cd tui
npm install
./jld-tui                 # or: node app.ts
```

Optional flags:

- `--jld PATH` — choose the `jld` binary (default: `$JLD_BIN`, repo `target/{release,debug}/jld`,
  or a `jld` on `PATH` that supports `jld convert`; stale binaries are skipped)
- `--source DIR` — add a directory to the sources list
- `--dest DIR` — set the destination directory for move/convert

`jld` must be a build that includes `jld convert`; rebuild with `cargo build --release` if you
have an older binary.

## Test and build

```sh
npm test                      # node:test backend, config and createTestApp UI tests
npm run check                 # typecheck/native compile check through the tui CLI
npm run build                 # native binary ./jld-tui
```

`npm run build` needs `clang` and a linker on `PATH` (for example `sudo apt-get install clang lld`).
`scripts/build.mjs` falls back to `$EMSDK/upstream/bin` or `~/tools/emsdk/upstream/bin` when
`clang` is not on `PATH`, and honors `SCRIPTC_LINKER` if you want to pick a specific driver.

Notes:
- Moves copy the adapted session to the destination; source files are never modified.
- Existing destination files are never overwritten unless you pass `--force` through
  `jld convert` manually (the TUI surfaces the error).
- Editing is raw JSONL editing in your editor; renaming is structured and safe.
