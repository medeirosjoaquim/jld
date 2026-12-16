#!/usr/bin/env node
import { spawnSync } from "node:child_process"
import { runApp } from "tui"
import { JldBackend } from "./src/backend.ts"
import {
  expandHome,
  loadConfig,
  saveConfig,
  suggestSourceName,
  validateSourceDirectory,
} from "./src/config.ts"
import { buildTui } from "./src/ui.ts"

interface Args {
  source?: string
  dest?: string
  jld?: string
  help: boolean
}

function parseArgs(argv: string[]): Args {
  const out: Args = { help: false }
  const positionals: string[] = []
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i] ?? ""
    if (arg === "-h" || arg === "--help") {
      out.help = true
    } else if (arg === "-s" || arg === "--source") {
      out.source = argv[++i]
    } else if (arg.startsWith("--source=")) {
      out.source = arg.slice("--source=".length)
    } else if (arg === "-d" || arg === "--dest" || arg === "--destination") {
      out.dest = argv[++i]
    } else if (arg.startsWith("--dest=")) {
      out.dest = arg.slice("--dest=".length)
    } else if (arg === "--jld") {
      out.jld = argv[++i]
    } else if (arg.startsWith("--jld=")) {
      out.jld = arg.slice("--jld=".length)
    } else if (!arg.startsWith("-")) {
      positionals.push(arg)
    }
  }
  if (!out.source) out.source = positionals[0]
  if (!out.dest) out.dest = positionals[1]
  return out
}

function printHelp() {
  console.log(`jld-tui — search, rename, edit and convert LLM sessions

Usage:
  jld-tui [--jld PATH] [--dest DIR]

The first screen lists your configured session sources.  Use <all sessions> to
search across every source, or select one source (claude, pi, codex, …) to search
only that directory.  Sources and the destination are remembered in
~/.config/jld-tui/sources.json (or $XDG_CONFIG_HOME/jld-tui/sources.json /
$JLD_TUI_CONFIG).

Sources screen:
  enter    open the selected source's sessions
  a        add a source directory
  x        remove the selected source (files are untouched)
  f1       help
  q        quit

Sessions screen:
  type     search in the selected source / across all sources
  esc      back to sources
  ctrl+r   rename selected session title
  ctrl+o   edit selected transcript in $EDITOR/$VISUAL
  ctrl+g   convert/move selected session to the destination directory
  ctrl+t   change destination directory
  ctrl+l   refresh list
  ctrl+y   copy selected session path
  f1       help
  ctrl+c   quit
  tab      move focus between search field and session list

Options:
  -s, --source DIR   add a source directory (also shown on the sources screen)
  -d, --dest DIR     destination directory for move/convert
      --jld PATH     path to the jld binary (default: $JLD_BIN or target/{release,debug}/jld)
`)
}

const args = parseArgs(process.argv.slice(2))
if (args.help) {
  printHelp()
  process.exit(0)
}

const config = loadConfig()
if (args.source) {
  const normalized = expandHome(args.source)
  if (!config.sources.some((source) => source.path === normalized)) {
    config.sources.push({ name: suggestSourceName(normalized, config.sources), path: normalized })
    saveConfig(config)
  }
}
const dest = args.dest ? expandHome(args.dest) : (process.env.JLD_DEST ?? config.dest ?? "")

let backend: JldBackend
try {
  backend = new JldBackend(args.jld)
} catch (error) {
  console.error(`jld-tui: ${error instanceof Error ? error.message : String(error)}`)
  process.exit(1)
}
const controller = buildTui({
  sources: config.sources,
  dest,
  backend,
  validateDirectory: validateSourceDirectory,
  onSave: ({ sources, dest }) => {
    saveConfig({ sources, dest: dest || undefined })
  },
})

let app = runApp(controller.options)
controller.onChange(() => app.redraw())

controller.setEditor((session) => {
  const editor = process.env.VISUAL || process.env.EDITOR || "vi"
  app.stop()
  const result = spawnSync(editor, [session.path], { stdio: "inherit" })
  app = runApp(controller.options)
  controller.onChange(() => app.redraw())
  if (result.error) return result.error.message
  if (result.status !== 0) return `${editor} exited with ${result.status ?? "signal"}`
  return null
})
