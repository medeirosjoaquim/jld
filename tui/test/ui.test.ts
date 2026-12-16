import assert from "node:assert/strict"
import test from "node:test"
import { createTestApp } from "tui"
import type { Backend, MoveResult, RenameResult, SessionInfo } from "../src/backend.ts"
import type { Source } from "../src/config.ts"
import { buildTui } from "../src/ui.ts"

const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 5))

const SOURCES: Source[] = [
  { name: "claude", path: "/src/claude" },
  { name: "pi", path: "/src/pi" },
]

class FakeBackend implements Backend {
  bySource: Record<string, SessionInfo[]> = {
    "/src/claude": [
      {
        format: "claude-code",
        id: "c1",
        title: "Migration lock",
        cwd: "/work/shop",
        model: "claude-sonnet-4",
        path: "/src/claude/c1.jsonl",
        updated_at: "2026-12-10T10:00:00Z",
      },
    ],
    "/src/pi": [
      {
        format: "pi",
        id: "p1",
        title: "Other session",
        cwd: "/work/other",
        path: "/src/pi/p1.jsonl",
        updated_at: "2026-12-09T10:00:00Z",
      },
    ],
    "/extra": [
      {
        format: "pi",
        id: "x1",
        title: "Extra session",
        cwd: "/work/extra",
        path: "/extra/x1.jsonl",
        updated_at: "2026-12-08T10:00:00Z",
      },
    ],
  }
  listCalls: Array<[string, string]> = []
  moved: Array<[string, string, string]> = []
  renamed: Array<[string, string]> = []

  async listSessions(source: string, query: string): Promise<SessionInfo[]> {
    this.listCalls.push([source, query])
    const needle = query.toLowerCase().trim()
    const sessions = this.bySource[source] ?? []
    if (!needle) return sessions
    return sessions.filter(
      (session) =>
        (session.title ?? "").toLowerCase().includes(needle) ||
        session.id.includes(needle) ||
        session.format.includes(needle),
    )
  }

  async moveSession(source: string, dest: string, session: SessionInfo): Promise<MoveResult> {
    this.moved.push([source, dest, session.path])
    return {
      sourceId: session.id,
      targetFormat: "pi",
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

interface Saved {
  sources: Source[]
  dest: string
}

function makeApp(
  backend: FakeBackend,
  opts: {
    dest?: string
    sources?: Source[]
    validateDirectory?: (value: string) => string | null
  } = {},
) {
  const saves: Saved[] = []
  const controller = buildTui({
    sources: opts.sources ?? SOURCES.map((source) => ({ ...source })),
    dest: opts.dest,
    backend,
    debounceMs: 0,
    onQuit: () => {},
    onSave: (config) => saves.push({ sources: config.sources, dest: config.dest }),
    validateDirectory: opts.validateDirectory ?? (() => null),
  })
  const app = createTestApp({ ...controller.options, columns: 120, rows: 30 })
  return { controller, app, saves }
}

async function openAll(app: ReturnType<typeof createTestApp>) {
  app.press("enter")
  await flush()
  app.settle()
}

test("sources screen lists all sessions and configured sources, opens and scopes searches", async () => {
  const backend = new FakeBackend()
  const { controller, app } = makeApp(backend)
  let screen = app.screen().join("\n")
  assert.match(screen, /sources\s+·\s+2 sources/)
  assert.match(screen, /<all sessions>/)
  assert.match(screen, /claude/)
  assert.match(screen, /\/src\/claude/)
  assert.match(screen, /pi/)
  assert.match(screen, /ctrl\+a add source/)
  assert.equal(backend.listCalls.length, 0)
  assert.equal(controller.state.screen, "sources")

  // <all sessions> searches every configured source.
  await openAll(app)
  screen = app.screen().join("\n")
  assert.match(screen, /scope <all sessions>/)
  assert.match(screen, /2 sessions/)
  assert.match(screen, /Migration lock/)
  assert.match(screen, /Other session/)
  assert.deepEqual(
    backend.listCalls.map(([source]) => source).sort(),
    ["/src/claude", "/src/pi"],
  )

  app.type("other")
  await flush()
  app.settle()
  screen = app.screen().join("\n")
  assert.equal(backend.listCalls.at(-2)?.[1], "other")
  assert.equal(backend.listCalls.at(-1)?.[1], "other")
  assert.match(screen, /1 session/)
  assert.match(screen, /Other session/)
  assert.doesNotMatch(screen, /Migration lock/)

  // Escape returns to sources; selecting a source scopes search to that directory only.
  app.press("escape")
  app.settle()
  assert.match(app.screen().join("\n"), /sources\s+·\s+2 sources/)
  app.press("down")
  app.press("enter")
  await flush()
  app.settle()
  screen = app.screen().join("\n")
  assert.match(screen, /scope claude/)
  assert.match(screen, /1 session/)
  assert.match(screen, /Migration lock/)
  assert.doesNotMatch(screen, /Other session/)
  assert.deepEqual(backend.listCalls.at(-1), ["/src/claude", ""])
})

test("add source supports add, duplicate and validation errors", async () => {
  const backend = new FakeBackend()
  const { controller, app, saves } = makeApp(backend, {
    validateDirectory: (value) => (value === "/missing" ? "/missing does not exist" : null),
  })
  app.press("a")
  assert.match(app.screen().join("\n"), /Add source/)
  app.type("/extra")
  app.press("enter")
  app.settle()
  let screen = app.screen().join("\n")
  assert.match(screen, /Added source extra/)
  assert.match(screen, /\/extra/)
  assert.equal(controller.state.sources.length, 3)
  assert.deepEqual(saves.at(-1)?.sources.map((source) => source.name), ["claude", "pi", "extra"])

  // Duplicate path stays in the dialog with an error.
  app.press("a")
  app.type("/extra")
  app.press("enter")
  app.settle()
  screen = app.screen().join("\n")
  assert.match(screen, /already in the list/)
  assert.match(screen, /Add source/)
  app.press("escape")
  app.settle()

  // Validation failure stays in the dialog with the message.
  app.press("a")
  app.type("/missing")
  app.press("enter")
  app.settle()
  screen = app.screen().join("\n")
  assert.match(screen, /\/missing does not exist/)
  assert.match(screen, /Add source/)
  app.press("escape")
  app.settle()
  assert.equal(controller.state.sources.length, 3)
})

test("remove source asks for confirmation, persists and never removes <all sessions>", async () => {
  const backend = new FakeBackend()
  const { controller, app, saves } = makeApp(backend)
  // Select claude (row 1 after <all sessions>) and remove it.
  app.press("down")
  app.press("x")
  let screen = app.screen().join("\n")
  assert.match(screen, /Remove source/)
  assert.match(screen, /Remove source "claude"\?/)
  app.press("enter")
  app.settle()
  screen = app.screen().join("\n")
  assert.match(screen, /Removed source claude/)
  assert.doesNotMatch(screen, /\/src\/claude/)
  assert.equal(controller.state.sources.length, 1)
  assert.deepEqual(saves.at(-1)?.sources.map((source) => source.name), ["pi"])

  // <all sessions> cannot be removed.
  app.press("x")
  app.settle()
  screen = app.screen().join("\n")
  assert.match(screen, /Select a source to remove/)
  assert.equal(controller.state.sources.length, 1)
})

test("sessions screen rename, move, edit, destination and copy work", async () => {
  const backend = new FakeBackend()
  const { controller, app } = makeApp(backend)
  await openAll(app)

  // Rename.
  app.press("ctrl+r")
  assert.match(app.screen().join("\n"), /Rename session/)
  app.type(" renamed")
  app.press("enter")
  await flush()
  app.settle()
  assert.deepEqual(backend.renamed, [["/src/claude/c1.jsonl", "Migration lock renamed"]])
  assert.match(app.screen().join("\n"), /Migration lock renamed/)

  // Move prompts for destination when unset, then calls jld with the session's source.
  app.press("ctrl+g")
  assert.match(app.screen().join("\n"), /Destination directory/)
  app.type("/out/pi")
  app.press("enter")
  await flush()
  app.settle()
  assert.deepEqual(backend.moved, [["/src/claude", "/out/pi", "/src/claude/c1.jsonl"]])
  let screen = app.screen().join("\n")
  assert.match(screen, /dest \/out\/pi/)
  assert.match(screen, /Wrote pi to \/out\/pi\/--work-shop--\/c1\.jsonl/)

  // Edit.
  const edited: string[] = []
  controller.setEditor((session) => {
    edited.push(session.path)
    return null
  })
  app.press("ctrl+o")
  await flush()
  app.settle()
  assert.deepEqual(edited, ["/src/claude/c1.jsonl"])
  assert.match(app.screen().join("\n"), /Edited \/src\/claude\/c1\.jsonl/)

  // Change destination and select/copy the second session.
  app.press("ctrl+t")
  assert.match(app.screen().join("\n"), /Destination directory/)
  app.type("2")
  app.press("enter")
  app.settle()
  assert.equal(controller.state.dest, "/out/pi2")
  app.press("down")
  app.settle()
  assert.equal(controller.state.selectedPath, "/src/pi/p1.jsonl")
  app.press("ctrl+y")
  app.settle()
  assert.deepEqual(app.copied(), ["/src/pi/p1.jsonl"])
  assert.match(app.screen().join("\n"), /Copied \/src\/pi\/p1\.jsonl/)
})

test("F1 opens contextual help and escape closes it; escape from sessions returns to sources", async () => {
  const backend = new FakeBackend()
  const { app } = makeApp(backend)
  app.press("f1")
  let screen = app.screen().join("\n")
  assert.match(screen, /Sources — keys/)
  assert.match(screen, /ctrl\+a \/ a add a source directory/)
  app.press("escape")
  app.settle()
  assert.doesNotMatch(app.screen().join("\n"), /Sources — keys/)

  await openAll(app)
  app.press("f1")
  screen = app.screen().join("\n")
  assert.match(screen, /Sessions — keys/)
  assert.match(screen, /ctrl\+g\s+move \/ convert/)
  app.press("escape")
  app.settle()
  // Escape closed the help dialog, still on sessions screen.
  assert.match(app.screen().join("\n"), /scope <all sessions>/)
  app.press("escape")
  app.settle()
  assert.match(app.screen().join("\n"), /sources\s+·\s+2 sources/)
})

test("a stale 'no sessions match' status clears once a search returns sessions", async () => {
  const backend = new FakeBackend()
  const { app } = makeApp(backend)
  await openAll(app)

  app.type("nope")
  await flush()
  app.settle()
  assert.match(app.screen().join("\n"), /No sessions match this search/)

  // Clearing the query returns sessions again; the old empty-result status must not linger.
  app.press("ctrl+u")
  await flush()
  app.settle()
  const screen = app.screen().join("\n")
  assert.match(screen, /2 sessions/)
  assert.match(screen, /Migration lock/)
  assert.doesNotMatch(screen, /No sessions match this search/)
})
