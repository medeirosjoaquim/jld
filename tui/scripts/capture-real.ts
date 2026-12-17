#!/usr/bin/env node
// Capture 80x24 and 130x32 renders using the real Rust catalog + real synthetic `jld demo`
// fixtures in an isolated temporary HOME/XDG sandbox. Run from tui/ with TZ=UTC:
//   TZ=UTC node scripts/capture-real.ts
import { spawnSync } from "node:child_process"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import { createTestApp } from "tui"
import { JldBackend } from "../src/backend.ts"
import { buildTui } from "../src/ui.ts"

const root = path.resolve(import.meta.dirname, "..", "..")
const jld =
  process.env.JLD_BIN ??
  (fs.existsSync(path.join(root, "target/debug/jld"))
    ? path.join(root, "target/debug/jld")
    : path.join(root, "target/release/jld"))
const sandbox = fs.mkdtempSync(path.join(os.tmpdir(), "jld-tui-real-capture-"))
const env = {
  ...process.env,
  HOME: path.join(sandbox, "home"),
  XDG_CONFIG_HOME: path.join(sandbox, "config"),
  XDG_CACHE_HOME: path.join(sandbox, "cache"),
  XDG_DATA_HOME: path.join(sandbox, "data"),
  XDG_STATE_HOME: path.join(sandbox, "state"),
  JLD_BIN: jld,
  TZ: "UTC",
}
fs.mkdirSync(env.HOME, { recursive: true })
const demoDir = path.join(sandbox, "demo")
const made = spawnSync(jld, ["demo", "--dir", demoDir, "--yes"], { env, encoding: "utf8" })
if (made.status !== 0) {
  console.error(made.stderr)
  process.exit(1)
}
const pi = path.join(demoDir, "sessions/pi")
const claude = path.join(demoDir, "sessions/claude-code")
const shop = path.join(demoDir, "work/shop")
const FIXED_NOW = new Date(Date.UTC(2026, 11, 16, 10, 0, 0)).getTime()

async function render(columns: number, rows: number, mode: "initial" | "here" | "query" | "inspect") {
  const backend = new JldBackend(jld, path.join(sandbox, `catalog-${columns}-${mode}.json`))
  const controller = buildTui({
    sources: [
      { name: "pi", path: pi },
      { name: "claude", path: claude },
    ],
    backend,
    debounceMs: 0,
    startupCwd: shop,
    now: () => FIXED_NOW,
    onQuit: () => {},
    onSave: () => {},
    validateDirectory: () => null,
  })
  const app = createTestApp({ ...controller.options, columns, rows })
  controller.setFocus((id) => app.focus(id))
  await controller.refresh()
  app.settle()
  await new Promise((resolve) => setTimeout(resolve, 120))
  app.settle()
  if (mode === "here") {
    app.press("tab")
    await new Promise((resolve) => setTimeout(resolve, 80))
    app.settle()
  }
  if (mode === "query" || mode === "inspect") {
    app.type("migration lock")
    await new Promise((resolve) => setTimeout(resolve, 120))
    app.settle()
  }
  if (mode === "inspect") {
    app.input("\r")
    await new Promise((resolve) => setTimeout(resolve, 100))
    app.settle()
  }
  console.log(`\n===== ${columns}x${rows} ${mode} (real synthetic catalog) =====`)
  console.log(app.screen().join("\n"))
}

for (const [columns, rows] of [[80, 24], [130, 32]] as Array<[number, number]>) {
  await render(columns, rows, "initial")
  await render(columns, rows, "here")
  await render(columns, rows, "query")
  await render(columns, rows, "inspect")
}
fs.rmSync(sandbox, { recursive: true, force: true })
