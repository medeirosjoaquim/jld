import assert from "node:assert/strict"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import test from "node:test"
import {
  configPath,
  defaultSources,
  expandHome,
  loadConfig,
  saveConfig,
  suggestSourceName,
  validateSourceDirectory,
} from "../src/config.ts"

function tempDir(): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), "jld-tui-config-"))
}

test("config path honors JLD_TUI_CONFIG and XDG_CONFIG_HOME", () => {
  const dir = tempDir()
  const oldConfig = process.env.JLD_TUI_CONFIG
  const oldXdg = process.env.XDG_CONFIG_HOME
  try {
    process.env.JLD_TUI_CONFIG = path.join(dir, "custom.json")
    assert.equal(configPath(), path.join(dir, "custom.json"))
    process.env.JLD_TUI_CONFIG = path.join(dir, "dir")
    assert.equal(configPath(), path.join(dir, "dir", "sources.json"))
    delete process.env.JLD_TUI_CONFIG
    process.env.XDG_CONFIG_HOME = dir
    assert.equal(configPath(), path.join(dir, "jld-tui", "sources.json"))
  } finally {
    if (oldConfig === undefined) delete process.env.JLD_TUI_CONFIG
    else process.env.JLD_TUI_CONFIG = oldConfig
    if (oldXdg === undefined) delete process.env.XDG_CONFIG_HOME
    else process.env.XDG_CONFIG_HOME = oldXdg
  }
})

test("defaultSources finds existing standard directories from env overrides", () => {
  const dir = tempDir()
  const claude = path.join(dir, "claude")
  const pi = path.join(dir, "pi")
  const codex = path.join(dir, "codex")
  fs.mkdirSync(path.join(claude, "projects"), { recursive: true })
  fs.mkdirSync(path.join(pi, "sessions"), { recursive: true })
  fs.mkdirSync(path.join(codex, "sessions"), { recursive: true })
  const old = {
    claude: process.env.CLAUDE_CONFIG_DIR,
    pi: process.env.PI_CODING_AGENT_DIR,
    codex: process.env.CODEX_HOME,
  }
  try {
    process.env.CLAUDE_CONFIG_DIR = claude
    process.env.PI_CODING_AGENT_DIR = pi
    process.env.CODEX_HOME = codex
    const sources = defaultSources()
    assert.deepEqual(sources, [
      { name: "claude", path: path.join(claude, "projects") },
      { name: "pi", path: path.join(pi, "sessions") },
      { name: "codex", path: path.join(codex, "sessions") },
    ])
  } finally {
    for (const [key, value] of [
      ["CLAUDE_CONFIG_DIR", old.claude],
      ["PI_CODING_AGENT_DIR", old.pi],
      ["CODEX_HOME", old.codex],
    ] as const) {
      if (value === undefined) delete process.env[key]
      else process.env[key] = value
    }
  }
})

test("saveConfig and loadConfig round-trip sources and destination", () => {
  const dir = tempDir()
  const file = path.join(dir, "nested", "sources.json")
  const old = process.env.JLD_TUI_CONFIG
  process.env.JLD_TUI_CONFIG = file
  try {
    const config = {
      sources: [
        { name: "claude", path: "/work/claude" },
        { name: "custom", path: "/work/custom" },
      ],
      dest: "/work/dest",
    }
    saveConfig(config)
    assert.equal(fs.statSync(file).mode & 0o777, 0o600)
    assert.deepEqual(loadConfig(), config)
  } finally {
    if (old === undefined) delete process.env.JLD_TUI_CONFIG
    else process.env.JLD_TUI_CONFIG = old
  }
})

test("suggestSourceName recognizes standard tools and deduplicates names", () => {
  assert.equal(suggestSourceName("/home/a/.claude/projects", []), "claude")
  assert.equal(suggestSourceName("/home/a/.pi/agent/sessions", []), "pi")
  assert.equal(suggestSourceName("/home/a/.codex/sessions", []), "codex")
  assert.equal(suggestSourceName("/tmp/my sessions", []), "my-sessions")
  const existing = [{ name: "claude", path: "/one" }]
  assert.equal(suggestSourceName("/tmp/.claude/projects", existing), "claude-2")
})

test("expandHome and validateSourceDirectory", () => {
  assert.equal(expandHome("~"), os.homedir())
  assert.equal(expandHome("~/sessions"), path.join(os.homedir(), "sessions"))
  const dir = tempDir()
  assert.equal(validateSourceDirectory(dir), null)
  const file = path.join(dir, "file.jsonl")
  fs.writeFileSync(file, "{}\n")
  assert.match(validateSourceDirectory(file) ?? "", /not a directory/)
  assert.match(validateSourceDirectory(path.join(dir, "missing")) ?? "", /does not exist/)
})

import { spawnSync } from "node:child_process"
import * as pathModule from "node:path"
import { fileURLToPath } from "node:url"

test("launcher help agrees with the picker shortcuts and first-run story", () => {
  const here = pathModule.dirname(fileURLToPath(import.meta.url))
  const root = pathModule.resolve(here, "..")
  const out = spawnSync(process.execPath, ["app.ts", "--help"], {
    cwd: root,
    encoding: "utf8",
    env: { ...process.env, HOME: tempDir(), XDG_CONFIG_HOME: tempDir(), XDG_CACHE_HOME: tempDir() },
  })
  assert.equal(out.status, 0, out.stderr)
  const help = out.stdout
  assert.match(help, /Enter\s+Open the selected session readonly|Enter\s+Open the selected session read-only/)
  assert.match(help, /F4\s+Open the Sources drawer/)
  assert.match(help, /F1\s+Contextual, scrollable help/)
  assert.match(help, /Ctrl\+G\s+Copy the selected session/)
  assert.match(help, /Ctrl\+M is not Migrate/)
  assert.match(help, /single-letter actions/i)
  assert.doesNotMatch(help, /single letters quit|q — quit|ctrl\+m\s+migrate/i)
  assert.doesNotMatch(help, /jld-tui mcp/)
  assert.match(help, /separate jld-mcp command/)

  const oldMcp = spawnSync(process.execPath, ["app.ts", "mcp"], {
    cwd: root,
    encoding: "utf8",
    env: { ...process.env, HOME: tempDir(), XDG_CONFIG_HOME: tempDir(), XDG_CACHE_HOME: tempDir() },
  })
  assert.equal(oldMcp.status, 2)
  assert.match(oldMcp.stderr, /separate `jld-mcp` command/)
})
