import assert from "node:assert/strict"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import test from "node:test"
import { createTestApp, widthOf } from "tui"
import type { Backend, MoveResult, ReadOptions, RenameResult, SessionInfo, SessionRead } from "../src/backend.ts"
import { readVisibleTurns } from "../src/backend.ts"
import { defaultDestinationDir } from "../src/config.ts"
import type { Source } from "../src/config.ts"
import { analyzeTokens, filterSessionList } from "../src/query.ts"
import { buildTui } from "../src/ui.ts"

const FIXED_NOW = new Date(2026, 11, 16, 10, 0, 0).getTime()

function tempDir(prefix = "jld-tui-ui-"): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix))
}

function writeJsonl(file: string, values: unknown[]) {
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, values.map((value) => JSON.stringify(value)).join("\n") + "\n")
}

function isoAt(daysAgo: number, h: number, m: number): string {
  return new Date(2026, 11, 16 - daysAgo, h, m, 0).toISOString()
}

function localTimeAt(daysAgo: number, h: number, m: number): number {
  return new Date(2026, 11, 16 - daysAgo, h, m, 0).getTime()
}

interface TurnSpec {
  role: "user" | "assistant"
  text: string
  tool?: string
  thinking?: string
}

function piFile(
  dir: string,
  id: string,
  cwd: string,
  updatedAt: string,
  turns: TurnSpec[],
  opts: { title?: string | null; messageCount?: number; branch?: string | null } = {},
): SessionInfo {
  const file = path.join(dir, `${id}.jsonl`)
  const ts = Date.parse(updatedAt)
  const lines: unknown[] = [
    { type: "session", id, cwd, timestamp: ts, version: 3 },
  ]
  turns.forEach((turn, i) => {
    const blocks: unknown[] = []
    if (turn.thinking) blocks.push({ type: "thinking", thinking: turn.thinking })
    blocks.push({ type: "text", text: turn.text })
    if (turn.tool) {
      blocks.push({
        type: "toolCall",
        id: `call-${i}`,
        name: turn.tool,
        arguments: { command: "SECRET_ARGS_SENTINEL" },
      })
    }
    lines.push({
      type: "message",
      id: `${id}m${i}`,
      parentId: i === 0 ? null : `${id}m${i - 1}`,
      timestamp: ts + i,
      message: { role: turn.role, content: turn.role === "assistant" ? blocks : turn.text, timestamp: ts + i },
    })
    if (turn.tool) {
      lines.push({
        type: "message",
        id: `${id}m${i}-result`,
        parentId: `${id}m${i}`,
        timestamp: ts + i + 1,
        message: {
          role: "toolResult",
          toolCallId: `call-${i}`,
          toolName: turn.tool,
          isError: false,
          content: [{ type: "text", text: "SECRET_RESULT_SENTINEL" }],
          timestamp: ts + i + 1,
        },
      })
    }
  })
  writeJsonl(file, lines)
  const searchText = [
    opts.title ?? "",
    ...turns.map((turn) => turn.text),
    ...turns.map((turn) => turn.tool ?? ""),
    cwd,
    id,
  ]
    .map((value) => analyzeTokens(value).join(" "))
    .filter(Boolean)
    .join(" | ")
  return {
    format: "pi",
    id,
    title: opts.title ?? null,
    cwd,
    model: "glm-5",
    provider: "zai",
    path: file,
    updated_at: updatedAt,
    search_text: searchText,
    message_count: opts.messageCount,
    branch: opts.branch,
  }
}

function claudeFile(
  dir: string,
  id: string,
  cwd: string,
  updatedAt: string,
  turns: TurnSpec[],
  opts: { title?: string | null } = {},
): SessionInfo {
  const file = path.join(dir, `${id}.jsonl`)
  const ts = Date.parse(updatedAt)
  const lines: unknown[] = []
  if (opts.title) lines.push({ type: "ai-title", aiTitle: opts.title, sessionId: id })
  turns.forEach((turn, i) => {
    const blocks: unknown[] = []
    if (turn.thinking) blocks.push({ type: "thinking", thinking: turn.thinking })
    blocks.push({ type: "text", text: turn.text })
    if (turn.tool) {
      blocks.push({ type: "tool_use", id: `toolu_${i}`, name: turn.tool, input: { command: "SECRET_ARGS_SENTINEL" } })
    }
    lines.push({
      type: turn.role,
      uuid: `${id}u${i}`,
      parentUuid: i === 0 ? null : `${id}u${i - 1}`,
      sessionId: id,
      cwd,
      timestamp: new Date(ts + i).toISOString(),
      message: { role: turn.role, content: turn.role === "assistant" ? blocks : turn.text },
    })
    if (turn.tool) {
      lines.push({
        type: "user",
        uuid: `${id}u${i}-r`,
        parentUuid: `${id}u${i}`,
        sessionId: id,
        cwd,
        timestamp: new Date(ts + i + 1).toISOString(),
        message: {
          role: "user",
          content: [
            {
              type: "tool_result",
              tool_use_id: `toolu_${i}`,
              content: "SECRET_RESULT_SENTINEL",
              is_error: false,
            },
          ],
        },
      })
    }
  })
  writeJsonl(file, lines)
  const searchText = [opts.title ?? "", ...turns.map((turn) => turn.text), cwd, id]
    .map((value) => analyzeTokens(value).join(" "))
    .filter(Boolean)
    .join(" | ")
  return {
    format: "claude-code",
    id,
    title: opts.title ?? null,
    cwd,
    model: "claude-sonnet-4",
    path: file,
    updated_at: updatedAt,
    search_text: searchText,
  }
}

interface Fixture {
  root: string
  sources: Source[]
  backend: FakeBackend
  files: Record<string, string>
  originals: Map<string, string>
}

class FakeBackend implements Backend {
  bySource: Record<string, SessionInfo[]> = {}
  listCalls: Array<[string, string]> = []
  readCalls: string[] = []
  moved: Array<[string, string, string, string | undefined]> = []
  renamed: Array<[string, string]> = []
  reloaded: string[] = []
  invalidated: string[] = []
  failMove: string | null = null
  failSources = new Set<string>()
  refreshingValue = false
  refreshErrorValues: Record<string, string> = {}
  readDelays: Record<string, number> = {}
  readOverrides: Record<string, SessionRead> = {}
  private readSeq = new Map<string, number>()

  constructor(sources: Record<string, SessionInfo[]>) {
    for (const [key, value] of Object.entries(sources)) this.bySource[key] = value.map((s) => ({ ...s }))
  }

  async listSessions(source: string, query: string): Promise<SessionInfo[]> {
    this.listCalls.push([source, query])
    if (this.failSources.has(source)) throw new Error("source unavailable")
    const { filterSessionList } = await import("../src/query.ts")
    return filterSessionList(this.bySource[source] ?? [], query)
  }

  async allSessions(source: string): Promise<SessionInfo[]> {
    if (this.failSources.has(source)) throw new Error("source unavailable")
    return (this.bySource[source] ?? []).map((s) => ({ ...s }))
  }

  async readSession(session: SessionInfo, query = "", options?: ReadOptions): Promise<SessionRead> {
    this.readCalls.push(session.path)
    const delay = this.readDelays[session.path] ?? 0
    if (delay > 0) await new Promise((resolve) => setTimeout(resolve, delay))
    if (options?.shouldCancel?.()) throw new Error("read cancelled")
    if (this.readOverrides[session.path]) return this.readOverrides[session.path]!
    return readVisibleTurns(session.path, session.format, {
      query,
      shouldCancel: options?.shouldCancel,
    })
  }

  refreshing(): boolean {
    return this.refreshingValue
  }

  refreshErrors(): Record<string, string> {
    return { ...this.refreshErrorValues }
  }

  invalidateSource(source: string): void {
    this.invalidated.push(source)
    delete this.refreshErrorValues[source]
    delete this.bySource[source]
  }

  async reload(source?: string): Promise<void> {
    if (source) this.reloaded.push(source)
  }

  async moveSession(
    source: string,
    dest: string,
    session: SessionInfo,
    toFormat?: string,
  ): Promise<MoveResult> {
    this.moved.push([source, dest, session.path, toFormat])
    if (this.failMove) throw new Error(this.failMove)
    return {
      sourceId: session.id,
      targetFormat: toFormat ?? "claude-code",
      targetPath: `${dest}/--work-shop--/${session.id}.jsonl`,
      sessionId: session.id,
      written: true,
      checkValid: true,
      lines: 12,
      warnings: [],
    }
  }

  async renameSession(session: SessionInfo, title: string): Promise<RenameResult> {
    this.renamed.push([session.path, title])
    for (const sessions of Object.values(this.bySource)) {
      const found = sessions.find((item) => item.path === session.path)
      if (found) found.title = title
    }
    return { path: session.path, title, format: session.format }
  }
}

function makeFixture(): Fixture {
  const root = tempDir()
  const piDir = path.join(root, "src", "pi")
  const claudeDir = path.join(root, "src", "claude")
  const shop = path.join(root, "work", "shop")
  const otherShop = path.join(root, "other", "shop")
  const billing = path.join(root, "work", "billing")
  const migration = piFile(
    piDir,
    "migration",
    shop,
    isoAt(0, 9, 36),
    [
      { role: "user", text: "The migration lock timed out again on the December migration. What finally fixed this last week?" },
      { role: "assistant", text: "Raising the lock timeout would not have helped. The fix is to split it into chunks of 1000.", thinking: "SECRET_THINKING_SENTINEL hidden" },
      { role: "assistant", text: "Migration completed in 4 minutes with the chunked backfill and no lock timeout.", tool: "bash" },
      { role: "user", text: "Great, ship it." },
    ],
    { title: "Recover migration lock timeout", messageCount: 5 },
  )
  const billingSession = claudeFile(
    claudeDir,
    "billing",
    billing,
    isoAt(0, 8, 40),
    [
      { role: "user", text: "Check the billing migration lock settings." },
      { role: "assistant", text: "The billing migration uses a shorter lock; nothing to change.", thinking: "SECRET_CLAUDE_THINKING" },
    ],
    { title: "Investigate billing migration lock" },
  )
  const retry = piFile(
    piDir,
    "retry",
    otherShop,
    isoAt(1, 17, 12),
    [
      { role: "user", text: "Can we retry the database backfill?" },
      { role: "assistant", text: "Running in smaller chunks." },
    ],
    { title: "Retry the database backfill" },
  )
  const extra = piFile(
    piDir,
    "payments",
    path.join(root, "work", "payments"),
    isoAt(0, 7, 5),
    [
      { role: "user", text: "Review the payments migration with a long title that should shorten gracefully." },
      { role: "assistant", text: "Checked payments migration." },
    ],
    { title: "A very long session title that keeps going and going to test truncation in narrow panes 修复迁移锁 e\u0301" },
  )
  const cache = piFile(
    piDir,
    "cache",
    path.join(root, "work", "cache"),
    isoAt(0, 6, 15),
    [
      { role: "user", text: "Warm the session cache after the deploy." },
      { role: "assistant", text: "The cache warmed in 40 ms." },
    ],
    { title: "Warm cache investigation" },
  )
  const sources = [
    { name: "pi", path: piDir },
    { name: "claude", path: claudeDir },
  ]
  const backend = new FakeBackend({
    [piDir]: [migration, retry, extra, cache],
    [claudeDir]: [billingSession],
  })
  const files = {
    migration: migration.path,
    billing: billingSession.path,
    retry: retry.path,
    extra: extra.path,
  }
  const originals = new Map<string, string>()
  for (const file of Object.values(files)) originals.set(file, fs.readFileSync(file, "utf8"))
  return { root, sources, backend, files, originals }
}

interface AppOptions {
  dest?: string
  sources?: Source[]
  validateDirectory?: (value: string) => string | null
  startupCwd?: string
  debounceMs?: number
  columns?: number
  rows?: number
  colors?: "truecolor" | "16" | "none"
}

function makeApp(fixture: Fixture, opts: AppOptions = {}) {
  const saves: Array<{ sources: Source[]; dest: string }> = []
  let quits = 0
  const controller = buildTui({
    sources: opts.sources ?? fixture.sources.map((source) => ({ ...source })),
    dest: opts.dest,
    backend: fixture.backend,
    debounceMs: opts.debounceMs ?? 0,
    startupCwd: opts.startupCwd,
    now: () => FIXED_NOW,
    onQuit: () => {
      quits++
    },
    onSave: (config) => saves.push({ sources: config.sources, dest: config.dest }),
    validateDirectory: opts.validateDirectory ?? (() => null),
  })
  const app = createTestApp({
    ...controller.options,
    columns: opts.columns ?? 130,
    rows: opts.rows ?? 32,
    ...(opts.colors ? { colors: opts.colors } : {}),
  })
  controller.setFocus((id) => {
    app.focus(id)
  })
  return {
    controller,
    app,
    saves,
    get quits() {
      return quits
    },
  }
}

async function pump(app: ReturnType<typeof createTestApp>, ms = 20) {
  await new Promise((resolve) => setTimeout(resolve, ms))
  app.settle()
}

async function start(ctx: ReturnType<typeof makeApp>) {
  await ctx.controller.refresh()
  ctx.app.settle()
  await pump(ctx.app)
}

async function waitUntil(predicate: () => boolean, timeoutMs = 4000) {
  const started = Date.now()
  while (!predicate()) {
    if (Date.now() - started > timeoutMs) throw new Error("timed out waiting for picker state")
    await new Promise((resolve) => setTimeout(resolve, 5))
  }
}

function screenText(app: ReturnType<typeof createTestApp>): string {
  return app.screen().join("\n")
}

function fileSnapshots(fixture: Fixture): Map<string, string> {
  const out = new Map<string, string>()
  for (const file of Object.values(fixture.files)) out.set(file, fs.readFileSync(file, "utf8"))
  return out
}

function assertNoWrites(fixture: Fixture, before: Map<string, string>) {
  assert.deepEqual(fileSnapshots(fixture), before)
  assert.deepEqual(fixture.backend.moved, [])
  assert.deepEqual(fixture.backend.renamed, [])
}

test("launch typing navigation inspect Esc and clear preserve context without writes (80x24 and 130x32)", async () => {
  for (const size of [
    { columns: 80, rows: 24 },
    { columns: 130, rows: 32 },
  ]) {
    const fixture = makeFixture()
    const before = fileSnapshots(fixture)
    const ctx = makeApp(fixture, { ...size, dest: "/tmp/out" })
    const editorCalls: string[] = []
    ctx.controller.setEditor((session) => {
      editorCalls.push(session.path)
      return null
    })
    await start(ctx)
    ctx.app.type("migration lock")
    await pump(ctx.app)
    assert.equal(ctx.controller.state.query, "migration lock")
    let screen = screenText(ctx.app)
    assert.match(screen, /Find\s+migration lock/)
    assert.match(screen, /2 of 5/)
    assert.match(screen, /Recover migration lock timeout/)
    assert.ok(screen.includes("›"), "selected row has a marker")
    assert.equal(ctx.controller.selected()?.id, "migration")

    // Carriage return opens read-only Inspect, never migrate or edit.
    ctx.app.input("\r")
    await pump(ctx.app)
    assert.equal(ctx.controller.state.inspectOpen, true)
    screen = screenText(ctx.app)
    assert.match(screen, /Inspect · Recover migration lock timeout/)
    assert.match(screen, /Match 1 of 2/)
    assert.match(screen, /Migration completed in 4 minutes/)
    assert.match(screen, /Tool bash/)
    assert.doesNotMatch(screen, /Copy session to another agent/)
    assert.equal(editorCalls.length, 0)
    assert.ok(!screen.includes("SECRET_"), "excluded fields leaked into reader:\n" + screen)

    ctx.app.press("i")
    ctx.app.settle()
    screen = screenText(ctx.app)
    assert.match(screen, /Path:/)
    assert.match(screen, /ID:\s+migration/)
    assert.match(screen, /Model:/)
    ctx.app.press("i")
    ctx.app.settle()
    assert.doesNotMatch(screenText(ctx.app), /Path:/)

    ctx.app.press("n")
    await pump(ctx.app)
    assert.match(screenText(ctx.app), /Match 2 of 2/)
    ctx.app.press("N")
    await pump(ctx.app)
    assert.match(screenText(ctx.app), /Match 1 of 2/)

    // Esc returns to picker with same selection and query, then clears, then quits.
    ctx.app.press("escape")
    await pump(ctx.app)
    assert.equal(ctx.controller.state.inspectOpen, false)
    assert.equal(ctx.controller.state.query, "migration lock")
    assert.equal(ctx.controller.state.selectedPath, fixture.files.migration)
    screen = screenText(ctx.app)
    assert.match(screen, /Sessions/)
    assert.match(screen, /› Recover migration lock timeout/)
    ctx.app.press("escape")
    await pump(ctx.app)
    assert.equal(ctx.controller.state.query, "")
    assert.match(screenText(ctx.app), /5 · All sources/)
    ctx.app.press("escape")
    await pump(ctx.app)
    assert.equal(ctx.quits, 1)
    assertNoWrites(fixture, before)
    assert.equal(editorCalls.length, 0)
    assert.equal(ctx.saves.length, 0)
  }
})

test("responsive layouts fit 48x10 through 130x32, use date groups, truncate wide/CJK and handle tiny", async () => {
  for (const [columns, rows] of [
    [48, 10],
    [64, 16],
    [80, 24],
    [119, 30],
    [120, 30],
    [130, 32],
  ] as const) {
    const fixture = makeFixture()
    const ctx = makeApp(fixture, { columns, rows, dest: "/tmp/out" })
    await start(ctx)
    const lines = ctx.app.screen()
    const screen = lines.join("\n")
    assert.ok(lines.length <= rows, `${columns}x${rows} has ${lines.length} lines`)
    for (const line of lines) {
      assert.ok(widthOf(line) <= columns, `${columns}x${rows} line too wide (${widthOf(line)}): ${line}`)
    }
    assert.match(screen, /JLD/)
    assert.match(screen, /5 · All sources/)
    assert.match(screen, /›/)
    assert.match(screen, /F1 Help/)
    assert.match(screen, /F4 Sources/)
    assert.match(screen, /Find/)
    if (columns >= 80) {
      assert.match(screen, /Enter Inspect/)
    }
    if (columns === 80) {
      assert.match(screen, /Today/)
      assert.match(screen, /Yesterday/)
      assert.match(screen, /Recover migration lock timeout/)
      assert.match(screen, /Investigate billing migration lock/)
      assert.match(screen, /Warm cache investigation/)
      assert.match(screen, /work\/shop/)
      assert.match(screen, /other\/shop/)
    }
    if (columns === 120 || columns === 130) {
      assert.match(screen, /│/)
      assert.match(screen, /Conversation/)
    } else {
      assert.ok(!screen.includes("│"), `${columns}w should not be wide side-by-side`)
    }
    if (columns === 48) {
      assert.doesNotMatch(screen, /\bFirst\b/)
      assert.ok(screen.includes("Search titles and messages"))
      assert.ok(!screen.includes("messages…   "), "minimal has no summary")
    }
  }

  // No-color mode keeps the selected marker and readable hierarchy.
  const fixture = makeFixture()
  const noColor = makeApp(fixture, { columns: 80, rows: 24, colors: "none" })
  await start(noColor)
  const plain = screenText(noColor.app)
  assert.match(plain, /›/)
  assert.match(plain, /Recover migration lock timeout/)
  assert.match(plain, /JLD/)

  // Below 32x8 shows a resize hint and still quits cleanly.
  const tinyFixture = makeFixture()
  const tiny = makeApp(tinyFixture, { columns: 31, rows: 7 })
  tiny.app.settle()
  const tinyScreen = screenText(tiny.app)
  assert.match(tinyScreen, /Resize to at least 32×8/)
  assert.match(tinyScreen, /Ctrl\+C quits/)
  tiny.app.press("ctrl+c")
  assert.equal(tiny.quits, 1)
})

test("dates, missing fields, fallback titles, disambiguation and Here scope work", async () => {
  const fixture = makeFixture()
  const piSource = fixture.sources[0]!.path
  const claudeSource = fixture.sources[1]!.path
  // Local midnight boundaries and a session with missing metadata/title.
  const todayBoundary = piFile(
    piSource,
    "today-boundary",
    path.join(fixture.root, "work", "shop"),
    new Date(2026, 11, 16, 0, 1).toISOString(),
    [{ role: "user", text: "Just after local midnight." }],
    { title: "Today boundary" },
  )
  const yesterdayBoundary = piFile(
    piSource,
    "yesterday-boundary",
    path.join(fixture.root, "other", "shop"),
    new Date(2026, 11, 15, 23, 59).toISOString(),
    [{ role: "user", text: "Just before local midnight." }],
    { title: "Yesterday boundary" },
  )
  const fallbackFile = path.join(piSource, "fallback.jsonl")
  writeJsonl(fallbackFile, [
    { type: "session", id: "fallback", cwd: path.join(fixture.root, "work", "shop"), timestamp: 1, version: 3 },
    {
      type: "message",
      id: "m1",
      parentId: null,
      timestamp: 2,
      message: { role: "user", content: "First prompt fallback text", timestamp: 2 },
    },
  ])
  const fallback: SessionInfo = {
    format: "pi",
    id: "fallback",
    title: null,
    cwd: null,
    path: fallbackFile,
    updated_at: null,
    search_text: analyzeTokens("First prompt fallback text").join(" ") + " | fallback",
  }
  fixture.backend.bySource[piSource] = [
    ...(fixture.backend.bySource[piSource] ?? []),
    todayBoundary,
    yesterdayBoundary,
    fallback,
  ]
  const ctx = makeApp(fixture, {
    columns: 80,
    rows: 24,
    startupCwd: path.join(fixture.root, "work", "shop"),
  })
  await start(ctx)
  let screen = screenText(ctx.app)
  assert.match(screen, /Today/)
  assert.match(screen, /Yesterday/)
  assert.match(screen, /work\/shop/)
  const todayIndex = screen.indexOf("Today")
  const yesterdayIndex = screen.indexOf("Yesterday")
  assert.ok(todayIndex >= 0 && yesterdayIndex > todayIndex)
  ctx.app.type("First prompt fallback")
  await pump(ctx.app)
  assert.match(screenText(ctx.app), /First prompt fallback text/)
  assert.ok(!/ ·  · | · $/m.test(screenText(ctx.app)), "missing fields leave no stray separators")
  ctx.app.press("escape")
  await pump(ctx.app)

  // Tab cycles All and Here keeping the query; Shift+Tab reverses.
  ctx.app.type("migration lock")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.query, "migration lock")
  assert.match(screenText(ctx.app), /Tab \[All\] Here/)
  ctx.app.press("tab")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.hereOnly, true)
  assert.equal(ctx.controller.state.query, "migration lock")
  assert.match(screenText(ctx.app), /All sources · Here/)
  assert.match(screenText(ctx.app), /Tab All \[Here\]/)
  assert.match(screenText(ctx.app), /Recover migration lock timeout/)
  assert.doesNotMatch(screenText(ctx.app), /Investigate billing migration lock/)
  ctx.app.press("tab")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.hereOnly, false)
  ctx.app.press("shift+tab")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.hereOnly, true)
  // Switching source via the drawer keeps the active query and Here filter.
  ctx.app.press("f4")
  ctx.app.settle()
  assert.match(screenText(ctx.app), /Sources/)
  ctx.app.press("down")
  ctx.app.press("enter")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.sourceScope, "source")
  assert.equal(ctx.controller.state.query, "migration lock")
  assert.equal(ctx.controller.state.hereOnly, true)
  assert.equal(fixture.backend.listCalls.at(-1)?.[1], "migration lock")
  // No Here scope when cwd matches nothing: Tab is a no-op and the hint is hidden.
  const noHere = makeApp(makeFixture(), {
    columns: 80,
    rows: 24,
    startupCwd: path.join(fixture.root, "not-a-source"),
  })
  await start(noHere)
  assert.doesNotMatch(screenText(noHere.app), /Tab \[/)
  noHere.app.press("tab")
  await pump(noHere.app)
  assert.equal(noHere.controller.state.hereOnly, false)
})

test("phrases, exclusions, split-turn matches, title-only matches, middle hits, malformed lines and privacy", async () => {
  const fixture = makeFixture()
  const piSource = fixture.sources[0]!.path
  const split = piFile(
    piSource,
    "split",
    path.join(fixture.root, "work", "split"),
    isoAt(0, 7, 45),
    [
      { role: "user", text: "alpha appears in this turn only" },
      { role: "assistant", text: "beta appears in the next turn only" },
    ],
    { title: "Split terms session" },
  )
  const titleOnly = piFile(
    piSource,
    "titleonly",
    path.join(fixture.root, "work", "title"),
    isoAt(0, 7, 30),
    [
      { role: "user", text: "Nothing relevant is written in the transcript." },
      { role: "assistant", text: "Still nothing relevant." },
    ],
    { title: "Quokka marker title" },
  )
  const longTurns: TurnSpec[] = []
  for (let i = 0; i < 100; i++) {
    longTurns.push({
      role: i % 2 === 0 ? "user" : "assistant",
      text:
        i === 55
          ? "middlemarker needle evidence sits exactly in the middle of a long session."
          : `Background conversation turn number ${i} without the target token.`,
    })
  }
  const middle = piFile(
    piSource,
    "middle",
    path.join(fixture.root, "work", "middle"),
    isoAt(0, 7, 15),
    longTurns,
    { title: "Long session with a middle hit" },
  )
  const malformedFile = path.join(piSource, "malformed.jsonl")
  fs.writeFileSync(
    malformedFile,
    [
      JSON.stringify({ type: "session", id: "malformed", cwd: path.join(fixture.root, "work", "malformed"), timestamp: Date.parse(isoAt(0, 7, 0)) }),
      "{not valid json",
      JSON.stringify({ type: "message", id: "m1", parentId: null, timestamp: 1, message: { role: "user", content: "malformed marker question" } }),
      JSON.stringify({ type: "message", id: "m2", parentId: "m1", timestamp: 2, message: { role: "assistant", content: "malformed marker answer" } }),
    ].join("\n") + "\n",
  )
  const malformed: SessionInfo = {
    format: "pi",
    id: "malformed",
    title: "Malformed lines fixture",
    cwd: path.join(fixture.root, "work", "malformed"),
    path: malformedFile,
    updated_at: isoAt(0, 7, 0),
    search_text: analyzeTokens("malformed marker question answer").join(" ") + " | malformed",
  }
  const unsupportedFile = path.join(piSource, "unsupported.jsonl")
  fs.writeFileSync(unsupportedFile, "{}\n")
  const unsupported: SessionInfo = {
    format: "weird-format",
    id: "unsupported",
    title: "Weird format session",
    cwd: fixture.root,
    path: unsupportedFile,
    updated_at: isoAt(0, 6, 50),
    search_text: "weird format session",
  }
  const missing: SessionInfo = {
    format: "pi",
    id: "missing",
    title: "Missing file session",
    cwd: fixture.root,
    path: path.join(fixture.root, "does-not-exist.jsonl"),
    updated_at: isoAt(0, 6, 40),
    search_text: "missing file session",
  }
  fixture.backend.bySource[piSource] = [
    ...(fixture.backend.bySource[piSource] ?? []),
    split,
    titleOnly,
    middle,
    malformed,
    unsupported,
    missing,
  ]
  const ctx = makeApp(fixture, { columns: 80, rows: 24 })
  await start(ctx)

  // Phrases and exclusions narrow results and highlight positive terms only.
  ctx.app.type("migration lock -billing")
  await pump(ctx.app)
  let screen = screenText(ctx.app)
  assert.match(screen, /1 of \d+/)
  assert.match(screen, /Recover migration lock timeout/)
  assert.doesNotMatch(screen, /Investigate billing migration lock/)
  const hit = ctx.app.find("Migration completed")
  assert.ok(hit, "matching excerpt is visible:\n" + screen)
  const styleCell = ctx.app.cell(hit.x, hit.y)
  assert.ok(styleCell.underline || styleCell.bold, "positive term has a bold/underline cue")
  // Quoted phrase keeps its exact-phrase semantics.
  ctx.app.press("ctrl+u")
  await pump(ctx.app)
  ctx.app.type('"migration lock" -billing')
  await pump(ctx.app)
  assert.match(screenText(ctx.app), /1 of \d+/)

  // Split-turn match is honest about terms matching elsewhere.
  ctx.app.press("escape")
  await pump(ctx.app)
  ctx.app.type("alpha beta")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.match(screen, /Split terms session/)
  assert.match(screen, /Other query terms match in 1 other turn/)
  assert.doesNotMatch(screen, /confirmed|solved/i)

  // Title-only match is labelled as such in summary and reader.
  ctx.app.press("escape")
  await pump(ctx.app)
  ctx.app.type("quokka marker")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.match(screen, /Title-only match: Quokka marker title/)
  assert.match(screen, /No visible message contains all query terms/)
  ctx.app.press("enter")
  await pump(ctx.app)
  assert.match(screenText(ctx.app), /Title-only match/)
  ctx.app.press("escape")
  await pump(ctx.app)

  // Middle hit in a 100-turn session is loaded and opened at the match, not head/tail.
  ctx.app.press("escape")
  await pump(ctx.app)
  ctx.app.type("middlemarker")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.match(screen, /middlemarker needle evidence/)
  ctx.app.press("enter")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.match(screen, /Match 1 of 1/)
  assert.match(screen, /middlemarker needle evidence/)
  ctx.app.press("escape")
  await pump(ctx.app)

  // Malformed records are skipped without hiding valid turns.
  ctx.app.press("escape")
  await pump(ctx.app)
  ctx.app.type("malformed marker")
  await pump(ctx.app)
  ctx.app.press("enter")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.match(screen, /malformed marker answer/)
  assert.match(screen, /malformed line skipped/)

  // Unsupported format and missing file have distinct fallbacks.
  ctx.app.press("escape")
  await pump(ctx.app)
  ctx.app.press("escape")
  await pump(ctx.app)
  // Select the unsupported session via the list after clearing the query.
  const unsupportedIndex = ctx.controller.state.sessions.findIndex((s) => s.id === "unsupported")
  assert.ok(unsupportedIndex >= 0)
  ctx.controller.state.selectedPath = ctx.controller.state.sessions[unsupportedIndex]!.path
  ctx.controller.state.listOffset = 0
  ctx.app.press("escape")
  await pump(ctx.app)
  // Use the query path (title is in search_text) to reload selection cleanly.
  ctx.app.type("weird format")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.match(screen, /Preview is not available|Preview unavailable/)
  assert.match(screen, /Ctrl\+O/)
  ctx.app.press("enter")
  await pump(ctx.app)
  assert.match(screenText(ctx.app), /Preview unavailable for this format/)
  ctx.app.press("escape")
  await pump(ctx.app)

  // No results state and Esc clears the query.
  ctx.app.press("escape")
  await pump(ctx.app)
  ctx.app.type("zzz_absent_qq")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.match(screen, /No sessions match this query/)
  assert.match(screen, /Esc clears the query/)
  ctx.app.press("escape")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.query, "")
  assert.match(screenText(ctx.app), /Recover migration lock timeout/)

  // Privacy sentinels never render.
  ctx.app.type("migration lock")
  await pump(ctx.app)
  ctx.app.press("enter")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.ok(!screen.includes("SECRET_"), "sentinel leaked into rendered view:\n" + screen)
  ctx.app.press("escape")
  await pump(ctx.app)
  const read = await readVisibleTurns(fixture.files.migration, "pi")
  assert.ok(!JSON.stringify(read).includes("SECRET_"), "sentinel leaked into reader cache")
})

test("sources drawer, add/remove, partial failure, stale warning and delayed responses", async () => {
  const fixture = makeFixture()
  const before = fileSnapshots(fixture)
  const ctx = makeApp(fixture, { columns: 100, rows: 28 })
  await start(ctx)
  // F2 add validates, saves and scopes; duplicate and invalid stay in the dialog.
  ctx.controller.state.sources.push
  fixture.backend.bySource["/extra"] = []
  ctx.app.press("f2")
  ctx.app.settle()
  assert.match(screenText(ctx.app), /Add source/)
  ctx.app.type("/extra")
  ctx.app.press("enter")
  await pump(ctx.app)
  assert.match(screenText(ctx.app), /Added source extra/)
  assert.equal(ctx.controller.state.sources.length, 3)
  assert.equal(ctx.saves.at(-1)?.sources.length, 3)
  ctx.app.press("f2")
  ctx.app.type("/extra")
  ctx.app.press("enter")
  ctx.app.settle()
  assert.match(screenText(ctx.app), /already in the list/)
  ctx.app.press("escape")
  ctx.app.settle()
  assert.equal(ctx.controller.state.sources.length, 3)

  // F4 shows All, names, directories and counts; choosing applies and keeps query.
  ctx.app.type("migration lock")
  await pump(ctx.app)
  ctx.app.press("f4")
  ctx.app.settle()
  let screen = screenText(ctx.app)
  assert.match(screen, /All sources/)
  assert.match(screen, /claude/)
  assert.ok(screen.includes(fixture.root))
  ctx.app.press("down")
  ctx.app.press("down")
  ctx.app.press("enter")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.sourceScope, "source")
  assert.equal(ctx.controller.state.query, "migration lock")
  assert.equal(fixture.backend.listCalls.at(-1)?.[1], "migration lock")

  // F3 on All opens the Sources drawer to choose; cancel keeps the source.
  const removeFixture = makeFixture()
  const removeBefore = fileSnapshots(removeFixture)
  const removeCtx = makeApp(removeFixture, { columns: 100, rows: 28 })
  await start(removeCtx)
  removeCtx.app.press("f3")
  removeCtx.app.settle()
  assert.match(screenText(removeCtx.app), /Remove source — choose one/)
  removeCtx.app.press("down")
  removeCtx.app.press("enter")
  removeCtx.app.settle()
  assert.match(screenText(removeCtx.app), /Remove source "pi"/)
  removeCtx.app.press("escape")
  removeCtx.app.settle()
  assert.equal(removeCtx.controller.state.sources.length, 2)
  // Confirm removal of pi: files untouched, backend invalidated.
  removeCtx.app.press("f3")
  removeCtx.app.settle()
  removeCtx.app.press("down")
  removeCtx.app.press("enter")
  removeCtx.app.settle()
  removeCtx.app.press("enter")
  await pump(removeCtx.app)
  assert.equal(removeCtx.controller.state.sources.length, 1)
  assert.ok(removeFixture.backend.invalidated.includes(removeFixture.sources[0]!.path))
  assert.match(screenText(removeCtx.app), /Removed source pi/)
  assert.equal(removeCtx.controller.selected()?.id, "billing")
  assert.match(screenText(removeCtx.app), /Investigate billing migration lock/)
  assert.deepEqual(fileSnapshots(removeFixture), removeBefore)
  ctx.app.press("escape")
  await pump(ctx.app)

  // Partial failure keeps cached results with a visible stale warning.
  const partial = makeApp(makeFixture(), { columns: 100, rows: 28 })
  await start(partial)
  partial.controller.state.sources = partial.controller.state.sources.slice()
  fixture.backend.failSources.clear()
  partial.controller.state.sessions = partial.controller.state.sessions.slice()
  partial.controller.state.query = ""
  partial.controller.state.error = ""
  const staleFixture = makeFixture()
  const staleCtx = makeApp(staleFixture, { columns: 100, rows: 28 })
  await start(staleCtx)
  staleFixture.backend.failSources.add(staleFixture.sources[0]!.path)
  await staleCtx.controller.refresh()
  await pump(staleCtx.app)
  screen = screenText(staleCtx.app)
  assert.match(screen, /Stale:/)
  assert.match(screen, /Recover migration lock timeout/)
  staleFixture.backend.failSources.clear()
  await staleCtx.controller.refresh()
  await pump(staleCtx.app)
  assert.doesNotMatch(screenText(staleCtx.app), /Stale:/)
  void partial

  // Hard failure shows a persistent error state that Escape dismisses.
  const failedFixture = makeFixture()
  failedFixture.backend.failSources.add(failedFixture.sources[0]!.path)
  failedFixture.backend.failSources.add(failedFixture.sources[1]!.path)
  const failed = makeApp(failedFixture, { columns: 100, rows: 28 })
  await failed.controller.refresh()
  await pump(failed.app)
  assert.match(screenText(failed.app), /Cannot list sessions/)
  assert.match(screenText(failed.app), /source unavailable/)
  failed.app.press("escape")
  await pump(failed.app)
  assert.equal(failed.controller.state.error, "")
  assert.equal(failed.quits, 0)

  // Out-of-order list responses: the older generation is ignored and selection stays stable.
  const delayedFixture = makeFixture()
  const delayed = makeApp(delayedFixture, { columns: 100, rows: 28 })
  await start(delayed)
  const originalList = delayedFixture.backend.listSessions.bind(delayedFixture.backend)
  const pending: Array<{ query: string; source: string; resolve: (value: SessionInfo[]) => void }> = []
  delayedFixture.backend.listSessions = (source, query) =>
    new Promise<SessionInfo[]>((resolve) => {
      pending.push({ query, source, resolve })
      void originalList
    })
  delayed.controller.state.query = "migration"
  const first = delayed.controller.refresh()
  delayed.controller.state.query = "migration lock"
  const second = delayed.controller.refresh()
  await pump(delayed.app)
  const secondCalls = pending.filter((item) => item.query === "migration lock")
  const firstCalls = pending.filter((item) => item.query === "migration")
  assert.ok(secondCalls.length > 0 && firstCalls.length > 0)
  for (const item of secondCalls) {
    item.resolve(
      (delayedFixture.backend.bySource[item.source] ?? []).filter((s) =>
        (s.search_text ?? "").includes("migration lock"),
      ),
    )
  }
  await second
  for (const item of firstCalls) {
    item.resolve([delayedFixture.backend.bySource[item.source]?.[0]].filter(Boolean) as SessionInfo[])
  }
  await first
  await pump(delayed.app)
  assert.equal(delayed.controller.state.query, "migration lock")
  assert.equal(delayed.controller.state.sessions.length, 2)
  assert.ok(delayed.controller.selected() !== undefined)

  // Out-of-order transcript reads for rapid selection never replace the newer selection.
  const readFixture = makeFixture()
  const readCtx = makeApp(readFixture, { columns: 100, rows: 28 })
  await start(readCtx)
  readFixture.backend.readDelays[readFixture.files.extra] = 80
  readFixture.backend.readDelays[readFixture.files.billing] = 5
  // Sorted newest first: migration, billing, extra, cache, retry.
  readCtx.app.press("down") // billing
  await pump(readCtx.app, 20)
  readCtx.app.press("down") // extra (slow)
  readCtx.app.press("up") // back to billing (fast)
  await pump(readCtx.app, 15)
  assert.equal(readCtx.controller.state.selectedPath, readFixture.files.billing)
  await pump(readCtx.app, 100)
  assert.equal(readCtx.controller.state.selectedPath, readFixture.files.billing)
  assert.equal(readCtx.controller.state.turnsPath, readFixture.files.billing)
  assert.doesNotMatch(screenText(readCtx.app), /long title that keeps going/)
})

test("rename, raw edit, copy path, refresh, destination and confirmed migration (cancel, failure, success)", async () => {
  const fixture = makeFixture()
  const before = fileSnapshots(fixture)
  const ctx = makeApp(fixture, { columns: 120, rows: 30 })
  const edited: string[] = []
  ctx.controller.setEditor((session) => {
    edited.push(session.path)
    return null
  })
  await start(ctx)

  // Rename, cancel and save.
  ctx.app.press("ctrl+r")
  ctx.app.settle()
  assert.match(screenText(ctx.app), /Rename session/)
  ctx.app.type(" cancelled")
  ctx.app.press("escape")
  ctx.app.settle()
  assert.deepEqual(fixture.backend.renamed, [])
  ctx.app.press("ctrl+r")
  ctx.app.type(" renamed")
  ctx.app.press("enter")
  await pump(ctx.app)
  assert.deepEqual(fixture.backend.renamed, [[fixture.files.migration, "Recover migration lock timeout renamed"]])
  assert.match(screenText(ctx.app), /Renamed to/)
  assert.match(screenText(ctx.app), /Recover migration lock timeout renamed/)

  // Copy path and refresh.
  ctx.app.press("ctrl+y")
  ctx.app.settle()
  assert.deepEqual(ctx.app.copied(), [fixture.files.migration])
  assert.match(screenText(ctx.app), /Copied /)
  ctx.app.press("ctrl+l")
  await pump(ctx.app)
  assert.ok(fixture.backend.reloaded.includes(fixture.sources[0]!.path))
  assert.match(screenText(ctx.app), /Catalog refreshed/)

  // Raw edit is separate from Inspect and has Ctrl+E alias.
  ctx.app.press("ctrl+o")
  await pump(ctx.app)
  assert.deepEqual(edited, [fixture.files.migration])
  assert.match(screenText(ctx.app), /Edited raw transcript/)
  ctx.app.press("ctrl+e")
  await pump(ctx.app)
  assert.equal(edited.length, 2)

  // Destination dialog persists.
  ctx.app.press("ctrl+t")
  ctx.app.settle()
  assert.match(screenText(ctx.app), /Destination directory/)
  ctx.app.press("escape")
  ctx.app.settle()
  ctx.app.press("ctrl+t")
  ctx.app.type("/out/custom2")
  ctx.app.press("enter")
  ctx.app.settle()
  assert.equal(ctx.controller.state.dest, "/out/custom2")
  assert.equal(ctx.saves.at(-1)?.dest, "/out/custom2")

  // Ctrl+G shows session/target/destination and requires confirmation; Escape cancels.
  ctx.app.press("ctrl+g")
  ctx.app.settle()
  let screen = screenText(ctx.app)
  assert.match(screen, /Copy session to another agent/)
  assert.match(screen, /Recover migration lock timeout renamed/)
  assert.match(screen, /Codex/)
  ctx.app.press("enter") // choose default target (codex for pi)
  ctx.app.settle()
  screen = screenText(ctx.app)
  assert.match(screen, /Confirm copy/)
  assert.match(screen, /Target\s+Codex/)
  assert.match(screen, /Destination\s+.*\.codex/)
  assert.deepEqual(fixture.backend.moved, [])
  ctx.app.press("escape")
  ctx.app.settle()
  assert.deepEqual(fixture.backend.moved, [])

  // Failure stays visible and writes nothing before confirmation.
  fixture.backend.failMove = "destination is read-only"
  ctx.app.press("ctrl+g")
  ctx.app.settle()
  ctx.app.press("enter")
  ctx.app.settle()
  ctx.app.press("enter")
  await pump(ctx.app)
  assert.match(screenText(ctx.app), /destination is read-only/)
  assert.deepEqual(fixture.backend.moved.length, 1)
  fixture.backend.failMove = null
  ctx.app.press("escape")
  pump(ctx.app)

  // Successful copy after explicit confirmation; source files stay unchanged.
  fixture.backend.moved = []
  ctx.app.press("ctrl+g")
  ctx.app.settle()
  ctx.app.press("enter")
  ctx.app.settle()
  ctx.app.press("enter")
  await pump(ctx.app)
  assert.deepEqual(fixture.backend.moved, [
    [fixture.sources[0]!.path, defaultDestinationDir("codex"), fixture.files.migration, "codex"],
  ])
  assert.match(screenText(ctx.app), /Copied/)
  assert.deepEqual(fileSnapshots(fixture), before)

  // Custom destination path goes through destination dialog then confirmation.
  fixture.backend.moved = []
  ctx.app.press("ctrl+g")
  ctx.app.settle()
  ctx.app.press("down") // custom (preferred target is codex, list order ends custom)
  ctx.app.press("enter")
  ctx.app.settle()
  assert.match(screenText(ctx.app), /Confirm copy/)
  assert.match(screenText(ctx.app), /Target\s+Custom dir/)
  assert.match(screenText(ctx.app), /\/out\/custom2/)
  ctx.app.press("enter")
  await pump(ctx.app)
  assert.deepEqual(fixture.backend.moved, [
    [fixture.sources[0]!.path, "/out/custom2", fixture.files.migration, undefined],
  ])
  assert.deepEqual(fileSnapshots(fixture), before)
})

test("resize during inspect preserves query, selection, inspected message and scroll; Enter and Ctrl+M differ", async () => {
  const fixture = makeFixture()
  const ctx = makeApp(fixture, { columns: 119, rows: 30 })
  await start(ctx)
  ctx.app.type("migration lock")
  await pump(ctx.app)
  ctx.app.press("enter") // named Enter opens Inspect
  await pump(ctx.app)
  assert.equal(ctx.controller.state.inspectOpen, true)
  ctx.app.press("pagedown")
  ctx.app.settle()
  const anchor = ctx.controller.state.readerAnchorTurnId
  const selected = ctx.controller.state.selectedPath
  const query = ctx.controller.state.query
  assert.ok(anchor, "scrolling sets an inspected message anchor")
  ctx.app.resize(120, 30)
  ctx.app.settle()
  assert.equal(ctx.controller.state.inspectOpen, true)
  assert.equal(ctx.controller.state.selectedPath, selected)
  assert.equal(ctx.controller.state.query, query)
  assert.equal(ctx.controller.state.readerAnchorTurnId, anchor)
  assert.match(screenText(ctx.app), /Inspect · Recover migration lock timeout/)
  ctx.app.resize(119, 30)
  ctx.app.settle()
  assert.equal(ctx.controller.state.inspectOpen, true)
  assert.equal(ctx.controller.state.selectedPath, selected)
  assert.equal(ctx.controller.state.query, query)
  assert.equal(ctx.controller.state.readerAnchorTurnId, anchor)
  // Migration stays accessible from Inspect via Ctrl+G; cancelling returns to Inspect.
  ctx.app.press("ctrl+g")
  ctx.app.settle()
  assert.equal(ctx.controller.state.dialog?.kind, "migrate")
  ctx.app.press("escape")
  ctx.app.settle()
  assert.equal(ctx.controller.state.inspectOpen, true)
  assert.equal(ctx.controller.state.dialog, null)
  const listOffsetBefore = ctx.controller.state.listOffset
  ctx.app.press("escape")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.inspectOpen, false)
  assert.equal(ctx.controller.state.selectedPath, selected)
  assert.equal(ctx.controller.state.query, query)
  assert.equal(ctx.controller.state.listOffset, listOffsetBefore)

  // Ctrl+M is not migrate; Ctrl+G opens migrate.
  ctx.app.press("escape")
  await pump(ctx.app)
  ctx.app.press("escape")
  await pump(ctx.app)
  ctx.app.press("ctrl+m")
  ctx.app.settle()
  assert.equal(ctx.controller.state.dialog, null)
  assert.doesNotMatch(screenText(ctx.app), /Copy session to another agent/)
  ctx.app.press("ctrl+g")
  ctx.app.settle()
  assert.equal(ctx.controller.state.dialog?.kind, "migrate")
  ctx.app.press("escape")
  ctx.app.settle()
  assert.equal(ctx.controller.state.dialog, null)
})

test("F1 help is contextual and scrollable; Esc closes overlay then inspect", async () => {
  const fixture = makeFixture()
  const ctx = makeApp(fixture, { columns: 80, rows: 24 })
  await start(ctx)
  ctx.app.press("f1")
  ctx.app.settle()
  let screen = screenText(ctx.app)
  assert.match(screen, /Help — JLD session picker/)
  assert.match(screen, /Picker/)
  assert.match(screen, /Ctrl\+G/)
  const beforeScroll = screen
  ctx.app.press("pagedown")
  ctx.app.settle()
  screen = screenText(ctx.app)
  assert.notEqual(screen, beforeScroll)
  ctx.app.press("escape")
  ctx.app.settle()
  assert.equal(ctx.controller.state.dialog, null)
  assert.match(screenText(ctx.app), /Sessions/)

  // Inspect help is contextual; Escape closes Help but stays in Inspect.
  ctx.app.press("enter")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.inspectOpen, true)
  ctx.app.press("f1")
  ctx.app.settle()
  screen = screenText(ctx.app)
  assert.match(screen, /Inspect \(read-only conversation\)/)
  assert.match(screen, /Toggle metadata/)
  ctx.app.press("escape")
  ctx.app.settle()
  assert.equal(ctx.controller.state.dialog, null)
  assert.equal(ctx.controller.state.inspectOpen, true)
  ctx.app.press("escape")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.inspectOpen, false)
})

test("long query keeps its end visible and printable shortcut letters only edit the query", async () => {
  const fixture = makeFixture()
  const before = fileSnapshots(fixture)
  const ctx = makeApp(fixture, { columns: 48, rows: 10 })
  const editorCalls: string[] = []
  ctx.controller.setEditor((session) => {
    editorCalls.push(session.path)
    return null
  })
  await start(ctx)
  const longQuery = "qraxmo migration query with extra words endingmarker"
  ctx.app.type(longQuery)
  await pump(ctx.app)
  assert.equal(ctx.controller.state.query, longQuery)
  const screen = screenText(ctx.app)
  assert.match(screen, /endingmarker/)
  assert.equal(ctx.controller.state.dialog, null)
  assert.deepEqual(fixture.backend.moved, [])
  assert.deepEqual(fixture.backend.renamed, [])
  assert.equal(editorCalls.length, 0)
  assert.equal(ctx.saves.length, 0)
  // Home/left/right/backspace keep editing; Escape clears instead of quitting.
  ctx.app.press("home")
  ctx.app.type("start ")
  await pump(ctx.app)
  assert.match(ctx.controller.state.query, /^start /)
  ctx.app.press("escape")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.query, "")
  assert.equal(ctx.quits, 0)
  assertNoWrites(fixture, before)
})

test("N1 · Here filters by session working directory across sources, independently of source selection", async () => {
  const fixture = makeFixture()
  const piSource = fixture.sources[0]!.path
  const claudeSource = fixture.sources[1]!.path
  const shop = path.join(fixture.root, "work", "shop")
  const otherShop = path.join(fixture.root, "other", "shop")
  const claudeShop = claudeFile(
    claudeSource,
    "claude-shop",
    shop,
    isoAt(0, 9, 20),
    [
      { role: "user", text: "Claude shop migration lock fix." },
      { role: "assistant", text: "Fixed the shop migration lock." },
    ],
    { title: "Claude shop migration lock" },
  )
  const claudeOther = claudeFile(
    claudeSource,
    "claude-other",
    otherShop,
    isoAt(0, 9, 10),
    [{ role: "user", text: "Other shop migration lock." }],
    { title: "Claude other shop migration lock" },
  )
  const missing = piFile(
    piSource,
    "missing-cwd",
    shop,
    isoAt(0, 8, 50),
    [{ role: "user", text: "Missing directory migration lock note." }],
    { title: "Missing directory session" },
  )
  missing.cwd = undefined
  fixture.backend.bySource[piSource] = [...(fixture.backend.bySource[piSource] ?? []), missing]
  fixture.backend.bySource[claudeSource] = [
    ...(fixture.backend.bySource[claudeSource] ?? []),
    claudeShop,
    claudeOther,
  ]
  const ctx = makeApp(fixture, { columns: 100, rows: 28, startupCwd: shop })
  await start(ctx)
  let screen = screenText(ctx.app)
  assert.match(screen, /8 · All sources/)
  assert.match(screen, /Investigate billing migration lock/)
  assert.match(screen, /Missing directory session/)

  // All -> Here shows only sessions whose cwd is work/shop, across pi and Claude.
  ctx.app.press("tab")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.match(screen, /Here/)
  assert.match(screen, /2 · All sources · Here|2 of/)
  assert.match(screen, /Recover migration lock timeout/)
  assert.match(screen, /Claude shop migration lock/)
  assert.doesNotMatch(screen, /Investigate billing migration lock/)
  assert.doesNotMatch(screen, /Retry the database backfill/)
  assert.doesNotMatch(screen, /Claude other shop migration lock/)
  assert.doesNotMatch(screen, /Missing directory session/)

  // Here -> All includes other directories and missing-cwd sessions again.
  ctx.app.press("tab")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.match(screen, /8 · All sources/)
  assert.match(screen, /Investigate billing migration lock/)
  assert.match(screen, /Missing directory session/)
  assert.doesNotMatch(screen, /· Here/)

  // Shift+Tab returns to Here and preserves an active query.
  ctx.app.press("shift+tab")
  await pump(ctx.app)
  ctx.app.type("migration lock")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.equal(ctx.controller.state.query, "migration lock")
  assert.match(screen, /Recover migration lock timeout/)
  assert.match(screen, /Claude shop migration lock/)
  assert.doesNotMatch(screen, /Investigate billing migration lock/)
  assert.doesNotMatch(screen, /Claude other shop migration lock/)

  // With just pi selected, Here shows only the pi session in work/shop.
  ctx.app.press("f4")
  ctx.app.settle()
  ctx.app.press("down")
  ctx.app.press("enter")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.equal(ctx.controller.state.query, "migration lock")
  assert.match(screen, /Recover migration lock timeout/)
  assert.doesNotMatch(screen, /Claude shop migration lock/)
  assert.doesNotMatch(screen, /Investigate billing migration lock/)
  assert.doesNotMatch(screen, /Missing directory session/)

  // Clearing the query keeps pi selected and Here on; toggling Here off shows all pi sessions only.
  ctx.app.press("escape")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.query, "")
  screen = screenText(ctx.app)
  assert.match(screen, /Recover migration lock timeout/)
  assert.doesNotMatch(screen, /Retry the database backfill/)
  assert.doesNotMatch(screen, /Missing directory session/)
  ctx.app.press("shift+tab")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.match(screen, /Retry the database backfill/)
  assert.match(screen, /Missing directory session/)
  assert.match(screen, /Recover migration lock timeout/)
  assert.doesNotMatch(screen, /Investigate billing migration lock/)
})

test("N2 · a changed query selects the first result; manual selection survives same-query refresh and delayed responses", async () => {
  const fixture = makeFixture()
  const ctx = makeApp(fixture, { columns: 100, rows: 28 })
  await start(ctx)
  // Select a lower-ranked row (billing is still among the query matches, but not row one).
  ctx.app.press("down")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.selectedPath, fixture.files.billing)
  ctx.app.type("migration lock")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.query, "migration lock")
  assert.equal(ctx.controller.state.selectedPath, fixture.files.migration)
  const screen = screenText(ctx.app)
  assert.ok(screen.includes("› Recover migration lock timeout"), screen)
  ctx.app.press("enter")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.inspectOpen, true)
  assert.match(screenText(ctx.app), /Inspect · Recover migration lock timeout/)

  // Manual navigation survives a same-query refresh and Inspect -> Esc.
  ctx.app.press("escape")
  await pump(ctx.app)
  ctx.app.press("down")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.selectedPath, fixture.files.billing)
  await ctx.controller.refresh()
  await pump(ctx.app)
  assert.equal(ctx.controller.state.selectedPath, fixture.files.billing)
  ctx.app.press("enter")
  await pump(ctx.app)
  ctx.app.press("escape")
  await pump(ctx.app)
  assert.equal(ctx.controller.state.selectedPath, fixture.files.billing)

  // Delayed old response + Enter during debounce cannot open/restore the previous selection.
  const slowFixture = makeFixture()
  const slow = makeApp(slowFixture, { columns: 100, rows: 28, debounceMs: 100 })
  await start(slow)
  const slowBefore = screenText(slow.app)
  slow.app.press("down") // billing selected
  await pump(slow.app, 20)
  assert.equal(slow.controller.state.selectedPath, slowFixture.files.billing)
  const original = slowFixture.backend.listSessions.bind(slowFixture.backend)
  const pending: Array<{ source: string; query: string; resolve: (value: SessionInfo[]) => void }> = []
  slowFixture.backend.listSessions = (source, query) =>
    new Promise<SessionInfo[]>((resolve) => pending.push({ source, query, resolve }))
  const oldRefresh = slow.controller.refresh()
  await pump(slow.app, 5)
  const oldCalls = pending.filter((item) => item.query === "")
  assert.ok(oldCalls.length > 0)
  slow.app.type("migration lock")
  slow.app.press("enter") // during debounce: must not open billing or old selection
  await pump(slow.app, 10)
  assert.equal(slow.controller.state.inspectOpen, false)
  for (const call of oldCalls) {
    call.resolve(await original(call.source, call.query))
  }
  await oldRefresh
  await pump(slow.app, 10)
  assert.equal(slow.controller.state.inspectOpen, false)
  assert.equal(slow.controller.state.sessions.length, 5)
  // New debounced refresh for the changed query completes and selects row one.
  await pump(slow.app, 140)
  const newCalls = pending.filter((item) => item.query === "migration lock")
  assert.ok(newCalls.length > 0)
  for (const call of newCalls) {
    call.resolve(await original(call.source, call.query))
  }
  await pump(slow.app, 30)
  assert.equal(slow.controller.state.selectedPath, slowFixture.files.migration)
  assert.equal(slow.controller.state.inspectOpen, false)
  assert.notEqual(screenText(slow.app), slowBefore)
})

test("N3 · long-turn matches near beginning, middle and end stay visible at 80x24 and 130x32", async () => {
  const fixture = makeFixture()
  const piSource = fixture.sources[0]!.path
  const variants = [
    ["early", "needle " + "tail ".repeat(60)],
    ["middle", "intro ".repeat(30) + "needle " + "tail ".repeat(30)],
    ["late", "intro ".repeat(60) + "needle"],
    ["phrase", "intro ".repeat(60) + '"needle phrase" end'],
    ["wide", "漢".repeat(60) + " needle " + "語".repeat(30)],
  ] as const
  const ids = new Map<string, string>()
  for (const [id, text] of variants) {
    const session = piFile(
      piSource,
      `n3-${id}`,
      path.join(fixture.root, "work", "excerpts"),
      isoAt(0, 8, 0),
      [
        { role: "user", text },
        { role: "assistant", text: "Noted." },
      ],
      { title: `Excerpt ${id}` },
    )
    ids.set(id, session.path)
    fixture.backend.bySource[piSource] = [...(fixture.backend.bySource[piSource] ?? []), session]
  }
  for (const size of [
    { columns: 80, rows: 24 },
    { columns: 130, rows: 32 },
  ]) {
    for (const [id, query] of [
      ["early", "needle"],
      ["middle", "needle"],
      ["late", "needle"],
      ["phrase", '"needle phrase"'],
      ["wide", "needle"],
      ["early", "needle -absent"],
    ] as const) {
      const ctx = makeApp(fixture, size)
      await start(ctx)
      ctx.app.type(query)
      await pump(ctx.app)
      const targetPath = ids.get(id)!
      const targetIndex = ctx.controller.state.sessions.findIndex((item) => item.path === targetPath)
      assert.ok(targetIndex >= 0, `${id} did not match ${query}`)
      const currentIndex = ctx.controller.state.sessions.findIndex((item) => item.path === ctx.controller.state.selectedPath)
      for (let i = currentIndex; i < targetIndex; i++) ctx.app.press("down")
      await pump(ctx.app, 30)
      const lines = ctx.app.screen()
      const screen = lines.join("\n")
      assert.ok(lines.every((line) => widthOf(line) <= size.columns), `${size.columns}x${size.rows} overflow:\n${screen}`)
      const matchLine = lines.find((line) => /^\s*Match\s{2,}/.test(line))
      assert.ok(matchLine, `${id} ${query}: missing Match line at ${size.columns}x${size.rows}:\n${screen}`)
      assert.ok(
        matchLine.toLowerCase().includes("needle"),
        `${id} ${query}: match clipped from Match line at ${size.columns}x${size.rows}:\n${screen}`,
      )
    }
  }
})

test("N4 · a match after 4000 turns opens with context and partial coverage is explicit", async () => {
  const fixture = makeFixture()
  const piSource = fixture.sources[0]!.path
  const turns: TurnSpec[] = []
  for (let i = 0; i < 4205; i++) {
    turns.push({
      role: i % 2 === 0 ? "user" : "assistant",
      text:
        i === 4100
          ? "far_marker needle evidence after four thousand turns"
          : `background turn ${i} without the target`,
    })
  }
  const big = piFile(
    piSource,
    "n4-big",
    path.join(fixture.root, "work", "huge"),
    isoAt(0, 9, 5),
    turns,
    { title: "Huge session beyond the old prefix" },
  )
  fixture.backend.bySource[piSource] = [...(fixture.backend.bySource[piSource] ?? []), big]
  const ctx = makeApp(fixture, { columns: 80, rows: 24 })
  await start(ctx)
  ctx.app.type("far_marker")
  await waitUntil(
    () =>
      ctx.controller.state.selectedPath === big.path &&
      ctx.controller.state.turnsPath === big.path &&
      !ctx.controller.state.turnsLoading &&
      ctx.controller.state.turnsPartial,
  )
  ctx.app.settle()
  assert.equal(ctx.controller.state.turnsTotal, 4205)
  assert.equal(ctx.controller.state.turnsTotalMatches, 1)
  assert.ok(ctx.controller.state.turns.length < 50)
  const lines = ctx.app.screen()
  const screen = lines.join("\n")
  assert.ok(lines.every((line) => widthOf(line) <= 80), screen)
  assert.match(screen, /Partial/)
  assert.match(screen, /4205/)
  assert.match(screen, /4205 messages/)
  const matchLine = lines.find((line) => /^\s*Match\s{2,}/.test(line))
  assert.ok(matchLine && matchLine.includes("far_marker"), `match missing:\n${screen}`)
  assert.doesNotMatch(screen, /Partial 7 of 7/)

  ctx.app.press("enter")
  await pump(ctx.app)
  const inspectScreen = screenText(ctx.app)
  assert.match(inspectScreen, /Partial \d+ of 4205 turns/)
  assert.match(inspectScreen, /far_marker needle evidence after four thousand turns/)
  assert.match(inspectScreen, /turn 4098|turn 4099|turn 4101|turn 4102/)
  assert.match(inspectScreen, /Match 1 of 1/)
})

test("N4 · navigating away cancels an obsolete match-aware read", async () => {
  const fixture = makeFixture()
  const piSource = fixture.sources[0]!.path
  const turns: TurnSpec[] = []
  for (let i = 0; i < 4205; i++) {
    turns.push({
      role: i % 2 === 0 ? "user" : "assistant",
      text: i === 4100 ? "cancel_marker unique evidence" : `background turn ${i}`,
    })
  }
  const big = piFile(
    piSource,
    "n4-cancel",
    path.join(fixture.root, "work", "huge"),
    isoAt(0, 9, 6),
    turns,
    { title: "Cancelled huge session" },
  )
  fixture.backend.bySource[piSource] = [...(fixture.backend.bySource[piSource] ?? []), big]
  const originalRead = fixture.backend.readSession.bind(fixture.backend)
  let cancelled = false
  fixture.backend.readSession = async (session, query = "", options) => {
    if (session.id !== big.id) return originalRead(session, query, options)
    await new Promise((resolve) => setTimeout(resolve, 15))
    return readVisibleTurns(session.path, session.format, {
      query,
      shouldCancel: () => {
        const stop = options?.shouldCancel?.() === true
        if (stop) cancelled = true
        return stop
      },
    })
  }
  const ctx = makeApp(fixture, { columns: 80, rows: 24 })
  await start(ctx)
  ctx.app.type("cancel_marker")
  await new Promise((resolve) => setTimeout(resolve, 5))
  ctx.app.press("escape") // clear query / select another session while big read is pending
  await pump(ctx.app, 40)
  assert.equal(cancelled, true, "obsolete read was not cancelled")
  assert.notEqual(ctx.controller.state.turnsPath, big.path)
  assert.equal(ctx.controller.state.turnsPartial, false)
})

test("N5 · date grouping and recency prefer recorded last_activity_at with safe fallbacks", async () => {
  const fixture = makeFixture()
  const piSource = fixture.sources[0]!.path
  const claudeSource = fixture.sources[1]!.path
  const sameMtime = new Date(2026, 11, 16, 9, 0).toISOString()
  const old = piFile(
    piSource,
    "n5-old",
    path.join(fixture.root, "work", "dates"),
    sameMtime,
    [{ role: "user", text: "Old recorded conversation." }],
    { title: "Recorded old session" },
  )
  old.last_activity_at = new Date(2026, 11, 3, 9, 0).toISOString()
  const today = piFile(
    piSource,
    "n5-today",
    path.join(fixture.root, "work", "dates"),
    sameMtime,
    [{ role: "user", text: "Today recorded conversation." }],
    { title: "Recorded today boundary" },
  )
  today.last_activity_at = new Date(2026, 11, 16, 0, 1).toISOString()
  const yesterday = piFile(
    piSource,
    "n5-yesterday",
    path.join(fixture.root, "work", "dates"),
    sameMtime,
    [{ role: "user", text: "Yesterday recorded conversation." }],
    { title: "Recorded yesterday boundary" },
  )
  yesterday.last_activity_at = new Date(2026, 11, 15, 23, 59).toISOString()
  const malformed = piFile(
    piSource,
    "n5-malformed",
    path.join(fixture.root, "work", "dates"),
    new Date(2026, 11, 14, 12, 0).toISOString(),
    [{ role: "user", text: "Malformed activity timestamp." }],
    { title: "Malformed activity falls back" },
  )
  malformed.last_activity_at = "not-a-timestamp"
  const missing = piFile(
    piSource,
    "n5-missing",
    path.join(fixture.root, "work", "dates"),
    sameMtime,
    [{ role: "user", text: "Missing timestamps fall back to file mtime." }],
    { title: "Missing timestamps session" },
  )
  missing.updated_at = null
  missing.last_activity_at = null
  const fileTime = new Date(2026, 11, 10, 8, 15)
  fs.utimesSync(missing.path, fileTime, fileTime)
  fixture.backend.bySource[piSource] = [old, today, yesterday, malformed, missing]
  fixture.backend.bySource[claudeSource] = []
  const ctx = makeApp(fixture, { columns: 80, rows: 24 })
  await start(ctx)
  const screen = screenText(ctx.app)
  const idx = (text: string) => screen.indexOf(text)
  assert.ok(idx("Today") >= 0 && idx("Recorded today boundary") > idx("Today"))
  assert.ok(idx("Yesterday") > idx("Recorded today boundary"))
  assert.ok(idx("Recorded yesterday boundary") > idx("Yesterday"))
  assert.ok(idx("Dec 14") > idx("Recorded yesterday boundary"))
  assert.ok(idx("Malformed activity falls back") > idx("Dec 14"))
  assert.ok(idx("Dec 10") > idx("Malformed activity falls back"))
  assert.ok(idx("Missing timestamps session") > idx("Dec 10"))
  assert.ok(idx("Dec 3") > idx("Missing timestamps session"))
  assert.ok(idx("Recorded old session") > idx("Dec 3"))
  // Same file mtime does not drag the old conversation into Today.
  const todaySection = screen.slice(idx("Today"), idx("Yesterday"))
  assert.ok(!todaySection.includes("Recorded old session"))
  assert.match(screen, /00:01 · pi/)
  assert.match(screen, /23:59 · pi/)
  assert.match(screen, /08:15 · pi/)
})

test("N6 · failed background refresh shows persistent stale source, offers Ctrl+L retry and clears on recovery/removal", async () => {
  const fixture = makeFixture()
  const ctx = makeApp(fixture, { columns: 100, rows: 28 })
  await start(ctx)
  fixture.backend.refreshErrorValues[fixture.sources[0]!.path] = "source unavailable"
  await ctx.controller.refresh()
  await pump(ctx.app)
  let screen = screenText(ctx.app)
  assert.match(screen, /Stale:/)
  assert.match(screen, /pi: source unavailable/)
  assert.match(screen, /Ctrl\+L retry/)
  assert.match(screen, /Recover migration lock timeout/)
  assert.match(screen, /Investigate billing migration lock/)

  // Warning persists while the source remains stale, including across query edits.
  ctx.app.type("migration lock")
  await pump(ctx.app)
  assert.match(screenText(ctx.app), /Stale:/)
  assert.match(screenText(ctx.app), /Ctrl\+L retry/)
  ctx.app.press("escape")
  await pump(ctx.app)
  assert.match(screenText(ctx.app), /Stale:/)

  // Ctrl+L retries the stale source; recovery clears the warning.
  fixture.backend.reloaded = []
  delete fixture.backend.refreshErrorValues[fixture.sources[0]!.path]
  ctx.app.press("ctrl+l")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.ok(fixture.backend.reloaded.includes(fixture.sources[0]!.path))
  assert.doesNotMatch(screen, /Stale:/)
  assert.match(screen, /Catalog refreshed/)

  // Re-stale then remove the source: warning clears and source is forgotten.
  fixture.backend.refreshErrorValues[fixture.sources[0]!.path] = "source unavailable"
  await ctx.controller.refresh()
  await pump(ctx.app)
  assert.match(screenText(ctx.app), /Stale:/)
  ctx.app.press("f3")
  ctx.app.settle()
  ctx.app.press("down")
  ctx.app.press("enter")
  ctx.app.settle()
  ctx.app.press("enter")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.doesNotMatch(screen, /Stale:/)
  assert.equal(ctx.controller.state.sources.length, 1)
  assert.match(screen, /Investigate billing migration lock/)
})

test("N4b · oversized-record partial coverage is labelled separately from malformed lines", async () => {
  const fixture = makeFixture()
  const piSource = fixture.sources[0]!.path
  const session = piFile(
    piSource,
    "oversized",
    path.join(fixture.root, "work", "oversized"),
    isoAt(0, 8, 30),
    [{ role: "user", text: "before" }],
    { title: "Oversized record fixture" },
  )
  fixture.backend.bySource[piSource] = [...(fixture.backend.bySource[piSource] ?? []), session]
  fixture.backend.readOverrides[session.path] = {
    supported: true,
    coverage: "partial",
    totalTurns: 2,
    totalMatches: 1,
    malformed: 0,
    oversized: 1,
    messageCount: 2,
    query: "after",
    turns: [
      { id: "before", role: "user", speaker: "You", text: "before" },
      { id: "after", role: "user", speaker: "You", text: "after needle" },
    ],
  }
  const ctx = makeApp(fixture, { columns: 80, rows: 24 })
  await start(ctx)
  ctx.app.type("oversized")
  await pump(ctx.app)
  let screen = screenText(ctx.app)
  assert.match(screen, /Partial/)
  assert.match(screen, /oversized skipped/)
  assert.doesNotMatch(screen, /malformed line/)
  ctx.app.press("enter")
  await pump(ctx.app)
  screen = screenText(ctx.app)
  assert.match(screen, /Partial 2 of 2 turns/)
  assert.match(screen, /oversized line skipped/)
  assert.doesNotMatch(screen, /malformed line/)
})
