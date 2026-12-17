#!/usr/bin/env node
// Build the native jld-tui executable. (jld-mcp is built from the top-level mcp/ package.) scriptc needs clang + a linker on PATH;
// if clang is missing, fall back to a local emsdk toolchain when present.
import { spawnSync } from "node:child_process"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"

const root = path.resolve(import.meta.dirname, "..")
const env = { ...process.env }
const configured = env.SCRIPTC_LINKER && env.SCRIPTC_LINKER.trim()
if (!configured) {
  const onPath = spawnSync("clang", ["--version"], { stdio: "ignore" })
  if (onPath.error || onPath.status !== 0) {
    const candidates = [
      process.env.EMSDK && path.join(process.env.EMSDK, "upstream", "bin"),
      path.join(os.homedir(), "tools", "emsdk", "upstream", "bin"),
    ].filter(Boolean)
    for (const dir of candidates) {
      const clang = path.join(dir, "clang")
      if (fs.existsSync(clang)) {
        env.PATH = dir + path.delimiter + (env.PATH ?? "")
        console.error(`build: clang not on PATH; using ${clang}`)
        break
      }
    }
  }
}
for (const [entry, output] of [
  ["app.ts", "jld-tui"],
]) {
  const result = spawnSync(
    process.platform === "win32" ? "npx.cmd" : "npx",
    ["tui", "build", entry, "-o", output],
    { cwd: root, env, stdio: "inherit" },
  )
  if (result.error) {
    console.error(result.error.message)
    process.exit(1)
  }
  if (result.status !== 0) process.exit(result.status ?? 1)
}
