#!/usr/bin/env node
// Cold-read latency and peak memory for purpose-built reader fixtures.
// Run from tui/: node scripts/measure-reader.ts
import { spawnSync } from "node:child_process"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import { fileURLToPath } from "node:url"
import { readVisibleTurns } from "../src/backend.ts"

const script = fileURLToPath(import.meta.url)
const root = fs.mkdtempSync(path.join(os.tmpdir(), "jld-reader-measure-"))

function writePiMessages(file: string, id: string, texts: string[]) {
  fs.mkdirSync(path.dirname(file), { recursive: true })
  const fd = fs.openSync(file, "w")
  fs.writeSync(fd, JSON.stringify({ type: "session", id, cwd: "/work/shop", timestamp: 1, version: 3 }) + "\n")
  texts.forEach((text, i) => {
    fs.writeSync(
      fd,
      JSON.stringify({
        type: "message",
        id: `${id}m${i}`,
        parentId: i === 0 ? null : `${id}m${i - 1}`,
        timestamp: i + 2,
        message: { role: "user", content: [{ type: "text", text }], timestamp: i + 2 },
      }) + "\n",
    )
  })
  fs.closeSync(fd)
}

if (process.argv.includes("--child")) {
  const file = process.argv[process.argv.indexOf("--file") + 1] ?? ""
  const query = process.argv[process.argv.indexOf("--query") + 1] ?? ""
  const rssBefore = process.memoryUsage().rss
  const t0 = performance.now()
  const read = await readVisibleTurns(file, "pi", { query })
  const coldMs = performance.now() - t0
  const rssAfter = process.memoryUsage().rss
  console.log(
    JSON.stringify({
      cold_ms: Number(coldMs.toFixed(2)),
      max_rss_kb: process.resourceUsage().maxRSS,
      rss_before_kb: Math.round(rssBefore / 1024),
      rss_after_kb: Math.round(rssAfter / 1024),
      coverage: read.coverage,
      total_turns: read.totalTurns,
      retained_turns: read.turns.length,
      total_matches: read.totalMatches,
      malformed: read.malformed,
      oversized: read.oversized,
      has_strontium: JSON.stringify(read.turns).includes("strontium"),
      has_palladium: JSON.stringify(read.turns).includes("palladium"),
      has_needle: JSON.stringify(read.turns).includes("needle"),
    }),
  )
  fs.rmSync(root, { recursive: true, force: true })
  process.exit(0)
}

const splitTexts: string[] = []
for (let i = 0; i < 4010; i++) splitTexts.push(i === 2200 ? "strontium" : i === 2201 ? "palladium" : "blah")
const splitFile = path.join(root, "split.jsonl")
writePiMessages(splitFile, "split", splitTexts)
const largeFile = path.join(root, "large.jsonl")
writePiMessages(largeFile, "large", ["hello", "abc ".repeat(350000) + "needle", "done"])
const hugeFile = path.join(root, "huge.jsonl")
writePiMessages(hugeFile, "huge", ["before", "x".repeat(5 * 1024 * 1024), "after"])

const cases = [
  ["split_terms_4010", splitFile, "strontium palladium"],
  ["large_valid_1_4mb_line", largeFile, "needle"],
  ["oversized_5mb_line", hugeFile, "after"],
] as const
const results: Record<string, unknown> = {}
for (const [name, file, query] of cases) {
  const out = spawnSync(process.execPath, [script, "--child", "--file", file, "--query", query], {
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  })
  if (out.status !== 0) {
    console.error(out.stderr)
    process.exit(1)
  }
  results[name] = JSON.parse(out.stdout.trim())
}
fs.rmSync(root, { recursive: true, force: true })
console.log(JSON.stringify(results, null, 2))
