#!/usr/bin/env node
// Deterministic terminal captures with synthetic sessions and a fixed clock.
// Run from tui/: TZ=UTC node scripts/capture.ts
import { createTestApp } from "tui"
import type { Backend, MoveResult, RenameResult, SessionInfo, SessionRead } from "../src/backend.ts"
import { filterSessionList } from "../src/query.ts"
import { buildTui } from "../src/ui.ts"

const FIXED_NOW = new Date(2026, 11, 16, 10, 0, 0).getTime()
const migration: SessionInfo = {
  format: "pi",
  id: "migration",
  title: "Recover migration after timeout",
  cwd: "/work/shop",
  path: "/src/pi/migration.jsonl",
  updated_at: "2026-12-16T09:36:00Z",
  source: "pi",
  sourcePath: "/src/pi",
  message_count: 5,
  search_text: "recover migration after timeout | the migration lock timed out again what fixed it last week | migration completed in 4 minutes with no lock timeout | great ship it | work shop",
}
const billing: SessionInfo = {
  format: "claude-code",
  id: "billing",
  title: "Investigate billing migration lock",
  cwd: "/work/billing",
  path: "/src/claude/billing.jsonl",
  updated_at: "2026-12-16T08:40:00Z",
  source: "claude",
  sourcePath: "/src/claude",
  message_count: 3,
  search_text: "investigate billing migration lock | check the billing migration lock settings | the billing migration uses a shorter lock nothing to change | work billing",
}
const retry: SessionInfo = {
  format: "codex",
  id: "retry",
  title: "Retry the database backfill",
  cwd: "/work/shop",
  path: "/src/codex/retry.jsonl",
  updated_at: "2026-12-14T17:12:00Z",
  source: "codex",
  sourcePath: "/src/codex",
  message_count: 2,
  search_text: "retry the database backfill | can we retry the database backfill | running in smaller chunks | work shop",
}
const reads = new Map<string, SessionRead>([
  [
    migration.path,
    {
      supported: true,
      messageCount: 5,
      turns: [
        { id: "u1", role: "user", speaker: "You", text: "The migration lock timed out again on the December migration. What finally fixed this last week?" },
        { id: "a1", role: "assistant", speaker: "Assistant", text: "Raising the lock timeout would not have helped. The fix is to split it into chunks of 1000 so the lock is released between chunks." },
        { id: "t1", role: "tool", speaker: "Tool", text: "", tool: "bash" },
        { id: "a2", role: "assistant", speaker: "Assistant", text: "Migration completed in 4 minutes with the chunked backfill and no lock timeout." },
        { id: "u2", role: "user", speaker: "You", text: "Great, ship it." },
      ],
    },
  ],
  [
    billing.path,
    {
      supported: true,
      messageCount: 3,
      turns: [
        { id: "u1", role: "user", speaker: "You", text: "Check the billing migration lock settings." },
        { id: "a1", role: "assistant", speaker: "Assistant", text: "The billing migration uses a shorter lock; nothing to change." },
      ],
    },
  ],
  [
    retry.path,
    {
      supported: true,
      messageCount: 2,
      turns: [
        { id: "u1", role: "user", speaker: "You", text: "Can we retry the database backfill?" },
        { id: "a1", role: "assistant", speaker: "Assistant", text: "Running in smaller chunks." },
      ],
    },
  ],
])
const all = [migration, billing, retry]
class FakeBackend implements Backend {
  async listSessions(source: string, query: string): Promise<SessionInfo[]> {
    return filterSessionList(all.filter((s) => s.sourcePath === source), query)
  }
  async allSessions(source: string): Promise<SessionInfo[]> {
    return all.filter((s) => s.sourcePath === source)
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

const sizes: Array<[number, number]> = [
  [48, 10],
  [64, 16],
  [80, 24],
  [119, 30],
  [120, 30],
  [130, 32],
]
for (const [columns, rows] of sizes) {
  const controller = buildTui({
    sources: [
      { name: "pi", path: "/src/pi" },
      { name: "claude", path: "/src/claude" },
      { name: "codex", path: "/src/codex" },
    ],
    dest: "/tmp/out",
    backend: new FakeBackend(),
    debounceMs: 0,
    now: () => FIXED_NOW,
    startupCwd: "/work/shop",
    onQuit: () => {},
    onSave: () => {},
    validateDirectory: () => null,
  })
  const app = createTestApp({ ...controller.options, columns, rows })
  controller.setFocus((id) => app.focus(id))
  await controller.refresh()
  app.settle()
  await new Promise((resolve) => setTimeout(resolve, 15))
  app.settle()
  console.log(`\n===== ${columns}x${rows} =====`)
  console.log(app.screen().join("\n"))
}

// Query + inspect capture at 80x24 and 130x32.
for (const [columns, rows] of [[80, 24], [130, 32]] as Array<[number, number]>) {
  const controller = buildTui({
    sources: [
      { name: "pi", path: "/src/pi" },
      { name: "claude", path: "/src/claude" },
      { name: "codex", path: "/src/codex" },
    ],
    dest: "/tmp/out",
    backend: new FakeBackend(),
    debounceMs: 0,
    now: () => FIXED_NOW,
    startupCwd: "/work/shop",
    onQuit: () => {},
    onSave: () => {},
    validateDirectory: () => null,
  })
  const app = createTestApp({ ...controller.options, columns, rows })
  controller.setFocus((id) => app.focus(id))
  await controller.refresh()
  app.settle()
  await new Promise((resolve) => setTimeout(resolve, 15))
  app.settle()
  app.type("migration lock")
  await new Promise((resolve) => setTimeout(resolve, 30))
  app.settle()
  console.log(`\n===== ${columns}x${rows} query =====`)
  console.log(app.screen().join("\n"))
  app.input("\r")
  app.settle()
  await new Promise((resolve) => setTimeout(resolve, 20))
  app.settle()
  console.log(`\n===== ${columns}x${rows} inspect =====`)
  console.log(app.screen().join("\n"))
}
