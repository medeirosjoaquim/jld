#!/usr/bin/env node
// Build the native jld-mcp executable. scriptc needs clang + a linker on PATH;
// if clang is missing, fall back to a local emsdk toolchain when present.
import { spawnSync } from "node:child_process"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"

const root = path.resolve(import.meta.dirname, "..")
const env = { ...process.env }
if (!(env.SCRIPTC_LINKER && env.SCRIPTC_LINKER.trim())) {
  const onPath = spawnSync("clang", ["--version"], { stdio: "ignore" })
  if (onPath.error || onPath.status !== 0) {
    const candidates = [
      process.env.EMSDK && path.join(process.env.EMSDK, "upstream", "bin"),
      path.join(os.homedir(), "tools", "emsdk", "upstream", "bin"),
    ].filter(Boolean)
    for (const dir of candidates) {
      if (fs.existsSync(path.join(dir, "clang"))) {
        env.PATH = dir + path.delimiter + (env.PATH ?? "")
        console.error(`build: clang not on PATH; using ${dir}`)
        break
      }
    }
  }
}
const result = spawnSync(
  process.platform === "win32" ? "npx.cmd" : "npx",
  ["tui", "build", "mcp-app.ts", "-o", "jld-mcp"],
  { cwd: root, env, stdio: "inherit" },
)
if (result.error) {
  console.error(result.error.message)
  process.exit(1)
}
process.exit(result.status ?? 1)
