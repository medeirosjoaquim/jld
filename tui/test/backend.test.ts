import assert from "node:assert/strict"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import { spawnSync } from "node:child_process"
import test from "node:test"
import { findJldBinary, JldBackend, renameSession, sessionPreview, type SessionInfo } from "../src/backend.ts"

function tempDir(): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), "jld-tui-test-"))
}

function writeLines(file: string, values: unknown[]) {
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, values.map((value) => JSON.stringify(value)).join("\n") + "\n")
}

function session(format: string, file: string, id: string, title = "Old title"): SessionInfo {
  return { format, id, title, path: file, cwd: "/work/demo", updated_at: "2026-12-01T10:00:00Z" }
}

test("rename claude-code updates every ai-title record and adds one when missing", async () => {
  const dir = tempDir()
  const file = path.join(dir, "c1.jsonl")
  writeLines(file, [
    { type: "ai-title", aiTitle: "Old", sessionId: "c1" },
    { type: "user", uuid: "u1", message: { role: "user", content: "hello" } },
    { type: "ai-title", aiTitle: "Old", sessionId: "c1" },
  ])
  const result = await renameSession(session("claude-code", file, "c1"), "  New\ntitle  ")
  assert.equal(result.title, "New title")
  const lines = fs.readFileSync(file, "utf8").trim().split("\n").map((line) => JSON.parse(line))
  assert.deepEqual(lines.filter((line) => line.type === "ai-title").map((line) => line.aiTitle), [
    "New title",
    "New title",
  ])
  assert.equal(lines[1].message.content, "hello")

  const bare = path.join(dir, "c2.jsonl")
  writeLines(bare, [{ type: "user", uuid: "u1", message: { role: "user", content: "hi" } }])
  await renameSession(session("claude-code", bare, "c2"), "Added title")
  const added = fs.readFileSync(bare, "utf8").trim().split("\n").map((line) => JSON.parse(line))
  assert.equal(added.at(-1).type, "ai-title")
  assert.equal(added.at(-1).aiTitle, "Added title")
  assert.equal(added.at(-1).sessionId, "c2")
})

test("rename pi appends a session_info entry with a unique id and the leaf as parent", async () => {
  const dir = tempDir()
  const file = path.join(dir, "p1.jsonl")
  writeLines(file, [
    { type: "session", version: 3, id: "p1", cwd: "/work/demo", timestamp: "2026-01-01T00:00:00Z" },
    {
      type: "message",
      id: "m1",
      parentId: null,
      timestamp: "2026-01-01T00:00:01Z",
      message: { role: "user", content: [{ type: "text", text: "hi" }] },
    },
  ])
  await renameSession(session("pi", file, "p1"), "Pi title")
  await renameSession(session("pi", file, "p1"), "Pi title 2")
  const lines = fs.readFileSync(file, "utf8").trim().split("\n").map((line) => JSON.parse(line))
  const infos = lines.filter((line) => line.type === "session_info")
  assert.equal(infos.length, 2)
  assert.equal(infos[0].name, "Pi title")
  assert.equal(infos[0].parentId, "m1")
  assert.match(infos[0].id, /^[0-9a-f]+$/)
  assert.notEqual(infos[0].id, infos[1].id)
  assert.equal(infos[1].parentId, infos[0].id)
  assert.equal(infos[1].name, "Pi title 2")
})

test("rename codex updates session_index.jsonl and creates it when absent", async () => {
  const dir = tempDir()
  const home = path.join(dir, ".codex")
  const index = path.join(home, "session_index.jsonl")
  const file = path.join(home, "sessions", "2026", "01", "01", "rollout-x1.jsonl")
  writeLines(file, [{ type: "session_meta", payload: { id: "x1" } }])
  writeLines(index, [
    { id: "other", thread_name: "Other", updated_at: "2026-01-01T00:00:00Z" },
    { id: "x1", thread_name: "Old", updated_at: "2026-01-01T00:00:00Z" },
  ])
  await renameSession(session("codex", file, "x1"), "Codex title")
  const lines = fs.readFileSync(index, "utf8").trim().split("\n").map((line) => JSON.parse(line))
  assert.equal(lines[0].thread_name, "Other")
  assert.equal(lines[1].thread_name, "Codex title")
  assert.notEqual(lines[1].updated_at, "2026-01-01T00:00:00Z")

  const dir2 = tempDir()
  const home2 = path.join(dir2, ".codex")
  const file2 = path.join(home2, "sessions", "2026", "01", "01", "rollout-x2.jsonl")
  writeLines(file2, [{ type: "session_meta", payload: { id: "x2" } }])
  await renameSession(session("codex", file2, "x2"), "Fresh index title")
  const index2 = path.join(home2, "session_index.jsonl")
  assert.equal(fs.existsSync(index2), true)
  const added = JSON.parse(fs.readFileSync(index2, "utf8").trim())
  assert.equal(added.id, "x2")
  assert.equal(added.thread_name, "Fresh index title")
})

test("rename an inferred schema updates its title/name field", async () => {
  const dir = tempDir()
  const file = path.join(dir, "generic.jsonl")
  writeLines(file, [
    { type: "session", id: "s1", cwd: "/work/demo", title: "Generic old" },
    { type: "msg", role: "user", id: "e1", content: "hi" },
  ])
  await renameSession(session("inferred", file, "s1"), "Generic new")
  const lines = fs.readFileSync(file, "utf8").trim().split("\n").map((line) => JSON.parse(line))
  assert.equal(lines[0].title, "Generic new")

  const plain = path.join(dir, "plain.jsonl")
  writeLines(plain, [{ type: "msg", role: "user", id: "e1", content: "no title here" }])
  await assert.rejects(
    () => renameSession(session("inferred", plain, "s1"), "Nope"),
    /no title\/name field/,
  )
})

test("rename rejects an empty title", async () => {
  const dir = tempDir()
  const file = path.join(dir, "c.jsonl")
  writeLines(file, [{ type: "ai-title", aiTitle: "Old", sessionId: "c1" }])
  await assert.rejects(() => renameSession(session("claude-code", file, "c1"), "   \n "), /empty/)
})

test("sessionPreview extracts visible turns", () => {
  const dir = tempDir()
  const file = path.join(dir, "c.jsonl")
  writeLines(file, [
    { type: "user", message: { role: "user", content: "Run the migration" } },
    {
      type: "assistant",
      message: {
        role: "assistant",
        content: [
          { type: "text", text: "Running it now." },
          { type: "tool_use", id: "t1", name: "Bash", input: { command: "ls" } },
        ],
      },
    },
  ])
  const preview = sessionPreview(session("claude-code", file, "c1"), 10)
  assert.match(preview[0], /You: Run the migration/)
  assert.match(preview[1], /Assistant: Running it now\. \[tool Bash\]/)
})

test("JldBackend shells out to jld and parses list/move reports", async () => {
  const dir = tempDir()
  const fake = path.join(dir, "fake-jld.mjs")
  fs.writeFileSync(
    fake,
    `#!/usr/bin/env node
const args = process.argv.slice(2)
if (args.includes("--list")) {
  const query = args.at(-1) === "--" ? "" : (args.at(-1) || "")
  console.log(JSON.stringify([{ format: "pi", id: "p1", title: query || "all", path: "/src/p1.jsonl" }]))
} else {
  console.log(JSON.stringify({
    source: { id: "p1" }, to: "claude-code",
    target: { path: "/dest/p1.jsonl", session_id: "s1", written: true, lines: 7 },
    check: { valid: true }, warnings: ["one warning"]
  }))
}
`,
    { mode: 0o755 },
  )
  const backend = new JldBackend(fake)
  const listed = await backend.listSessions("/src", "migration lock")
  assert.equal(listed.length, 1)
  assert.equal(listed[0].title, "migration lock")
  const moved = await backend.moveSession("/src", "/dest", {
    format: "pi",
    id: "p1",
    path: "/src/p1.jsonl",
  })
  assert.equal(moved.targetFormat, "claude-code")
  assert.equal(moved.targetPath, "/dest/p1.jsonl")
  assert.equal(moved.lines, 7)
  assert.deepEqual(moved.warnings, ["one warning"])
})

test("findJldBinary skips a stale JLD_BIN and finds one that supports convert", () => {
  const dir = tempDir()
  const stale = path.join(dir, "stale-jld")
  fs.writeFileSync(stale, "#!/bin/sh\nexit 2\n", { mode: 0o755 })
  const oldBin = process.env.JLD_BIN
  process.env.JLD_BIN = stale
  try {
    const found = findJldBinary()
    assert.notEqual(found, stale)
    const check = spawnSync(found, ["convert", "--help"], { stdio: "ignore" })
    assert.equal(check.status, 0, `found binary ${found} does not support convert`)
  } finally {
    if (oldBin === undefined) delete process.env.JLD_BIN
    else process.env.JLD_BIN = oldBin
  }
})
