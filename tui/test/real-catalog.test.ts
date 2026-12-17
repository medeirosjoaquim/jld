import assert from "node:assert/strict"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import test from "node:test"
import { createTestApp } from "tui"
import { findJldBinary, JldBackend, readVisibleTurns, type SessionInfo } from "../src/backend.ts"
import { buildTui } from "../src/ui.ts"

function tempDir(prefix = "jld-tui-real-"): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix))
}

function writeJsonl(file: string, values: unknown[]) {
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, values.map((value) => JSON.stringify(value)).join("\n") + "\n")
}

function piSession(file: string, id: string, cwd: string, times: string[], texts: string[]) {
  const lines: unknown[] = [
    { type: "session", id, cwd, timestamp: times[0], version: 3 },
  ]
  times.forEach((timestamp, i) => {
    lines.push({
      type: "message",
      id: `${id}m${i}`,
      parentId: i === 0 ? null : `${id}m${i - 1}`,
      timestamp,
      message: {
        role: i % 2 === 0 ? "user" : "assistant",
        content: texts[i] ?? `message ${i}`,
        timestamp,
      },
    })
  })
  writeJsonl(file, lines)
}

function claudeSession(file: string, id: string, cwd: string, times: string[], texts: string[]) {
  const lines: unknown[] = [{ type: "ai-title", aiTitle: texts[0] ?? id, sessionId: id }]
  times.forEach((timestamp, i) => {
    lines.push({
      type: i % 2 === 0 ? "user" : "assistant",
      uuid: `${id}u${i}`,
      parentUuid: i === 0 ? null : `${id}u${i - 1}`,
      sessionId: id,
      cwd,
      timestamp,
      message: {
        role: i % 2 === 0 ? "user" : "assistant",
        content: i % 2 === 0 ? texts[i] ?? `message ${i}` : [{ type: "text", text: texts[i] ?? `message ${i}` }],
      },
    })
  })
  writeJsonl(file, lines)
}

function setMtime(file: string, when: Date) {
  fs.utimesSync(file, when, when)
}

let jld = process.env.JLD_BIN ?? ""
if (!jld) {
  const debug = path.resolve(import.meta.dirname, "..", "..", "target/debug/jld")
  if (fs.existsSync(debug)) jld = debug
}
if (!jld) {
  try {
    jld = findJldBinary()
  } catch {
    jld = ""
  }
}

test("N · real Rust catalog integration: cwd Here filter, changed-query selection, recorded dates and copied transcripts", { skip: !jld }, async () => {
  const root = tempDir()
  const piDir = path.join(root, "sources", "pi")
  const claudeDir = path.join(root, "sources", "claude")
  const shop = path.join(root, "work", "shop")
  const otherShop = path.join(root, "other", "shop")
  const mtime = new Date(2026, 11, 16, 9, 0)
  const oldTimes = ["2026-12-03T09:00:00.000Z", "2026-12-03T09:37:00.000Z"]
  const newTimes = ["2026-12-10T09:30:00.000Z", "2026-12-10T09:36:00.000Z"]

  const piShop = path.join(piDir, "shop", "old.jsonl")
  piSession(piShop, "pi-shop-old", shop, oldTimes, [
    "Old migration lock question from December 3",
    "Migration lock fixed on December 3",
  ])
  const piOther = path.join(piDir, "other", "other.jsonl")
  piSession(piOther, "pi-other-new", otherShop, newTimes, [
    "Other shop migration lock question",
    "Other shop migration lock answer",
  ])
  const piMissing = path.join(piDir, "missing", "missing.jsonl")
  writeJsonl(piMissing, [
    { type: "session", id: "pi-missing", timestamp: newTimes[0], version: 3 },
    {
      type: "message",
      id: "m0",
      parentId: null,
      timestamp: newTimes[0],
      message: { role: "user", content: "Missing directory migration lock", timestamp: newTimes[0] },
    },
  ])
  const copied = path.join(piDir, "shop", "copied-old.jsonl")
  piSession(copied, "pi-copied-old", shop, oldTimes, [
    "Copied old migration transcript",
    "Copied old migration conclusion",
  ])
  const claudeShop = path.join(claudeDir, "shop", "shop.jsonl")
  claudeSession(claudeShop, "claude-shop", shop, newTimes, [
    "Claude shop migration lock question",
    "Claude shop migration lock answer",
  ])
  const claudeOther = path.join(claudeDir, "other", "other.jsonl")
  claudeSession(claudeOther, "claude-other", otherShop, newTimes, [
    "Claude other shop migration lock question",
    "Claude other shop migration lock answer",
  ])
  // Identical file modification times; only recorded conversation activity differs.
  for (const file of [piShop, piOther, piMissing, copied, claudeShop, claudeOther]) {
    setMtime(file, mtime)
  }

  const cache = path.join(root, "catalog.json")
  const backend = new JldBackend(jld, cache)
  const listed = await backend.listSessions(piDir, "")
  const oldInfo = listed.find((item) => item.id === "pi-shop-old")
  assert.ok(oldInfo, "real catalog listed pi session")
  assert.match(oldInfo?.last_activity_at ?? "", /^2026-12-03T09:37:00/)
  assert.match(oldInfo?.updated_at ?? "", /^2026-12-16T09:00:00/)
  const copiedInfo = listed.find((item) => item.id === "pi-copied-old")
  assert.match(copiedInfo?.last_activity_at ?? "", /^2026-12-03T09:37:00/)
  const missingInfo = listed.find((item) => item.id === "pi-missing")
  assert.equal(missingInfo?.cwd ?? null, null)

  const controller = buildTui({
    sources: [
      { name: "pi", path: piDir },
      { name: "claude", path: claudeDir },
    ],
    backend,
    debounceMs: 0,
    startupCwd: shop,
    now: () => new Date(2026, 11, 16, 10, 0, 0).getTime(),
    onQuit: () => {},
    onSave: () => {},
    validateDirectory: () => null,
  })
  const app = createTestApp({ ...controller.options, columns: 100, rows: 30 })
  controller.setFocus((id) => app.focus(id))
  await controller.refresh()
  app.settle()
  await new Promise((resolve) => setTimeout(resolve, 20))
  app.settle()
  let screen = app.screen().join("\n")
  assert.match(screen, /Dec 10/)
  assert.match(screen, /Dec 3/)
  assert.ok(screen.indexOf("Dec 10") < screen.indexOf("Dec 3"), "newest recorded date groups first")
  const todayStart = screen.indexOf("Today")
  const dec10Start = screen.indexOf("Dec 10")
  if (todayStart >= 0 && dec10Start > todayStart) {
    assert.ok(!screen.slice(todayStart, dec10Start).includes("Copied old migration transcript"))
  }
  assert.ok(!screen.includes("Copied old migration transcript") || screen.indexOf("Copied old migration transcript") > screen.indexOf("Dec 3"))

  // Here filters by session cwd across pi and Claude, excluding other/shop and missing cwd.
  app.press("tab")
  await new Promise((resolve) => setTimeout(resolve, 20))
  app.settle()
  screen = app.screen().join("\n")
  assert.match(screen, /Here/)
  assert.match(screen, /Old migration lock question/)
  assert.match(screen, /Claude shop migration lock question/)
  assert.match(screen, /Copied old migration transcript/)
  assert.doesNotMatch(screen, /Other shop migration lock question/)
  assert.doesNotMatch(screen, /Claude other shop migration lock question/)
  assert.doesNotMatch(screen, /Missing directory migration lock/)
  app.press("tab")
  await new Promise((resolve) => setTimeout(resolve, 20))
  app.settle()

  // Select a lower-ranked row, then type a changed query: row one of the new results wins.
  app.press("down")
  await new Promise((resolve) => setTimeout(resolve, 20))
  app.settle()
  const beforeQuerySelection = controller.state.selectedPath
  app.type("migration lock")
  await new Promise((resolve) => setTimeout(resolve, 60))
  app.settle()
  assert.equal(controller.state.query, "migration lock")
  assert.equal(controller.state.selectedPath, controller.state.sessions[0]?.path)
  const firstId = controller.selected()?.id
  app.press("enter")
  await new Promise((resolve) => setTimeout(resolve, 20))
  app.settle()
  assert.equal(controller.state.inspectOpen, true)
  assert.match(app.screen().join("\n"), /Inspect ·/)
  assert.ok(beforeQuerySelection.length > 0)
  assert.ok(firstId)
})

test("N6 · real JldBackend and real jld CLI background rejection keeps cache and recovers", { skip: !jld }, async () => {
  const root = tempDir()
  const source = path.join(root, "pi")
  const session = path.join(source, "s1.jsonl")
  piSession(session, "s1", "/work/shop", ["2026-12-10T09:00:00.000Z"], ["Hello real catalog"])
  const cache = path.join(root, "catalog.json")
  const first = new JldBackend(jld, cache)
  const initial = await first.listSessions(source, "")
  assert.equal(initial.length, 1)

  const second = new JldBackend(jld, cache)
  // Rename the source away so a warm disk-cache hit triggers a real jld failure.
  const moved = `${source}-moved`
  fs.renameSync(source, moved)
  const cached = await second.listSessions(source, "")
  assert.equal(cached.length, 1)
  let error = ""
  for (let i = 0; i < 200; i++) {
    error = second.refreshErrors()[source] ?? ""
    if (error && !second.refreshing(source)) break
    await new Promise((resolve) => setTimeout(resolve, 10))
  }
  assert.match(error, /not a directory|unavailable/)
  assert.equal((await second.listSessions(source, "")).length, 1, "cached results stay usable")

  fs.renameSync(moved, source)
  await second.reload(source)
  assert.equal(second.refreshErrors()[source], undefined)
  const recovered = await second.listSessions(source, "")
  assert.equal(recovered.length, 1)
  assert.equal(recovered[0]?.id, "s1")
})

function piBlockSession(file: string, id: string, cwd: string, texts: string[], startMs: number) {
  const lines: unknown[] = [{ type: "session", id, cwd, timestamp: startMs, version: 3 }]
  texts.forEach((text, i) => {
    lines.push({
      type: "message",
      id: `${id}m${i}`,
      parentId: i === 0 ? null : `${id}m${i - 1}`,
      timestamp: startMs + i,
      message: { role: "user", content: [{ type: "text", text }], timestamp: startMs + i },
    })
  })
  writeJsonl(file, lines)
}

test("N4b real catalog · distributed terms, large valid records, navigation and coverage at 80x24 and 130x32", { skip: !jld }, async () => {
  const root = tempDir("jld-tui-n4b-")
  const piDir = path.join(root, "pi")
  const splitFile = path.join(piDir, "split", "split.jsonl")
  const splitTexts: string[] = []
  for (let i = 0; i < 4010; i++) {
    splitTexts.push(i === 2200 ? "strontium" : i === 2201 ? "palladium" : "blah")
  }
  piBlockSession(splitFile, "split-session", "/work/shop", splitTexts, 1_700_000_000_000)
  const largeText = "abc ".repeat(350000) + "needle"
  const largeFile = path.join(piDir, "large", "large.jsonl")
  piBlockSession(largeFile, "large-session", "/work/shop", ["hello", largeText, "done"], 1_700_100_000_000)

  const cache = path.join(root, "catalog.json")
  const backend = new JldBackend(jld, cache)
  const listedSplit = await backend.listSessions(piDir, "strontium palladium")
  assert.equal(listedSplit.length, 1, "real catalog matches the distributed-terms session")
  assert.equal(listedSplit[0]?.id, "split-session")
  const listedLarge = await backend.listSessions(piDir, "needle")
  assert.equal(listedLarge.length, 1, "real catalog matches the large-record session")
  assert.equal(listedLarge[0]?.id, "large-session")

  const splitRead = await readVisibleTurns(splitFile, "pi", { query: "strontium palladium" })
  assert.equal(splitRead.malformed, 0)
  assert.equal(splitRead.totalTurns, 4010)
  assert.equal(splitRead.totalMatches, 2)
  assert.match(JSON.stringify(splitRead.turns), /strontium/)
  assert.match(JSON.stringify(splitRead.turns), /palladium/)
  const frequentRead = await readVisibleTurns(splitFile, "pi", { query: "blah palladium" })
  assert.match(JSON.stringify(frequentRead.turns), /palladium/)
  const largeRead = await readVisibleTurns(largeFile, "pi", { query: "needle" })
  assert.equal(largeRead.malformed, 0)
  assert.equal(largeRead.oversized, 0)
  assert.equal(largeRead.coverage, "complete")
  assert.equal(largeRead.totalTurns, 3)
  assert.match(JSON.stringify(largeRead.turns), /needle/)

  for (const size of [
    { columns: 80, rows: 24 },
    { columns: 130, rows: 32 },
  ]) {
    // Split-terms query: both evidence turns are reachable from Inspect and terms-span note shown.
    const splitController = buildTui({
      sources: [{ name: "pi", path: piDir }],
      backend,
      debounceMs: 0,
      now: () => new Date(2026, 11, 16, 10, 0, 0).getTime(),
      onQuit: () => {},
      onSave: () => {},
      validateDirectory: () => null,
    })
    const splitApp = createTestApp({ ...splitController.options, ...size })
    splitController.setFocus((id) => splitApp.focus(id))
    await splitController.refresh()
    splitApp.settle()
    await new Promise((resolve) => setTimeout(resolve, 20))
    splitApp.type("strontium palladium")
    for (let i = 0; i < 200; i++) {
      if (splitController.state.turnsTotal === 4010 && !splitController.state.turnsLoading) break
      await new Promise((resolve) => setTimeout(resolve, 10))
    }
    splitApp.settle()
    let splitScreen = splitApp.screen().join("\n")
    assert.match(splitScreen, /Partial/)
    assert.match(splitScreen, /4010/)
    assert.match(splitScreen, /Other query terms match in 1 other turn|no single message has every term/)
    splitApp.press("enter")
    await new Promise((resolve) => setTimeout(resolve, 20))
    splitApp.settle()
    let inspect = splitApp.screen().join("\n")
    assert.match(inspect, /Partial \d+ of 4010 turns/)
    assert.match(inspect, /Match 1 of 2/)
    assert.match(inspect, /strontium/)
    splitApp.press("n")
    await new Promise((resolve) => setTimeout(resolve, 20))
    splitApp.settle()
    inspect = splitApp.screen().join("\n")
    assert.match(inspect, /Match 2 of 2/)
    assert.match(inspect, /palladium/)

    // Large-valid-record query: complete coverage, zero malformed lines, matched excerpt visible.
    const largeController = buildTui({
      sources: [{ name: "pi", path: piDir }],
      backend,
      debounceMs: 0,
      now: () => new Date(2026, 11, 16, 10, 0, 0).getTime(),
      onQuit: () => {},
      onSave: () => {},
      validateDirectory: () => null,
    })
    const largeApp = createTestApp({ ...largeController.options, ...size })
    largeController.setFocus((id) => largeApp.focus(id))
    await largeController.refresh()
    largeApp.settle()
    await new Promise((resolve) => setTimeout(resolve, 20))
    largeApp.type("needle")
    for (let i = 0; i < 200; i++) {
      if (largeController.state.turnsTotal === 3 && !largeController.state.turnsLoading) break
      await new Promise((resolve) => setTimeout(resolve, 10))
    }
    largeApp.settle()
    let largeScreen = largeApp.screen().join("\n")
    assert.match(largeScreen, /needle/)
    assert.doesNotMatch(largeScreen, /Partial/)
    assert.doesNotMatch(largeScreen, /malformed line/)
    largeApp.press("enter")
    await new Promise((resolve) => setTimeout(resolve, 20))
    largeApp.settle()
    largeScreen = largeApp.screen().join("\n")
    assert.match(largeScreen, /needle/)
    assert.match(largeScreen, /hello/)
    assert.match(largeScreen, /done/)
  }
})
