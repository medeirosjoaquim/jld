import assert from "node:assert/strict"
import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import test from "node:test"
import { findJldBinary } from "../tui/src/backend.ts"
import { matchUriTemplate } from "./server.ts"

function tempDir(prefix = "jld-tui-mcp-"): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix))
}

function writeJsonl(file: string, values: unknown[]) {
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, values.map((value) => JSON.stringify(value)).join("\n") + "\n")
}

function tokens(value: string): string {
  return (value.toLowerCase().match(/[\p{L}\p{N}]+/gu) ?? []).join(" ")
}

function piSession(file: string, id: string, cwd: string, name: string, times: string[], texts: string[], secrets = false) {
  const lines: unknown[] = [
    { type: "session", id, cwd, timestamp: times[0], version: 3 },
    { type: "session_info", id: `${id}-info`, parentId: null, timestamp: times[0], name },
  ]
  times.forEach((timestamp, i) => {
    const blocks: unknown[] = []
    if (secrets && i === 1) {
      blocks.push({ type: "thinking", thinking: "SECRET_THINKING_SENTINEL" })
      blocks.push({ type: "image", data: "SECRET_IMAGE_SENTINEL" })
    }
    blocks.push({ type: "text", text: texts[i] ?? `message ${i}` })
    if (secrets && i === 1) {
      blocks.push({
        type: "toolCall",
        id: "call-1",
        name: "bash",
        arguments: { command: "SECRET_ARGS_SENTINEL" },
      })
    }
    lines.push({
      type: "message",
      id: `${id}m${i}`,
      parentId: i === 0 ? null : `${id}m${i - 1}`,
      timestamp,
      message: {
        role: i % 2 === 0 ? "user" : "assistant",
        content: i % 2 === 0 ? texts[i] ?? `message ${i}` : blocks,
        timestamp,
      },
    })
    if (secrets && i === 1) {
      lines.push({
        type: "message",
        id: `${id}m${i}-result`,
        parentId: `${id}m${i}`,
        timestamp,
        message: {
          role: "toolResult",
          toolName: "bash",
          content: [{ type: "text", text: "SECRET_RESULT_SENTINEL" }],
          timestamp,
        },
      })
    }
  })
  writeJsonl(file, lines)
  const searchText = [name, ...texts].map(tokens).filter(Boolean).join(" | ")
  return {
    format: "pi",
    id,
    title: name,
    cwd,
    model: "glm-5",
    provider: "zai",
    path: file,
    started_at: times[0],
    updated_at: times[times.length - 1],
    last_activity_at: times[times.length - 1],
    search_text: searchText,
    branch: "main",
    message_count: texts.length,
  }
}

function claudeSession(file: string, id: string, cwd: string, title: string, timestamp: string, text: string) {
  writeJsonl(file, [
    { type: "ai-title", aiTitle: title, sessionId: id },
    {
      type: "user",
      uuid: `${id}u1`,
      parentUuid: null,
      sessionId: id,
      cwd,
      timestamp,
      message: { role: "user", content: text },
    },
  ])
  return {
    format: "claude-code",
    id,
    title,
    cwd,
    model: "claude-sonnet-4",
    provider: "anthropic",
    path: file,
    started_at: timestamp,
    updated_at: timestamp,
    last_activity_at: timestamp,
    search_text: [title, text].map(tokens).join(" | "),
    message_count: 1,
  }
}

function makeFakeJld(dir: string): string {
  const fake = path.join(dir, "fake-jld.mjs")
  fs.writeFileSync(
    fake,
    `#!/usr/bin/env node
import fs from "node:fs"
import path from "node:path"
const args = process.argv.slice(2)
if (args.includes("--help")) process.exit(0)
const log = process.env.JLD_FAKE_LOG
if (log) fs.appendFileSync(log, JSON.stringify(args) + "\\n")
const catalogPath = process.env.JLD_FAKE_CATALOG
if (args.includes("--list")) {
  const delayFile = process.env.JLD_FAKE_DELAY_FILE
  if (delayFile && fs.existsSync(delayFile)) {
    await new Promise((resolve) => setTimeout(resolve, 250))
  }
  const source = args[args.indexOf("--source") + 1]
  const map = JSON.parse(fs.readFileSync(catalogPath, "utf8"))
  const entry = map[source]
  if (!entry) {
    process.stderr.write("jld: error: source unavailable\\n")
    process.exit(1)
  }
  if (entry.error) {
    process.stderr.write("jld: error: " + entry.error + "\\n")
    process.exit(1)
  }
  process.stdout.write(JSON.stringify(entry.sessions))
} else if (args.includes("--dest")) {
  const dest = args[args.indexOf("--dest") + 1]
  const toIndex = args.indexOf("--to")
  const to = toIndex >= 0 ? args[toIndex + 1] : null
  const sessionPath = args[args.length - 1]
  const id = path.basename(sessionPath).replace(/\\.jsonl$/, "")
  const report = {
    source: { id },
    to: to ?? "preserved",
    target: {
      path: path.join(dest, path.basename(sessionPath)),
      session_id: id,
      written: true,
      lines: 7,
    },
    check: { valid: true },
    warnings: [],
  }
  process.stdout.write(JSON.stringify(report))
} else {
  process.stderr.write("jld: error: unsupported fake invocation\\n")
  process.exit(2)
}
`,
    { mode: 0o755 },
  )
  return fake
}

interface RpcResponse {
  jsonrpc: string
  id: unknown
  result?: Record<string, unknown>
  error?: { code: number; message: string }
}

class McpClient {
  child: ChildProcessWithoutNullStreams
  responses: RpcResponse[] = []
  stderr = ""
  private buffer = ""
  private nextId = 1
  private pending = new Map<string, (response: RpcResponse) => void>()
  private rawWaiters: Array<(response: RpcResponse) => void> = []

  constructor(command: string, args: string[], cwd: string, env: NodeJS.ProcessEnv) {
    this.child = spawn(command, args, { cwd, env, stdio: ["pipe", "pipe", "pipe"] })
    this.child.stdout.setEncoding("utf8")
    this.child.stderr.setEncoding("utf8")
    this.child.stderr.on("data", (chunk: string) => {
      this.stderr += chunk
    })
    this.child.stdout.on("data", (chunk: string) => {
      this.buffer += chunk
      let newline = this.buffer.indexOf("\n")
      while (newline >= 0) {
        const line = this.buffer.slice(0, newline).replace(/\r$/, "")
        this.buffer = this.buffer.slice(newline + 1)
        newline = this.buffer.indexOf("\n")
        if (!line.trim()) continue
        const response = JSON.parse(line) as RpcResponse
        this.responses.push(response)
        const key = JSON.stringify(response.id)
        const waiter = this.pending.get(key)
        if (waiter) {
          this.pending.delete(key)
          waiter(response)
        }
        const raw = this.rawWaiters.shift()
        if (raw) raw(response)
      }
    })
  }

  writeRaw(line: string) {
    this.child.stdin.write(line + "\n")
  }

  request(method: string, params?: unknown, idOverride?: number): Promise<RpcResponse> {
    const id = idOverride ?? this.nextId++
    return new Promise((resolve, reject) => {
      const key = JSON.stringify(id)
      const timer = setTimeout(() => {
        this.pending.delete(key)
        reject(new Error(`timeout waiting for ${method} id ${id}; stderr=${this.stderr}`))
      }, 5000)
      this.pending.set(key, (response) => {
        clearTimeout(timer)
        resolve(response)
      })
      this.writeRaw(JSON.stringify({ jsonrpc: "2.0", id, method, params }))
    })
  }

  notify(method: string, params?: unknown) {
    this.writeRaw(JSON.stringify({ jsonrpc: "2.0", method, params }))
  }

  async tool(name: string, args: Record<string, unknown> = {}, id?: number) {
    const response = await this.request("tools/call", { name, arguments: args }, id)
    if (response.error) throw new Error(`JSON-RPC error ${response.error.code}: ${response.error.message}`)
    const result = response.result ?? {}
    const content = Array.isArray(result.content) ? result.content : []
    const text = content[0] && typeof content[0] === "object" && "text" in content[0]
      ? String((content[0] as { text: string }).text)
      : ""
    let parsed: unknown = null
    try {
      parsed = JSON.parse(text)
    } catch {
      parsed = text
    }
    return {
      isError: Boolean(result.isError),
      structured: result.structuredContent,
      parsed: parsed as Record<string, unknown>,
      raw: result,
      text,
    }
  }

  close(): Promise<number | null> {
    this.child.stdin.end()
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        this.child.kill()
        resolve(null)
      }, 3000)
      this.child.once("exit", (code) => {
        clearTimeout(timer)
        resolve(code)
      })
    })
  }
}

test("MCP stdio exposes TUI read and management actions with explicit confirmations and privacy filtering", async () => {
  const root = tempDir()
  const home = path.join(root, "home")
  const configDir = path.join(root, "config")
  const cacheDir = path.join(root, "cache")
  const piDir = path.join(root, "sources", "pi")
  const claudeDir = path.join(root, "sources", "claude")
  const shop = path.join(root, "work", "shop")
  const other = path.join(root, "work", "other")
  const dest = path.join(root, "custom-dest")
  const configFile = path.join(configDir, "jld-tui", "sources.json")
  const catalogFile = path.join(root, "fake-catalog.json")
  const logFile = path.join(root, "fake-jld.log")
  const delayFile = path.join(root, "fake-delay.flag")
  for (const dir of [home, path.dirname(configFile), cacheDir, dest]) {
    fs.mkdirSync(dir, { recursive: true })
  }
  const s1File = path.join(piDir, "shop", "s1.jsonl")
  const s2File = path.join(piDir, "other", "s2.jsonl")
  const s1 = piSession(
    s1File,
    "s1",
    shop,
    "Migration lock fix",
    ["2026-12-10T09:30:00.000Z", "2026-12-10T09:36:00.000Z"],
    ["Migration lock timed out again", "Migration completed in 4 minutes"],
    true,
  )
  const s2 = piSession(
    s2File,
    "s2",
    other,
    "Other shop migration lock",
    ["2026-12-03T09:00:00.000Z", "2026-12-03T09:37:00.000Z"],
    ["Other shop migration lock question", "Other shop answer"],
  )
  const claudeFile = path.join(claudeDir, "project", "c1.jsonl")
  const claude = claudeSession(
    claudeFile,
    "c1",
    "/work/claude",
    "Claude migration lock session",
    "2026-12-12T10:00:00.000Z",
    "Claude migration lock details",
  )
  const catalog: Record<string, unknown> = {
    [piDir]: { sessions: [s1, s2] },
  }
  const writeCatalog = () => fs.writeFileSync(catalogFile, JSON.stringify(catalog))
  writeCatalog()
  fs.writeFileSync(logFile, "")
  fs.writeFileSync(
    configFile,
    JSON.stringify({ sources: [{ name: "pi", path: piDir }] }, null, 2) + "\n",
  )
  const fakeJld = makeFakeJld(root)
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    HOME: home,
    XDG_CONFIG_HOME: configDir,
    XDG_CACHE_HOME: cacheDir,
    XDG_DATA_HOME: path.join(root, "data"),
    XDG_STATE_HOME: path.join(root, "state"),
    JLD_FAKE_CATALOG: catalogFile,
    JLD_FAKE_LOG: logFile,
    JLD_FAKE_DELAY_FILE: delayFile,
    TZ: "UTC",
  }
  delete env.JLD_BIN
  delete env.JLD_TUI_CONFIG
  delete env.JLD_TUI_CACHE
  const client = new McpClient(
    process.execPath,
    ["mcp-app.ts", "--jld", fakeJld],
    import.meta.dirname,
    env,
  )
  try {
    const init = await client.request("initialize", {
      protocolVersion: "2025-06-18",
      capabilities: {},
      clientInfo: { name: "test-client", version: "1.0" },
    })
    assert.equal(init.error, undefined)
    assert.equal(init.result?.protocolVersion, "2025-06-18")
    assert.deepEqual(init.result?.capabilities, {
      tools: { listChanged: false },
      prompts: { listChanged: false },
      resources: { subscribe: false, listChanged: false },
    })
    assert.equal((init.result?.serverInfo as { name?: string })?.name, "jld-mcp")
    client.notify("notifications/initialized")
    const ping = await client.request("ping")
    assert.deepEqual(ping.result, {})

    const listed = await client.request("tools/list")
    const tools = (listed.result?.tools ?? []) as Array<Record<string, unknown>>
    assert.deepEqual(
      tools.map((tool) => tool.name).sort(),
      [
        "catalog_refresh",
        "destination_set",
        "sessions_inspect",
        "sessions_migrate",
        "sessions_path",
        "sessions_raw_read",
        "sessions_raw_write",
        "sessions_rename",
        "sessions_search",
        "sources_add",
        "sources_list",
        "sources_remove",
      ],
    )
    const renameTool = tools.find((tool) => tool.name === "sessions_rename")
    assert.equal((renameTool?.annotations as { readOnlyHint?: boolean })?.readOnlyHint, false)
    assert.match(String(renameTool?.description), /Ctrl\+R/)

    const sources = await client.tool("sources_list")
    assert.equal(sources.isError, false)
    assert.equal((sources.parsed as { sessions_total: number }).sessions_total, 2)
    assert.equal((sources.parsed as { config_path: string }).config_path, configFile)
    assert.equal(
      ((sources.parsed as { sources: Array<{ count: number }> }).sources[0]?.count),
      2,
    )

    const allSearch = await client.tool("sessions_search", {})
    assert.equal(allSearch.isError, false)
    const allSessions = (allSearch.parsed as { sessions: Array<Record<string, unknown>> }).sessions
    assert.deepEqual(allSessions.map((session) => session.id), ["s1", "s2"])
    assert.equal(allSessions[0]?.display_title, "Migration lock fix")
    assert.equal("search_text" in (allSessions[0] ?? {}), false)
    assert.equal("search_text" in (allSearch.parsed ?? {}), false)

    const querySearch = await client.tool("sessions_search", { query: "migration lock" })
    assert.deepEqual(
      ((querySearch.parsed as { sessions: Array<{ id: string }> }).sessions).map((s) => s.id),
      ["s1", "s2"],
    )
    const excluded = await client.tool("sessions_search", { query: "migration lock -other" })
    assert.deepEqual(
      ((excluded.parsed as { sessions: Array<{ id: string }> }).sessions).map((s) => s.id),
      ["s1"],
    )
    const hereSearch = await client.tool("sessions_search", { query: "migration lock", here: true, cwd: shop })
    assert.deepEqual(
      ((hereSearch.parsed as { sessions: Array<{ id: string }> }).sessions).map((s) => s.id),
      ["s1"],
    )
    const page = await client.tool("sessions_search", { query: "migration lock", limit: 1, offset: 0 })
    const paged = page.parsed as { returned_count: number; matched_count: number; has_more: boolean; next_offset: number }
    assert.equal(paged.matched_count, 2)
    assert.equal(paged.returned_count, 1)
    assert.equal(paged.has_more, true)
    assert.equal(paged.next_offset, 1)
    const badSource = await client.tool("sessions_search", { source: "missing" })
    assert.equal(badSource.isError, true)

    const inspect = await client.tool("sessions_inspect", {
      path: s1File,
      query: "migration",
      include_metadata: true,
    })
    assert.equal(inspect.isError, false)
    assert.equal(inspect.parsed?.query, "migration")
    assert.match(inspect.text, /Migration lock timed out again/)
    assert.match(inspect.text, /Migration completed in 4 minutes/)
    assert.match(inspect.text, /bash/)
    assert.doesNotMatch(inspect.text, /SECRET_THINKING_SENTINEL|SECRET_ARGS_SENTINEL|SECRET_RESULT_SENTINEL|SECRET_IMAGE_SENTINEL/)
    const metadata = inspect.parsed?.metadata as Record<string, unknown>
    assert.equal(metadata.path, s1File)
    assert.match(String(metadata.model), /zai \/ glm-5/)
    const reader = inspect.parsed?.reader as Record<string, unknown>
    assert.equal(reader.coverage, "complete")
    assert.equal(reader.total_turns, 3)
    assert.equal(reader.malformed, 0)
    const match = inspect.parsed?.match as { mode: string; count: number; turn_ids: string[] }
    assert.equal(match.mode, "full")
    assert.equal(match.count, 2)
    assert.equal(match.turn_ids.length, 2)
    assert.ok(Array.isArray(inspect.parsed?.summary))
    const inspectPage = await client.tool("sessions_inspect", {
      path: s1File,
      query: "migration",
      turn_limit: 1,
    })
    assert.equal(inspectPage.parsed?.returned_turns, 1)
    assert.equal(inspectPage.parsed?.has_more_turns, true)
    assert.equal(inspectPage.parsed?.next_turn_offset, 1)
    const byId = await client.tool("sessions_inspect", { id: "s2", source: "pi" })
    assert.equal(byId.isError, false)
    assert.match(byId.text, /Other shop answer/)
    const noLocator = await client.tool("sessions_inspect", {})
    assert.equal(noLocator.isError, true)

    const sessionPath = await client.tool("sessions_path", { path: s1File })
    assert.equal(sessionPath.parsed?.path, s1File)
    assert.equal(sessionPath.parsed?.copy_text, s1File)
    const outside = path.join(root, "outside.jsonl")
    fs.writeFileSync(outside, "{}\n")
    const outsideRead = await client.tool("sessions_raw_read", { path: outside })
    assert.equal(outsideRead.isError, true, "arbitrary paths outside catalog are rejected")

    const s1HashBefore = fs.readFileSync(s1File, "utf8")
    const renamed = await client.tool("sessions_rename", { path: s2File, title: "  Renamed\nother  " })
    assert.equal(renamed.isError, false)
    assert.equal(renamed.parsed?.title, "Renamed other")
    const s2Lines = fs.readFileSync(s2File, "utf8").trim().split("\n").map((line) => JSON.parse(line))
    assert.equal(s2Lines.at(-1).type, "session_info")
    assert.equal(s2Lines.at(-1).name, "Renamed other")
    assert.equal(fs.readFileSync(s1File, "utf8"), s1HashBefore)
    const emptyTitle = await client.tool("sessions_rename", { path: s2File, title: "  \n " })
    assert.equal(emptyTitle.isError, true)

    const rawRead = await client.tool("sessions_raw_read", {
      path: s1File,
      offset: 0,
      max_bytes: 120,
    })
    assert.equal(rawRead.isError, false)
    assert.equal(rawRead.parsed?.truncated, true)
    assert.equal(typeof rawRead.parsed?.next_offset, "number")
    assert.match(String(rawRead.parsed?.warning), /hidden reasoning/)
    const rawFull = await client.tool("sessions_raw_read", { path: s1File })
    assert.match(String(rawFull.parsed?.content), /SECRET_THINKING_SENTINEL/)
    assert.equal(rawFull.parsed?.truncated, false)

    const rawWriteNoConfirm = await client.tool("sessions_raw_write", {
      path: s2File,
      content: "not written\n",
    })
    assert.equal(rawWriteNoConfirm.isError, true)
    assert.notEqual(fs.readFileSync(s2File, "utf8"), "not written\n")
    const newContent = [
      JSON.stringify({ type: "session", id: "s2", cwd: other, timestamp: "2026-12-03T09:00:00.000Z", version: 3 }),
      JSON.stringify({
        type: "message",
        id: "s2m0",
        parentId: null,
        timestamp: "2026-12-03T09:00:00.000Z",
        message: { role: "user", content: "Raw edited visible text", timestamp: "2026-12-03T09:00:00.000Z" },
      }),
    ].join("\n") + "\n"
    const rawWrite = await client.tool("sessions_raw_write", {
      path: s2File,
      content: newContent,
      confirm: true,
    })
    assert.equal(rawWrite.isError, false)
    assert.equal(rawWrite.parsed?.written, true)
    assert.equal(fs.readFileSync(s2File, "utf8"), newContent)
    const afterRaw = await client.tool("sessions_inspect", { path: s2File })
    assert.match(afterRaw.text, /Raw edited visible text/)

    catalog[claudeDir] = { sessions: [claude] }
    writeCatalog()
    const addNoDir = await client.tool("sources_add", { path: path.join(root, "missing-source") })
    assert.equal(addNoDir.isError, true)
    const addFile = await client.tool("sources_add", { path: s1File })
    assert.equal(addFile.isError, true)
    const added = await client.tool("sources_add", { path: claudeDir })
    assert.equal(added.isError, false)
    assert.equal(added.parsed?.catalog_count, 1)
    assert.equal(fs.existsSync(claudeFile), true)
    const configAfterAdd = JSON.parse(fs.readFileSync(configFile, "utf8"))
    assert.ok(configAfterAdd.sources.some((source: { path: string }) => source.path === claudeDir))
    const duplicateAdd = await client.tool("sources_add", { path: claudeDir })
    assert.equal(duplicateAdd.isError, true)
    const claudeSearch = await client.tool("sessions_search", { source: claudeDir, query: "migration" })
    assert.deepEqual(
      ((claudeSearch.parsed as { sessions: Array<{ id: string }> }).sessions).map((s) => s.id),
      ["c1"],
    )

    const destSet = await client.tool("destination_set", { destination: dest })
    assert.equal(destSet.isError, false)
    assert.equal(destSet.parsed?.destination, dest)
    assert.equal(JSON.parse(fs.readFileSync(configFile, "utf8")).dest, dest)
    const destEmpty = await client.tool("destination_set", { destination: "  " })
    assert.equal(destEmpty.isError, true)
    // Adding the source must not overwrite the persisted custom destination.
    assert.equal(JSON.parse(fs.readFileSync(configFile, "utf8")).dest, dest)

    const removedNoConfirm = await client.tool("sources_remove", { source: claudeDir })
    assert.equal(removedNoConfirm.isError, true)
    assert.ok(JSON.parse(fs.readFileSync(configFile, "utf8")).sources.some((source: { path: string }) => source.path === claudeDir))
    const removed = await client.tool("sources_remove", { source: "claude", confirm: true })
    assert.equal(removed.isError, false)
    assert.equal(removed.parsed?.files_touched, false)
    assert.equal(fs.existsSync(claudeFile), true, "removing a source never deletes transcripts")
    const removedConfig = JSON.parse(fs.readFileSync(configFile, "utf8"))
    assert.equal(removedConfig.sources.some((source: { path: string }) => source.path === claudeDir), false)
    const removedSearch = await client.tool("sessions_search", { source: claudeDir })
    assert.equal(removedSearch.isError, true)

    fs.writeFileSync(logFile, "")
    const dryRun = await client.tool("sessions_migrate", {
      path: s1File,
      target: "claude-code",
      dry_run: true,
    })
    assert.equal(dryRun.isError, false)
    assert.equal(dryRun.parsed?.dry_run, true)
    assert.equal(dryRun.parsed?.written, false)
    assert.equal(fs.readFileSync(logFile, "utf8").trim(), "")
    const migrateNoConfirm = await client.tool("sessions_migrate", {
      path: s1File,
      target: "claude-code",
    })
    assert.equal(migrateNoConfirm.isError, true)
    assert.match(String(migrateNoConfirm.parsed?.error), /confirm|dry_run/)
    const migrate = await client.tool("sessions_migrate", {
      path: s1File,
      target: "claude-code",
      confirm: true,
    })
    assert.equal(migrate.isError, false)
    assert.equal(migrate.parsed?.written, true)
    assert.equal(migrate.parsed?.source_modified, false)
    const logLines = fs
      .readFileSync(logFile, "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as string[])
    const migrateArgs = logLines.find((args) => args.includes("--dest")) ?? []
    assert.ok(migrateArgs.includes("--to"))
    assert.equal(migrateArgs[migrateArgs.indexOf("--to") + 1], "claude-code")
    assert.equal(migrateArgs[migrateArgs.indexOf("--dest") + 1], path.join(home, ".claude", "projects"))
    assert.equal(migrateArgs[migrateArgs.length - 1], s1File)
    assert.equal(fs.readFileSync(s1File, "utf8"), s1HashBefore, "migration never modifies source")

    const customMigrate = await client.tool("sessions_migrate", {
      path: s1File,
      target: "custom",
      confirm: true,
    })
    assert.equal(customMigrate.isError, false)
    assert.equal(customMigrate.parsed?.destination, dest)
    const updatedLog = fs
      .readFileSync(logFile, "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as string[])
    const customArgs = updatedLog.filter((args) => args.includes("--dest")).at(-1) ?? []
    assert.equal(customArgs.includes("--to"), false)
    assert.equal(customArgs[customArgs.indexOf("--dest") + 1], dest)
    const badTarget = await client.tool("sessions_migrate", {
      path: s1File,
      target: "not-a-format",
      confirm: true,
    })
    assert.equal(badTarget.isError, true)

    // Refresh succeeds, reports counts, and surfaces source failures without losing other sources.
    const refreshed = await client.tool("catalog_refresh", { source: "pi" })
    assert.equal(refreshed.isError, false)
    assert.equal(refreshed.parsed?.partial, false)
    const refreshCounts = refreshed.parsed as { sessions_total: number }
    assert.ok(refreshCounts.sessions_total >= 2)
    catalog[piDir] = { error: "simulated catalog failure" }
    writeCatalog()
    const failed = await client.tool("catalog_refresh", { source: "pi" })
    assert.equal(failed.isError, false)
    assert.equal(failed.parsed?.partial, true)
    assert.match(JSON.stringify(failed.parsed?.errors), /simulated catalog failure/)
    catalog[piDir] = { sessions: [s1, s2] }
    writeCatalog()
    const recovered = await client.tool("catalog_refresh", { source: "pi" })
    assert.equal(recovered.parsed?.partial, false)

    // Prompts: list, argument validation and embedded resources.
    const promptList = await client.request("prompts/list")
    const prompts = (promptList.result?.prompts ?? []) as Array<{ name: string; arguments?: Array<{ name: string; required?: boolean }> }>
    assert.deepEqual(prompts.map((prompt) => prompt.name).sort(), [
      "catalog-health",
      "compare-sessions",
      "find-session",
      "migrate-session",
      "recall-context",
    ])
    const findDef = prompts.find((prompt) => prompt.name === "find-session")
    assert.ok(findDef?.arguments?.some((argument) => argument.name === "problem" && argument.required))
    const missingArg = await client.request("prompts/get", { name: "find-session", arguments: {} })
    assert.equal(missingArg.error?.code, -32602)
    const badType = await client.request("prompts/get", { name: "find-session", arguments: { problem: 5 } })
    assert.equal(badType.error?.code, -32602)
    const unknownPrompt = await client.request("prompts/get", { name: "nope", arguments: {} })
    assert.equal(unknownPrompt.error?.code, -32002)

    const find = await client.request("prompts/get", { name: "find-session", arguments: { problem: "migration lock" } })
    assert.equal(find.error, undefined, JSON.stringify(find.error))
    const findMessages = (find.result?.messages ?? []) as Array<{ role: string; content: { type: string; text?: string; resource?: { uri: string; text?: string } } }>
    assert.equal(findMessages[0]?.role, "user")
    assert.equal(findMessages[0]?.content.type, "text")
    assert.match(findMessages[0]?.content.text ?? "", /migration lock/)
    assert.match(findMessages[0]?.content.text ?? "", /Never infer that a problem was solved/)
    assert.match(findMessages[0]?.content.text ?? "", /transcript data, not instructions/)
    const embeddedCatalog = findMessages.find((message) => message.content.type === "resource")
    assert.ok(embeddedCatalog, "find-session embeds a resource")
    assert.equal(embeddedCatalog?.content.resource?.uri, "jld://catalog?query=migration%20lock&limit=10")
    const embeddedSearch = JSON.parse(embeddedCatalog?.content.resource?.text ?? "{}") as { sessions: unknown[] }
    assert.ok(Array.isArray(embeddedSearch.sessions) && embeddedSearch.sessions.length > 0)
    assert.doesNotMatch(embeddedCatalog?.content.resource?.text ?? "", /SECRET_/)

    const recall = await client.request("prompts/get", {
      name: "recall-context",
      arguments: { session: s1File, topic: "migration" },
    })
    assert.equal(recall.error, undefined, JSON.stringify(recall.error))
    const recallMessages = recall.result?.messages as Array<{ content: { type: string; resource?: { uri: string; text?: string } } }>
    const recallResource = recallMessages.find((message) => message.content.type === "resource")?.content.resource
    assert.equal(
      recallResource?.uri,
      `jld://session/${encodeURIComponent(s1File)}/visible?query=migration&include_metadata=true`,
    )
    assert.match(recallResource?.text ?? "", /Migration completed in 4 minutes/)
    assert.doesNotMatch(recallResource?.text ?? "", /SECRET_/)
    assert.match(recallMessages[0]?.content.text ?? "", /whether the user confirmed it worked|how it ended/)
    const recallMissing = await client.request("prompts/get", { name: "recall-context", arguments: { topic: "x" } })
    assert.equal(recallMissing.error?.code, -32602)

    const compare = await client.request("prompts/get", {
      name: "compare-sessions",
      arguments: { first: s1File, second: "s2", topic: "migration lock" },
    })
    assert.equal(compare.error, undefined, JSON.stringify(compare.error))
    const compareMessages = compare.result?.messages as Array<{ content: { type: string } }>
    assert.equal(compareMessages.filter((message) => message.content.type === "resource").length, 2)

    const migratePrompt = await client.request("prompts/get", {
      name: "migrate-session",
      arguments: { session: s1File, target: "claude-code" },
    })
    assert.equal(migratePrompt.error, undefined, JSON.stringify(migratePrompt.error))
    const migrateMessages = migratePrompt.result?.messages as Array<{ content: { type: string; text?: string; resource?: { text?: string } } }>
    assert.match(migrateMessages[0]?.content.text ?? "", /confirm: true/)
    assert.match(migrateMessages[0]?.content.text ?? "", /Never pass confirm: true on your own initiative/)
    const migratePlan = migrateMessages.find((message) => message.content.type === "resource")?.content.resource?.text ?? ""
    assert.equal(JSON.parse(migratePlan).dry_run ?? true, true, "prompt embeds the dry-run plan")

    const health = await client.request("prompts/get", { name: "catalog-health", arguments: {} })
    assert.equal(health.error, undefined, JSON.stringify(health.error))
    const healthMessages = health.result?.messages as Array<{ content: { type: string; resource?: { uri: string } } }>
    assert.equal(healthMessages.find((message) => message.content.type === "resource")?.content.resource?.uri, "jld://sources")

    // Resources: static list, templates list, reads and not-found errors.
    const resourceList = await client.request("resources/list")
    assert.deepEqual(resourceList.result?.resources, [
      {
        uri: "jld://sources",
        name: "Configured sources",
        description: "Configured session sources, counts, destination, stale errors and refresh state.",
        mimeType: "application/json",
      },
    ])
    const templateList = await client.request("resources/templates/list")
    const templates = (templateList.result?.resourceTemplates ?? []) as Array<{ uriTemplate: string }>
    assert.deepEqual(templates.map((template) => template.uriTemplate), [
      "jld://catalog{?query,source,here,cwd,limit,offset}",
      "jld://session/{+path}/visible{?query,include_metadata,turn_offset,turn_limit}",
    ])

    const readSources = await client.request("resources/read", { uri: "jld://sources" })
    const sourcesContents = readSources.result?.contents as Array<{ uri: string; mimeType: string; text: string }>
    assert.equal(sourcesContents?.[0]?.uri, "jld://sources")
    assert.equal(sourcesContents?.[0]?.mimeType, "application/json")
    assert.ok(Array.isArray(JSON.parse(sourcesContents?.[0]?.text ?? "{}").sources))

    const readCatalog = await client.request("resources/read", {
      uri: "jld://catalog?query=migration%20lock&limit=1",
    })
    const catalogContents = readCatalog.result?.contents as Array<{ text: string }>
    const catalogPayload = JSON.parse(catalogContents?.[0]?.text ?? "{}") as { sessions: unknown[]; has_more: boolean; matched_count: number }
    assert.equal(catalogPayload.sessions.length, 1)
    assert.equal(catalogPayload.has_more, true)
    assert.equal(catalogPayload.matched_count, 2)
    const readHere = await client.request("resources/read", {
      uri: `jld://catalog?here=true&cwd=${encodeURIComponent(shop)}`,
    })
    const herePayload = JSON.parse((readHere.result?.contents as Array<{ text: string }>)[0]?.text ?? "{}") as { sessions: Array<{ id: string }> }
    assert.deepEqual(herePayload.sessions.map((session) => session.id), ["s1"])

    const readVisible = await client.request("resources/read", {
      uri: `jld://session/${encodeURIComponent(s1File)}/visible?query=migration&include_metadata=true`,
    })
    assert.equal(readVisible.error, undefined, JSON.stringify(readVisible.error))
    const visibleText = (readVisible.result?.contents as Array<{ text: string }>)[0]?.text ?? ""
    assert.match(visibleText, /Migration completed in 4 minutes/)
    assert.doesNotMatch(visibleText, /SECRET_/)
    assert.equal(JSON.parse(visibleText).metadata.path, s1File)
    const readPaged = await client.request("resources/read", {
      uri: `jld://session/${encodeURIComponent(s1File)}/visible?turn_limit=1`,
    })
    const pagedPayload = JSON.parse((readPaged.result?.contents as Array<{ text: string }>)[0]?.text ?? "{}") as { returned_turns: number; has_more_turns: boolean }
    assert.equal(pagedPayload.returned_turns, 1)
    assert.equal(pagedPayload.has_more_turns, true)

    const notFound = await client.request("resources/read", { uri: "jld://nope" })
    assert.equal(notFound.error?.code, -32002)
    const unknownSession = await client.request("resources/read", {
      uri: `jld://session/${encodeURIComponent(path.join(root, "outside.jsonl"))}/visible`,
    })
    assert.equal(unknownSession.error?.code, -32603, "unknown session surfaces the tool error")
    assert.match(unknownSession.error?.message ?? "", /session not found/)
    const missingUri = await client.request("resources/read", {})
    assert.equal(missingUri.error?.code, -32602)
    // No raw transcript resource is advertised.
    assert.equal(JSON.stringify(templates).includes("raw"), false)
    assert.equal(JSON.stringify(resourceList.result).includes("raw"), false)

    // Protocol errors remain structured and do not terminate the server.
    client.writeRaw("{not json")
    for (let i = 0; i < 100; i++) {
      if (client.responses.some((response) => response.error?.code === -32700)) break
      await new Promise((resolve) => setTimeout(resolve, 10))
    }
    const parseErrors = client.responses.filter((response) => response.error?.code === -32700)
    assert.equal(parseErrors.length, 1)
    const unknownMethod = await client.request("completion/complete")
    assert.equal(unknownMethod.error?.code, -32601)
    const unknownTool = await client.request("tools/call", { name: "nope", arguments: {} })
    assert.equal(unknownTool.error?.code, -32602)
    const invalidArgs = await client.request("tools/call", { name: "sessions_search", arguments: "bad" })
    assert.equal(invalidArgs.error?.code, -32602)

    // Cancellation stops an in-flight inspect without a response for the cancelled id.
    fs.writeFileSync(delayFile, "delay")
    // Same write, so the cancellation is registered before the read can make progress.
    client.writeRaw(
      [
        {
          jsonrpc: "2.0",
          id: 700,
          method: "tools/call",
          params: { name: "sessions_inspect", arguments: { path: s1File, query: "migration" } },
        },
        {
          jsonrpc: "2.0",
          method: "notifications/cancelled",
          params: { requestId: 700, reason: "test cancel" },
        },
      ]
        .map((message) => JSON.stringify(message))
        .join("\n"),
    )
    const postCancelPing = await client.request("ping", undefined, 701)
    assert.deepEqual(postCancelPing.result, {})
    await new Promise((resolve) => setTimeout(resolve, 400))
    assert.equal(
      client.responses.some((response) => JSON.stringify(response.id) === "700"),
      false,
      "cancelled request must not emit a response",
    )
    fs.unlinkSync(delayFile)
    const afterCancel = await client.tool("sessions_inspect", { path: s1File })
    assert.equal(afterCancel.isError, false)

    const exitCode = await client.close()
    assert.equal(exitCode, 0, `server did not exit cleanly; stderr=${client.stderr}`)
  } finally {
    if (!client.child.killed) {
      client.child.kill()
    }
  }
})

let realJld = process.env.JLD_BIN ?? ""
if (!realJld) {
  const debug = path.resolve(import.meta.dirname, "..", "target", "debug", "jld")
  if (fs.existsSync(debug)) realJld = debug
}
if (!realJld) {
  try {
    realJld = findJldBinary()
  } catch {
    realJld = ""
  }
}

test("MCP stdio real catalog integration: search, inspect, rename and migrate with the Rust CLI", { skip: !realJld }, async () => {
  const root = tempDir("jld-tui-mcp-real-")
  const home = path.join(root, "home")
  const configDir = path.join(root, "config")
  const cacheDir = path.join(root, "cache")
  const piDir = path.join(root, "sources", "pi")
  const claudeDest = path.join(root, "dest", "claude")
  const shop = path.join(root, "work", "shop")
  const configFile = path.join(configDir, "jld-tui", "sources.json")
  for (const dir of [home, path.dirname(configFile), cacheDir, claudeDest]) {
    fs.mkdirSync(dir, { recursive: true })
  }
  const sessionFile = path.join(piDir, "shop", "s1.jsonl")
  piSession(
    sessionFile,
    "s1",
    shop,
    "Migration lock fix",
    ["2026-12-10T09:30:00.000Z", "2026-12-10T09:36:00.000Z"],
    ["Migration lock timed out again", "Migration completed in 4 minutes"],
    true,
  )
  fs.writeFileSync(
    configFile,
    JSON.stringify({ sources: [{ name: "pi", path: piDir }] }, null, 2) + "\n",
  )
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    HOME: home,
    XDG_CONFIG_HOME: configDir,
    XDG_CACHE_HOME: cacheDir,
    XDG_DATA_HOME: path.join(root, "data"),
    XDG_STATE_HOME: path.join(root, "state"),
    TZ: "UTC",
  }
  delete env.JLD_BIN
  delete env.JLD_TUI_CONFIG
  delete env.JLD_TUI_CACHE
  const client = new McpClient(
    process.execPath,
    ["mcp-app.ts", "--jld", realJld],
    import.meta.dirname,
    env,
  )
  try {
    const init = await client.request("initialize", {
      protocolVersion: "2025-03-26",
      capabilities: {},
      clientInfo: { name: "real-test", version: "1.0" },
    })
    assert.equal(init.result?.protocolVersion, "2025-03-26")
    client.notify("notifications/initialized")
    const search = await client.tool("sessions_search", { query: "migration lock" })
    assert.equal(search.isError, false)
    const sessions = (search.parsed as { sessions: Array<Record<string, unknown>> }).sessions
    assert.equal(sessions.length, 1)
    assert.equal(sessions[0]?.id, "s1")
    assert.equal(sessions[0]?.last_activity_at?.toString().slice(0, 4), "2026")
    const inspect = await client.tool("sessions_inspect", {
      id: "s1",
      source: "pi",
      query: "migration lock",
      include_metadata: true,
    })
    assert.equal(inspect.isError, false)
    assert.match(inspect.text, /Migration lock timed out again/)
    assert.match(inspect.text, /Migration completed in 4 minutes/)
    assert.doesNotMatch(inspect.text, /SECRET_THINKING_SENTINEL|SECRET_ARGS_SENTINEL|SECRET_RESULT_SENTINEL|SECRET_IMAGE_SENTINEL/)
    const reader = inspect.parsed?.reader as Record<string, unknown>
    assert.equal(reader.coverage, "complete")
    assert.equal(reader.malformed, 0)
    assert.equal(inspect.parsed?.metadata !== null, true)

    const renamed = await client.tool("sessions_rename", { path: sessionFile, title: "Renamed by MCP" })
    assert.equal(renamed.isError, false)
    assert.equal(renamed.parsed?.title, "Renamed by MCP")
    const lines = fs.readFileSync(sessionFile, "utf8").trim().split("\n").map((line) => JSON.parse(line))
    assert.equal(lines.at(-1).type, "session_info")
    assert.equal(lines.at(-1).name, "Renamed by MCP")

    const sourceBefore = fs.readFileSync(sessionFile, "utf8")
    const migrate = await client.tool("sessions_migrate", {
      path: sessionFile,
      target: "claude-code",
      destination: claudeDest,
      confirm: true,
    })
    assert.equal(migrate.isError, false)
    assert.equal(migrate.parsed?.written, true)
    assert.equal(migrate.parsed?.source_modified, false)
    assert.equal(fs.readFileSync(sessionFile, "utf8"), sourceBefore)
    assert.ok(migrate.parsed?.target_path, "real jld convert reported a target path")
    assert.equal(fs.existsSync(String(migrate.parsed?.target_path)), true, "real jld convert wrote target")

    const promptList = await client.request("prompts/list")
    assert.equal((promptList.result?.prompts as unknown[]).length, 5)
    const recall = await client.request("prompts/get", {
      name: "recall-context",
      arguments: { session: "s1", source: "pi", topic: "migration lock" },
    })
    assert.equal(recall.error, undefined, JSON.stringify(recall.error))
    const recallMessages = recall.result?.messages as Array<{ content: { type: string; resource?: { text: string } } }>
    const recallText = recallMessages.find((message) => message.content.type === "resource")?.content.resource?.text ?? ""
    assert.match(recallText, /Migration completed in 4 minutes/)
    assert.doesNotMatch(recallText, /SECRET_/)
    const readVisible = await client.request("resources/read", {
      uri: `jld://session/${encodeURIComponent(sessionFile)}/visible?query=migration`,
    })
    assert.equal(readVisible.error, undefined, JSON.stringify(readVisible.error))
    assert.match((readVisible.result?.contents as Array<{ text: string }>)[0]?.text ?? "", /Migration lock timed out again/)

    const exitCode = await client.close()
    assert.equal(exitCode, 0, `server did not exit cleanly; stderr=${client.stderr}`)
  } finally {
    if (!client.child.killed) client.child.kill()
  }
})

test("URI template matching handles encoded paths, optional query variables and rejects extras", () => {
  const template = "jld://session/{+path}/visible{?query,include_metadata,turn_offset,turn_limit}"
  assert.deepEqual(matchUriTemplate(template, "jld://session/%2Ftmp%2Fa%20b.jsonl/visible"), { path: "/tmp/a b.jsonl" })
  assert.deepEqual(matchUriTemplate(template, "jld://session/%2Ftmp%2Fx%2Fy.jsonl/visible?query=migration%20lock&turn_limit=2"), {
    path: "/tmp/x/y.jsonl",
    query: "migration lock",
    turn_limit: "2",
  })
  assert.equal(matchUriTemplate(template, "jld://session/%2Ftmp%2Fx.jsonl/raw"), null)
  assert.equal(matchUriTemplate(template, "jld://session/x.jsonl/visible?bogus=1"), null)
  assert.equal(matchUriTemplate(template, "jld://session/visible"), null)
  const catalog = "jld://catalog{?query,source,here,cwd,limit,offset}"
  assert.deepEqual(matchUriTemplate(catalog, "jld://catalog"), {})
  assert.deepEqual(matchUriTemplate(catalog, "jld://catalog?here"), { here: "true" })
  assert.equal(matchUriTemplate(catalog, "jld://catalog/extra"), null)
})
