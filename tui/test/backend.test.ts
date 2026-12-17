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

test("JldBackend calls jld once, caches the catalog and filters locally", async () => {
  const dir = tempDir()
  const fake = path.join(dir, "fake-jld.mjs")
  const counter = path.join(dir, "calls.txt")
  const cache = path.join(dir, "catalog.json")
  fs.writeFileSync(
    fake,
    `#!/usr/bin/env node
import fs from "node:fs"
const args = process.argv.slice(2)
if (args.includes("--list")) {
  fs.appendFileSync(${JSON.stringify(counter)}, "list;")
  console.log(JSON.stringify([{
    format: "pi", id: "p1", title: "Migration lock session", path: "/src/p1.jsonl",
    updated_at: "2026-12-10T10:00:00Z",
    search_text: "migration lock session | run the migration | backfill chunks"
  }]))
} else {
  const toIdx = args.indexOf("--to")
  const to = toIdx >= 0 ? args[toIdx + 1] : "claude-code"
  console.log(JSON.stringify({
    source: { id: "p1" }, to,
    target: { path: "/dest/p1.jsonl", session_id: "s1", written: true, lines: 7 },
    check: { valid: true }, warnings: ["one warning"]
  }))
}
`,
    { mode: 0o755 },
  )
  const oldCache = process.env.JLD_TUI_CACHE
  process.env.JLD_TUI_CACHE = cache
  try {
    const backend = new JldBackend(fake)
    const all = await backend.listSessions("/src", "")
    assert.equal(all.length, 1)
    assert.equal(all[0].title, "Migration lock session")
    assert.equal(fs.readFileSync(counter, "utf8").split(";").filter(Boolean).length, 1)

    // Content search uses the cached search_text without another jld invocation.
    const matched = await backend.listSessions("/src", "backfill chunks")
    assert.equal(matched.length, 1)
    const phraseMiss = await backend.listSessions("/src", '"lock backfill"')
    assert.equal(phraseMiss.length, 0)
    const excluded = await backend.listSessions("/src", "migration -backfill")
    assert.equal(excluded.length, 0)
    assert.equal(fs.readFileSync(counter, "utf8").split(";").filter(Boolean).length, 1)
    assert.equal(fs.existsSync(cache), true)

    // A new backend loads the disk catalog immediately, then refreshes in the background.
    const second = new JldBackend(fake)
    const fromDisk = await second.listSessions("/src", "migration lock")
    assert.equal(fromDisk.length, 1)
    for (let i = 0; i < 100; i++) {
      if (fs.readFileSync(counter, "utf8").split(";").filter(Boolean).length >= 2) break
      await new Promise((resolve) => setTimeout(resolve, 10))
    }
    assert.equal(fs.readFileSync(counter, "utf8").split(";").filter(Boolean).length >= 2, true)

    const moved = await backend.moveSession("/src", "/dest", {
      format: "pi",
      id: "p1",
      path: "/src/p1.jsonl",
    })
    assert.equal(moved.targetFormat, "claude-code")
    assert.equal(moved.targetPath, "/dest/p1.jsonl")
    assert.equal(moved.lines, 7)
    assert.deepEqual(moved.warnings, ["one warning"])
    const migrated = await backend.moveSession(
      "/src",
      "/dest-pi",
      { format: "pi", id: "p1", path: "/src/p1.jsonl" },
      "pi",
    )
    assert.equal(migrated.targetFormat, "pi")
  } finally {
    if (oldCache === undefined) delete process.env.JLD_TUI_CACHE
    else process.env.JLD_TUI_CACHE = oldCache
  }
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

import { clearVisibleCache, readVisibleTurns } from "../src/backend.ts"

test("readVisibleTurns for pi keeps only visible text and collapsed tool names, bounded and invalidation-safe", async () => {
  const dir = tempDir()
  const file = path.join(dir, "p.jsonl")
  writeLines(file, [
    { type: "session", id: "p1", cwd: "/work/demo", timestamp: 1 },
    { type: "session_info", name: "SECRET_TITLE_FIELD" },
    {
      type: "message",
      id: "m1",
      parentId: null,
      timestamp: 2,
      message: { role: "user", content: [{ type: "text", text: "Fix the queue" }, { type: "image", data: "SECRET_IMAGE_PAYLOAD" }] },
    },
    {
      type: "message",
      id: "m2",
      parentId: "m1",
      timestamp: 3,
      message: {
        role: "assistant",
        content: [
          { type: "thinking", thinking: "SECRET_THINKING" },
          { type: "text", text: "Running the repair." },
          { type: "toolCall", id: "c1", name: "bash", arguments: { command: "SECRET_ARGS" } },
        ],
      },
    },
    {
      type: "message",
      id: "m3",
      parentId: "m2",
      timestamp: 4,
      message: { role: "toolResult", toolName: "bash", isError: false, content: [{ type: "text", text: "SECRET_TOOL_RESULT" }] },
    },
    { type: "message", id: "m4", parentId: "m3", timestamp: 5, message: { role: "system", content: "SECRET_SYSTEM_PROMPT" } },
    { type: "message", id: "m5", parentId: "m4", timestamp: 6, message: { role: "assistant", content: "The queue is fixed." } },
  ])
  const before = fs.statSync(file)
  const read = await readVisibleTurns(file, "pi")
  assert.equal(read.supported, true)
  assert.equal(read.truncated, false)
  assert.deepEqual(
    read.turns.map((t) => [t.role, t.tool ?? t.text]),
    [
      ["user", "Fix the queue"],
      ["assistant", "Running the repair."],
      ["tool", "bash"],
      ["assistant", "The queue is fixed."],
    ],
  )
  assert.equal(read.messageCount, 3)
  const serialized = JSON.stringify(read)
  for (const sentinel of [
    "SECRET_TITLE_FIELD",
    "SECRET_IMAGE_PAYLOAD",
    "SECRET_THINKING",
    "SECRET_ARGS",
    "SECRET_TOOL_RESULT",
    "SECRET_SYSTEM_PROMPT",
  ]) {
    assert.ok(!serialized.includes(sentinel), `${sentinel} leaked`)
  }

  // Appending a visible record invalidates the bounded cache on the next read.
  fs.appendFileSync(
    file,
    JSON.stringify({ type: "message", id: "m6", parentId: "m5", timestamp: 7, message: { role: "user", content: "Thanks, ship it." } }) + "\n",
  )
  const after = await readVisibleTurns(file, "pi")
  assert.match(after.turns.at(-1)?.text ?? "", /Thanks, ship it/)
  assert.notEqual(fs.statSync(file).size, before.size)
  clearVisibleCache(path.dirname(file))
})

test("readVisibleTurns for claude and codex omits hidden fields, wrappers and malformed lines", async () => {
  const dir = tempDir()
  const claude = path.join(dir, "c.jsonl")
  writeLines(claude, [
    { type: "summary", summary: "SECRET_SUMMARY" },
    { type: "user", isSidechain: true, uuid: "s1", message: { role: "user", content: "SECRET_SIDECHAIN" } },
    { type: "user", isMeta: true, uuid: "s2", message: { role: "user", content: "SECRET_META" } },
    {
      type: "user",
      uuid: "u1",
      parentUuid: null,
      cwd: "/work/demo",
      sessionId: "c1",
      timestamp: "2026-12-01T10:00:00Z",
      message: {
        role: "user",
        content: [
          { type: "text", text: "Please fix it. <system-reminder>SECRET_WRAPPER</system-reminder>" },
          { type: "image", source: { data: "SECRET_IMAGE" } },
        ],
      },
    },
    {
      type: "assistant",
      uuid: "a1",
      parentUuid: "u1",
      cwd: "/work/demo",
      sessionId: "c1",
      timestamp: "2026-12-01T10:00:05Z",
      message: {
        role: "assistant",
        content: [
          { type: "thinking", thinking: "SECRET_REASONING" },
          { type: "text", text: "Trying a fix." },
          { type: "tool_use", id: "t1", name: "Bash", input: { command: "SECRET_CLAUDE_ARGS" } },
        ],
      },
    },
    {
      type: "user",
      uuid: "u2",
      parentUuid: "a1",
      cwd: "/work/demo",
      sessionId: "c1",
      timestamp: "2026-12-01T10:00:09Z",
      message: {
        role: "user",
        content: [{ type: "tool_result", tool_use_id: "t1", content: "SECRET_CLAUDE_RESULT", is_error: false }],
      },
    },
    { type: "system", uuid: "sys", message: { role: "system", content: "SECRET_SYSTEM" } },
    {
      type: "assistant",
      uuid: "a2",
      parentUuid: "u2",
      cwd: "/work/demo",
      sessionId: "c1",
      timestamp: "2026-12-01T10:00:12Z",
      message: { role: "assistant", content: [{ type: "text", text: "Fixed." }] },
    },
  ])
  const claudeRead = await readVisibleTurns(claude, "claude-code")
  assert.equal(claudeRead.supported, true)
  assert.deepEqual(
    claudeRead.turns.map((t) => [t.role, t.tool ?? t.text]),
    [
      ["user", "Please fix it."],
      ["assistant", "Trying a fix."],
      ["tool", "Bash"],
      ["assistant", "Fixed."],
    ],
  )
  const claudeJson = JSON.stringify(claudeRead)
  for (const secret of [
    "SECRET_SUMMARY",
    "SECRET_SIDECHAIN",
    "SECRET_META",
    "SECRET_WRAPPER",
    "SECRET_IMAGE",
    "SECRET_REASONING",
    "SECRET_CLAUDE_ARGS",
    "SECRET_CLAUDE_RESULT",
    "SECRET_SYSTEM",
  ]) {
    assert.ok(!claudeJson.includes(secret), `${secret} leaked from claude reader`)
  }

  const codex = path.join(dir, "x.jsonl")
  fs.mkdirSync(dir, { recursive: true })
  fs.writeFileSync(
    codex,
    [
      JSON.stringify({ type: "session_meta", payload: { id: "x1", cwd: "/work/demo" } }),
      "{malformed json",
      JSON.stringify({
        type: "response_item",
        payload: { type: "message", role: "developer", content: [{ type: "input_text", text: "SECRET_DEVELOPER" }] },
      }),
      JSON.stringify({
        type: "response_item",
        payload: {
          type: "message",
          role: "user",
          content: [
            { type: "input_text", text: "Check the migration." },
            { type: "input_image", image_url: "SECRET_CODEX_IMAGE" },
          ],
        },
      }),
      JSON.stringify({
        type: "response_item",
        payload: { type: "reasoning", summary: [{ type: "summary_text", text: "SECRET_CODEX_REASONING" }] },
      }),
      JSON.stringify({
        type: "response_item",
        payload: { type: "function_call", name: "shell", arguments: JSON.stringify({ cmd: "SECRET_CODEX_ARGS" }) },
      }),
      JSON.stringify({
        type: "response_item",
        payload: { type: "function_call_output", output: "SECRET_CODEX_RESULT" },
      }),
      JSON.stringify({
        type: "response_item",
        payload: { type: "message", role: "assistant", content: [{ type: "output_text", text: "Migration checked." }] },
      }),
    ].join("\n") + "\n",
  )
  const codexRead = await readVisibleTurns(codex, "codex")
  assert.equal(codexRead.supported, true)
  assert.equal(codexRead.malformed, 1)
  assert.deepEqual(
    codexRead.turns.map((t) => [t.role, t.tool ?? t.text]),
    [
      ["user", "Check the migration."],
      ["tool", "shell"],
      ["assistant", "Migration checked."],
    ],
  )
  const codexJson = JSON.stringify(codexRead)
  for (const secret of [
    "SECRET_DEVELOPER",
    "SECRET_CODEX_IMAGE",
    "SECRET_CODEX_REASONING",
    "SECRET_CODEX_ARGS",
    "SECRET_CODEX_RESULT",
  ]) {
    assert.ok(!codexJson.includes(secret), `${secret} leaked from codex reader`)
  }

  // Unsupported / missing files give clear fallbacks.
  const odd = path.join(dir, "odd.jsonl")
  fs.writeFileSync(odd, "{}\n")
  const oddRead = await readVisibleTurns(odd, "weird-format")
  assert.equal(oddRead.supported, false)
  assert.match(oddRead.reason ?? "", /Ctrl\+O/)
  await assert.rejects(() => readVisibleTurns(path.join(dir, "nope.jsonl"), "pi"), /unavailable|moved/)
})

test("sessionPreview merges collapsed tool names and omits tool result payloads", () => {
  const dir = tempDir()
  const file = path.join(dir, "p.jsonl")
  writeLines(file, [
    { type: "session", id: "p", cwd: "/work/demo", timestamp: 1 },
    { type: "message", id: "m1", parentId: null, timestamp: 2, message: { role: "assistant", content: [{ type: "text", text: "Running now." }, { type: "toolCall", id: "c1", name: "bash", arguments: { command: "SECRET" } }] } },
    { type: "message", id: "m2", parentId: "m1", timestamp: 3, message: { role: "toolResult", toolName: "bash", isError: false, content: "SECRET_RESULT" } },
  ])
  clearVisibleCache()
  const preview = sessionPreview(session("pi", file, "p"), 10)
  assert.match(preview[0] ?? "", /Assistant: Running now\. \[tool bash\]/)
  assert.ok(!preview.join("\n").includes("SECRET"))
})

test("N4 · readVisibleTurns reaches matches beyond 4000 turns and 8 MiB with bounded windows and cancellation", async () => {
  const dir = tempDir()
  const longFile = path.join(dir, "long.jsonl")
  const lines: unknown[] = [{ type: "session", id: "long", cwd: "/work/demo", timestamp: 1 }]
  for (let i = 0; i < 4205; i++) {
    const text =
      i === 100
        ? "early_marker alpha context"
        : i === 4100
          ? "far_marker needle evidence in the late conversation"
          : `turn ${i} background chatter`
    lines.push({
      type: "message",
      id: `m${i}`,
      parentId: i === 0 ? null : `m${i - 1}`,
      timestamp: i + 2,
      message: { role: i % 2 === 0 ? "user" : "assistant", content: text, timestamp: i + 2 },
    })
  }
  writeLines(longFile, lines)
  const longRead = await readVisibleTurns(longFile, "pi", { query: "far_marker" })
  assert.equal(longRead.coverage, "partial")
  assert.equal(longRead.truncated, true)
  assert.equal(longRead.totalTurns, 4205)
  assert.equal(longRead.messageCount, 4205, "message count is the full streamed total, not the retained window")
  assert.equal(longRead.totalMatches, 1)
  assert.match(JSON.stringify(longRead.turns), /far_marker needle evidence/)
  assert.match(JSON.stringify(longRead.turns), /turn 4099|turn 4098/)
  assert.match(JSON.stringify(longRead.turns), /turn 4101|turn 4102/)
  assert.ok(longRead.turns.length < 50, `retained ${longRead.turns.length} turns`)
  // A different query rescans the large file instead of reusing the old match window.
  const earlyRead = await readVisibleTurns(longFile, "pi", { query: "early_marker" })
  assert.match(JSON.stringify(earlyRead.turns), /early_marker alpha context/)
  assert.equal(earlyRead.coverage, "partial")
  assert.equal(earlyRead.totalTurns, 4205)
  assert.equal(earlyRead.totalMatches, 1)

  // After byte 8 MiB: many medium turns whose total payload exceeds the old byte cap.
  const bigFile = path.join(dir, "big.jsonl")
  const bigLines: unknown[] = [{ type: "session", id: "big", cwd: "/work/demo", timestamp: 1 }]
  const pad = "padding text ".repeat(1300) // ~16 KiB per turn
  for (let i = 0; i < 600; i++) {
    const text = i === 599 ? `${pad} after_8mb_needle unique` : `${pad} turn ${i}`
    bigLines.push({
      type: "message",
      id: `b${i}`,
      parentId: i === 0 ? null : `b${i - 1}`,
      timestamp: i + 2,
      message: { role: i % 2 === 0 ? "user" : "assistant", content: text, timestamp: i + 2 },
    })
  }
  writeLines(bigFile, bigLines)
  assert.ok(fs.statSync(bigFile).size > 8 * 1024 * 1024)
  const bigRead = await readVisibleTurns(bigFile, "pi", { query: "after_8mb_needle" })
  assert.equal(bigRead.coverage, "partial")
  assert.equal(bigRead.totalTurns, 600)
  assert.equal(bigRead.totalMatches, 1)
  assert.match(JSON.stringify(bigRead.turns), /after_8mb_needle unique/)
  assert.match(JSON.stringify(bigRead.turns), /turn 598/)

  // Cancellation stops between chunks and does not poison the cache.
  let polls = 0
  await assert.rejects(
    () =>
      readVisibleTurns(bigFile, "pi", {
        query: "after_8mb_needle",
        shouldCancel: () => ++polls > 1,
      }),
    /cancelled/,
  )
  const afterCancel = await readVisibleTurns(bigFile, "pi", { query: "after_8mb_needle" })
  assert.equal(afterCancel.totalTurns, 600)
  assert.match(JSON.stringify(afterCancel.turns), /after_8mb_needle/)
})

test("N5 · old cached catalogs fall back cleanly and new catalogs retain last_activity_at", async () => {
  const dir = tempDir()
  const cache = path.join(dir, "catalog.json")
  fs.writeFileSync(
    cache,
    JSON.stringify({
      version: 1,
      sources: {
        "/src": {
          cachedAt: 1,
          sessions: [
            {
              format: "pi",
              id: "old-cached",
              title: "Old cached session",
              path: "/src/old.jsonl",
              updated_at: "2026-12-10T10:00:00.000Z",
              search_text: "old cached session",
            },
          ],
        },
      },
    }),
  )
  const marker = path.join(dir, "calls.txt")
  const fake = path.join(dir, "fake-jld.mjs")
  fs.writeFileSync(
    fake,
    `#!/usr/bin/env node
import fs from "node:fs"
fs.appendFileSync(${JSON.stringify(marker)}, "list;")
console.log(JSON.stringify([{
  format: "pi", id: "fresh", title: "Fresh session", path: "/src/fresh.jsonl",
  updated_at: "2026-12-16T10:00:00.000Z",
  last_activity_at: "2026-12-03T09:00:00.000Z",
  search_text: "fresh session"
}]))
`,
    { mode: 0o755 },
  )
  const backend = new JldBackend(fake, cache)
  const warm = await backend.listSessions("/src", "old cached")
  assert.equal(warm[0]?.id, "old-cached")
  assert.equal(warm[0]?.updated_at, "2026-12-10T10:00:00.000Z")
  let refreshed: SessionInfo[] = []
  for (let i = 0; i < 200; i++) {
    refreshed = await backend.listSessions("/src", "")
    if (refreshed[0]?.id === "fresh") break
    await new Promise((resolve) => setTimeout(resolve, 10))
  }
  assert.equal(refreshed[0]?.id, "fresh")
  assert.equal(refreshed[0]?.last_activity_at, "2026-12-03T09:00:00.000Z")
  assert.match(fs.readFileSync(cache, "utf8"), /"last_activity_at":"2026-12-03T09:00:00.000Z"/)
})

test("N6 · real JldBackend background rejection retains cause, keeps cache usable and clears on recovery/removal", async () => {
  const dir = tempDir()
  const cache = path.join(dir, "catalog.json")
  fs.writeFileSync(
    cache,
    JSON.stringify({
      version: 1,
      sources: {
        "/warm/a": {
          cachedAt: 1,
          sessions: [
            {
              format: "pi",
              id: "a-old",
              title: "A cached",
              path: "/warm/a/missing.jsonl",
              updated_at: "2026-12-15T10:00:00.000Z",
              search_text: "a cached",
            },
          ],
        },
        "/warm/b": {
          cachedAt: 1,
          sessions: [
            {
              format: "pi",
              id: "b-old",
              title: "B cached",
              path: "/warm/b/missing.jsonl",
              updated_at: "2026-12-15T10:00:00.000Z",
              search_text: "b cached",
            },
          ],
        },
      },
    }),
  )
  const flag = path.join(dir, "recovered")
  const fake = path.join(dir, "fake-jld.mjs")
  fs.writeFileSync(
    fake,
    `#!/usr/bin/env node
import fs from "node:fs"
const args = process.argv.slice(2)
const src = args[args.indexOf("--source") + 1]
if (src === "/warm/a" && !fs.existsSync(${JSON.stringify(flag)})) {
  console.error("jld: error: source unavailable")
  process.exit(2)
}
const id = src === "/warm/a" ? "a-new" : "b-new"
console.log(JSON.stringify([{
  format: "pi", id, title: "New " + id, path: src + "/new.jsonl",
  updated_at: "2026-12-16T10:00:00.000Z",
  last_activity_at: "2026-12-10T09:00:00.000Z",
  search_text: "new " + id
}]))
`,
    { mode: 0o755 },
  )
  const backend = new JldBackend(fake, cache)
  const warm = await backend.listSessions("/warm/a", "cached")
  assert.equal(warm[0]?.id, "a-old", "warm cache is immediately usable")
  let errorA = ""
  for (let i = 0; i < 200; i++) {
    errorA = backend.refreshErrors()["/warm/a"] ?? ""
    if (errorA && !backend.refreshing("/warm/a")) break
    await new Promise((resolve) => setTimeout(resolve, 10))
  }
  assert.match(errorA, /source unavailable/)
  const stillUsable = await backend.listSessions("/warm/a", "cached")
  assert.equal(stillUsable[0]?.id, "a-old")
  assert.equal((await backend.listSessions("/warm/b", "b cached"))[0]?.id, "b-old")

  // Recovery through reload clears the retained error and updates cached data.
  fs.writeFileSync(flag, "ok\n")
  await backend.reload("/warm/a")
  assert.equal(backend.refreshErrors()["/warm/a"], undefined)
  const recovered = await backend.listSessions("/warm/a", "")
  assert.equal(recovered[0]?.id, "a-new")
  assert.equal(recovered[0]?.last_activity_at, "2026-12-10T09:00:00.000Z")

  // Removal clears any retained error for the source.
  fs.unlinkSync(flag)
  const second = new JldBackend(fake, cache)
  await second.listSessions("/warm/a", "")
  for (let i = 0; i < 200; i++) {
    if (second.refreshErrors()["/warm/a"]) break
    await new Promise((resolve) => setTimeout(resolve, 10))
  }
  assert.match(second.refreshErrors()["/warm/a"] ?? "", /source unavailable/)
  second.invalidateSource("/warm/a")
  assert.equal(second.refreshErrors()["/warm/a"], undefined)
})

test("N4b · distributed clause evidence and large valid JSONL records are preserved", async () => {
  const dir = tempDir()
  // 4,010 turns; two terms only appear in separate adjacent turns near the middle.
  const splitFile = path.join(dir, "split.jsonl")
  const fd = fs.openSync(splitFile, "w")
  fs.writeSync(fd, JSON.stringify({ type: "session", id: "split", cwd: "/work/demo", timestamp: 1, version: 3 }) + "\n")
  for (let i = 0; i < 4010; i++) {
    const text = i === 2200 ? "strontium" : i === 2201 ? "palladium" : "blah"
    fs.writeSync(
      fd,
      JSON.stringify({
        type: "message",
        id: `s${i}`,
        parentId: i === 0 ? null : `s${i - 1}`,
        timestamp: i + 2,
        message: { role: "user", content: [{ type: "text", text }], timestamp: i + 2 },
      }) + "\n",
    )
  }
  fs.closeSync(fd)
  const splitRead = await readVisibleTurns(splitFile, "pi", { query: "strontium palladium" })
  assert.equal(splitRead.coverage, "partial")
  assert.equal(splitRead.totalTurns, 4010)
  assert.equal(splitRead.malformed, 0)
  assert.equal(splitRead.totalMatches, 2)
  const splitJson = JSON.stringify(splitRead.turns)
  assert.match(splitJson, /strontium/)
  assert.match(splitJson, /palladium/)
  assert.ok(splitRead.turns.length < 100)
  // A frequent first term cannot exhaust the window budget before the rare second term.
  const frequentRead = await readVisibleTurns(splitFile, "pi", { query: "blah palladium" })
  assert.match(JSON.stringify(frequentRead.turns), /palladium/)
  assert.equal(frequentRead.malformed, 0)

  // A valid JSONL record larger than 1 MiB must parse as one record, not malformed fragments.
  const largeFile = path.join(dir, "large-line.jsonl")
  const largeText = "abc ".repeat(350000) + "needle"
  writeLines(largeFile, [
    { type: "session", id: "large", cwd: "/work/demo", timestamp: 1, version: 3 },
    { type: "message", id: "l0", parentId: null, timestamp: 2, message: { role: "user", content: [{ type: "text", text: "hello" }], timestamp: 2 } },
    { type: "message", id: "l1", parentId: "l0", timestamp: 3, message: { role: "user", content: [{ type: "text", text: largeText }], timestamp: 3 } },
    { type: "message", id: "l2", parentId: "l1", timestamp: 4, message: { role: "user", content: [{ type: "text", text: "done" }], timestamp: 4 } },
  ])
  const largeRead = await readVisibleTurns(largeFile, "pi", { query: "needle" })
  assert.equal(largeRead.malformed, 0)
  assert.equal(largeRead.oversized, 0)
  assert.equal(largeRead.coverage, "complete")
  assert.equal(largeRead.totalTurns, 3)
  assert.equal(largeRead.messageCount, 3)
  assert.match(JSON.stringify(largeRead.turns), /needle/)
  assert.match(JSON.stringify(largeRead.turns), /hello/)
  assert.match(JSON.stringify(largeRead.turns), /done/)

  // A record beyond the documented per-line limit is skipped once to the next newline as
  // unsupported size (not malformed) and marks coverage partial.
  const hugeFile = path.join(dir, "huge-line.jsonl")
  const fd2 = fs.openSync(hugeFile, "w")
  fs.writeSync(fd2, JSON.stringify({ type: "session", id: "huge", cwd: "/work/demo", timestamp: 1, version: 3 }) + "\n")
  fs.writeSync(fd2, JSON.stringify({ type: "message", id: "h0", parentId: null, timestamp: 2, message: { role: "user", content: [{ type: "text", text: "before" }] } }) + "\n")
  fs.writeSync(fd2, JSON.stringify({ type: "message", id: "h1", parentId: "h0", timestamp: 3, message: { role: "user", content: [{ type: "text", text: "x".repeat(5 * 1024 * 1024) }] } }) + "\n")
  fs.writeSync(fd2, JSON.stringify({ type: "message", id: "h2", parentId: "h1", timestamp: 4, message: { role: "user", content: [{ type: "text", text: "after" }] } }) + "\n")
  fs.closeSync(fd2)
  const hugeRead = await readVisibleTurns(hugeFile, "pi", { query: "after" })
  assert.equal(hugeRead.malformed, 0)
  assert.equal(hugeRead.oversized, 1)
  assert.equal(hugeRead.coverage, "partial")
  assert.equal(hugeRead.totalTurns, 2)
  assert.match(JSON.stringify(hugeRead.turns), /after/)
})
