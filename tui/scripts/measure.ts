#!/usr/bin/env node
// Measure input-to-render and selection-to-cached-preview on a synthetic 1,000-session warm catalog.
// Run from tui/: node scripts/measure.ts
import { createTestApp } from "tui"
import type { Backend, MoveResult, RenameResult, SessionInfo, SessionRead } from "../src/backend.ts"
import { filterSessionList } from "../src/query.ts"
import { buildTui } from "../src/ui.ts"

const COUNT = 1000
const NOW = new Date(2026, 11, 16, 10, 0, 0).getTime()
const sources = [
  { name: "pi", path: "/warm/pi" },
  { name: "claude", path: "/warm/claude" },
]
const sessions: SessionInfo[] = []
const reads = new Map<string, SessionRead>()
for (let i = 0; i < COUNT; i++) {
  const source = i % 2 === 0 ? sources[0]! : sources[1]!
  const id = `s${String(i).padStart(4, "0")}`
  const path = `${source.path}/${id}.jsonl`
  const topic = `topic${i % 40}`
  const title = `Session ${i} ${topic} migration notes`
  const turns = [
    { id: `${id}-u1`, role: "user" as const, speaker: "You", text: `Investigate ${topic} migration and cache behavior in session ${i}.` },
    { id: `${id}-a1`, role: "assistant" as const, speaker: "Assistant", text: `Checked ${topic} migration; recorded findings for session ${i}.` },
  ]
  sessions.push({
    format: source.name === "pi" ? "pi" : "claude-code",
    id,
    title,
    cwd: `/work/project${i % 25}`,
    path,
    updated_at: new Date(NOW - i * 60_000).toISOString(),
    source: source.name,
    sourcePath: source.path,
    search_text: `${title.toLowerCase()} | ${turns.map((t) => t.text.toLowerCase()).join(" | ")}`,
  })
  reads.set(path, { supported: true, turns, messageCount: 2 })
}

class WarmBackend implements Backend {
  async listSessions(source: string, query: string): Promise<SessionInfo[]> {
    return filterSessionList(sessions.filter((s) => s.sourcePath === source), query)
  }
  async allSessions(source: string): Promise<SessionInfo[]> {
    return sessions.filter((s) => s.sourcePath === source)
  }
  async readSession(session: SessionInfo): Promise<SessionRead> {
    return reads.get(session.path) ?? { supported: true, turns: [], messageCount: 0 }
  }
  async moveSession(): Promise<MoveResult> {
    throw new Error("not used")
  }
  async renameSession(session: SessionInfo, title: string): Promise<RenameResult> {
    return { path: session.path, title, format: session.format }
  }
}

const controller = buildTui({
  sources,
  dest: "/tmp/out",
  backend: new WarmBackend(),
  now: () => NOW,
  onQuit: () => {},
  onSave: () => {},
  validateDirectory: () => null,
})
const app = createTestApp({ ...controller.options, columns: 130, rows: 32 })
controller.setFocus((id) => {
  app.focus(id)
})
controller.onChange(() => app.settle())

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms))
async function waitFor(predicate: () => boolean, timeoutMs = 2000): Promise<void> {
  const started = performance.now()
  while (!predicate()) {
    if (performance.now() - started > timeoutMs) throw new Error("timeout waiting for UI state")
    await sleep(0)
  }
  app.settle()
}

function pct(values: number[], p: number): number {
  const sorted = [...values].sort((a, b) => a - b)
  return sorted[Math.min(sorted.length - 1, Math.floor(p * (sorted.length - 1)))] ?? 0
}

await controller.refresh()
app.settle()
await waitFor(() => !controller.state.loading && controller.state.sessions.length === COUNT)
// Warm the first two selected sessions' reader cache.
await waitFor(() => !controller.state.turnsLoading && controller.state.turnsPath === controller.state.selectedPath)
const first = controller.state.selectedPath
app.press("down")
await waitFor(() => !controller.state.turnsLoading && controller.state.turnsPath !== first)
const second = controller.state.selectedPath
app.press("up")
await waitFor(() => !controller.state.turnsLoading && controller.state.turnsPath === first)

const inputTimes: number[] = []
for (let i = 0; i < 30; i++) {
  const query = `topic${i % 40}`
  const t0 = performance.now()
  app.type(query)
  await waitFor(
    () =>
      controller.state.query === query &&
      !controller.state.loading &&
      controller.state.sessions.length > 0 &&
      controller.state.sessions.length < COUNT &&
      controller.state.sessions.every((s) => (s.search_text ?? "").includes(query)),
  )
  inputTimes.push(performance.now() - t0)
  app.press("escape")
  await waitFor(
    () =>
      controller.state.query === "" &&
      !controller.state.loading &&
      controller.state.sessions.length === COUNT,
  )
}

const basePath = controller.state.selectedPath
app.press("down")
await waitFor(() => !controller.state.turnsLoading && controller.state.turnsPath === controller.state.selectedPath && controller.state.selectedPath !== basePath)
const otherPath = controller.state.selectedPath
app.press("up")
await waitFor(() => !controller.state.turnsLoading && controller.state.turnsPath === basePath)
const previewTimes: number[] = []
for (let i = 0; i < 30; i++) {
  const target = i % 2 === 0 ? otherPath : basePath
  const t0 = performance.now()
  app.press(i % 2 === 0 ? "down" : "up")
  await waitFor(() => controller.state.selectedPath === target && controller.state.turnsPath === target && !controller.state.turnsLoading)
  previewTimes.push(performance.now() - t0)
}

console.log(
  JSON.stringify(
    {
      sessions: COUNT,
      trials: inputTimes.length,
      debounce_ms: 30,
      input_to_render_ms: {
        median: Number(pct(inputTimes, 0.5).toFixed(2)),
        p95: Number(pct(inputTimes, 0.95).toFixed(2)),
      },
      selection_to_cached_preview_ms: {
        median: Number(pct(previewTimes, 0.5).toFixed(2)),
        p95: Number(pct(previewTimes, 0.95).toFixed(2)),
      },
    },
    null,
    2,
  ),
)
