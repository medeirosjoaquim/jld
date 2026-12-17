#!/usr/bin/env node
import { JldBackend } from "../tui/src/backend.ts"
import { loadRuntimeConfig, parseArgs } from "../tui/src/cli.ts"
import { saveConfig, validateSourceDirectory } from "../tui/src/config.ts"
import { createMcpServer, runMcpStdio } from "./server.ts"

function printHelp() {
  console.log(`jld-mcp — MCP stdio server for JLD session catalogs and actions

Usage:
  jld-mcp [--jld PATH] [--dest DIR] [--source DIR]...

Serves JSON-RPC 2.0 MCP over stdin/stdout (newline-delimited messages, protocol
versions 2025-06-18, 2025-03-26 and 2024-11-05): tools, prompts and resources.

Tools:
  sources_list          configured sources, counts, destination, stale/errors
  sessions_search       JLD query, source scope, Here cwd filter, pagination
  sessions_inspect      bounded match-aware visible turns, metadata toggle
  sessions_path         validated session path (Copy path)
  sessions_rename       format-aware title rename
  sessions_migrate      copy via jld convert, confirm or dry_run
  sessions_raw_read     explicit raw transcript escape hatch (bounded/paged)
  sessions_raw_write    explicit atomic raw edit, requires confirm: true
  sources_add           add and persist a directory
  sources_remove        remove a source entry, never files, confirm: true
  destination_set       persist custom migration destination
  catalog_refresh       rebuild catalogs and retry stale refreshes

Prompts:
  find-session, recall-context, compare-sessions, migrate-session, catalog-health

Resources:
  jld://sources
  jld://catalog{?query,source,here,cwd,limit,offset}
  jld://session/{path}/visible{?query,include_metadata,turn_offset,turn_limit}

Options:
  -s, --source DIR   add a source directory and save it to the config
  -d, --dest DIR     initial custom destination directory for migrations
      --jld PATH     path to the jld binary (default: $JLD_BIN or target/{release,debug}/jld)
`)
}

const args = parseArgs(process.argv.slice(2))
if (args.help) {
  printHelp()
  process.exit(0)
}

const { config, dest } = loadRuntimeConfig(args)

let backend: JldBackend
try {
  backend = new JldBackend(args.jld)
} catch (error) {
  console.error(`jld-mcp: ${error instanceof Error ? error.message : String(error)}`)
  process.exit(1)
}

const server = createMcpServer({
  sources: config.sources,
  dest,
  backend,
  validateDirectory: validateSourceDirectory,
  onSave: ({ sources, dest }) => {
    saveConfig({ sources, dest: dest || undefined })
  },
})
void runMcpStdio(server).catch((error) => {
  console.error(`jld-mcp: ${error instanceof Error ? error.message : String(error)}`)
  process.exit(1)
})
