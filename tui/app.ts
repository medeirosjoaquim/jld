#!/usr/bin/env node
import { spawnSync } from "node:child_process"
import { runApp } from "tui"
import { JldBackend } from "./src/backend.ts"
import { loadRuntimeConfig, parseArgs } from "./src/cli.ts"
import { saveConfig, validateSourceDirectory } from "./src/config.ts"
import { buildTui, pickerKeyHelp } from "./src/ui.ts"

function printHelp() {
  console.log(`jld-tui — keyboard-first picker and read-only conversation inspector for LLM sessions

Usage:
  jld-tui [--jld PATH] [--dest DIR] [--source DIR]...

The app opens on a single searchable session list with one active query and one
visible scope. Type a fragment immediately; Enter opens the read-only Inspect
view at the matching turn; Esc returns to the same selection and scroll position.
Sources and destination are remembered in ~/.config/jld-tui/sources.json (or
$XDG_CONFIG_HOME/jld-tui/sources.json / $JLD_TUI_CONFIG). For agents, run the
separate jld-mcp command for the MCP stdio server.

${pickerKeyHelp("picker").join("\n")}

Options:
  -s, --source DIR   add a source directory (repeatable; also shown in F4 Sources)
  -d, --dest DIR     custom destination directory for migrations
      --jld PATH     path to the jld binary (default: $JLD_BIN or target/{release,debug}/jld)
`)
}
const rawArgs = process.argv.slice(2)
if (rawArgs[0] === "mcp") {
  console.error("jld-tui: the MCP stdio server is the separate `jld-mcp` command")
  process.exit(2)
}
const args = parseArgs(rawArgs)
if (args.help) {
  printHelp()
  process.exit(0)
}

const { config, dest } = loadRuntimeConfig(args)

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

let app = startApp()

function startApp() {
  const next = runApp(controller.options)
  controller.onChange(() => next.redraw())
  controller.setFocus((id) => next.focus(id))
  return next
}

controller.setEditor((session) => {
  const editor = process.env.VISUAL || process.env.EDITOR || "vi"
  app.stop()
  const result = spawnSync(editor, [session.path], { stdio: "inherit" })
  app = startApp()
  if (result.error) return result.error.message
  if (result.status !== 0) return `${editor} exited with ${result.status ?? "signal"}`
  return null
})

void controller.refresh()
