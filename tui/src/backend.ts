import { execFile, spawnSync } from "node:child_process"
import * as fs from "node:fs"
import * as os from "node:os"
import * as path from "node:path"
import { promisify } from "node:util"
import { filterSessionList, hasPositiveTerms, matchClausesInText, parseSearchQuery, textMatchesQuery } from "./query.ts"

const execFileAsync = promisify(execFile)

export interface SessionInfo {
  format: string
  id: string
  title?: string | null
  cwd?: string | null
  model?: string | null
  provider?: string | null
  path: string
  started_at?: string | null
  updated_at?: string | null
  /** Latest recorded conversation event time; preferred over updated_at (file/index time). */
  last_activity_at?: string | null
  /** Set by the UI when merging across sources. */
  source?: string
  sourcePath?: string
  /** Normalized visible text returned by `jld convert --list --with-search-text`. */
  search_text?: string
  /** Optional richer catalog metadata; omitted when the catalog does not know it. */
  branch?: string | null
  message_count?: number | null
}

/** One visible conversation turn for the read-only inspector. */
export interface VisibleTurn {
  id: string
  role: "user" | "assistant" | "tool"
  speaker: string
  text: string
  tool?: string
}

export interface SessionRead {
  supported: boolean
  turns: VisibleTurn[]
  reason?: string
  truncated?: boolean
  malformed?: number
  messageCount?: number
  branch?: string | null
  /** `partial` when only bounded match/edge windows are retained. */
  coverage?: "complete" | "partial"
  /** Total visible turns counted by streaming the whole file (when scanned). */
  totalTurns?: number
  /** Total matching visible turns for the request query across the whole file. */
  totalMatches?: number
  /** Records skipped because a single line exceeded the documented reader limit. */
  oversized?: number
  /** Query that selected retained match windows for a partial read. */
  query?: string
}

export interface ReadOptions {
  query?: string
  shouldCancel?: () => boolean
}

export interface MoveResult {
  sourceId: string
  targetFormat: string
  targetPath?: string
  sessionId: string
  written: boolean
  checkValid: boolean
  lines: number
  warnings: string[]
}

export interface RenameResult {
  path: string
  title: string
  format: string
}

export interface Backend {
  listSessions(source: string, query: string): Promise<SessionInfo[]>
  /** Unfiltered catalog for counts; falls back to listSessions(source, ""). */
  allSessions?(source: string): Promise<SessionInfo[]>
  /** Bounded, match-aware visible turns for the selected session only. */
  readSession?(session: SessionInfo, query?: string, options?: ReadOptions): Promise<SessionRead>
  /** Whether a warm cache is refreshing quietly in the background. */
  refreshing?(source?: string): boolean
  /** Last background refresh error per source, while cached results remain usable. */
  refreshErrors?(): Record<string, string>
  /** Drop cached catalog and transcript data for a removed source. */
  invalidateSource?(source: string): void
  moveSession(
    source: string,
    dest: string,
    session: SessionInfo,
    toFormat?: string,
  ): Promise<MoveResult>
  renameSession(session: SessionInfo, title: string): Promise<RenameResult>
  /** Called when a background catalog refresh finishes (optional). */
  onChange?(callback: () => void): void
  /** Force a catalog rebuild for one source (or all known sources) (optional). */
  reload?(source?: string): Promise<void>
}

/** Whether a candidate binary is a jld build that knows the `convert` command. */
function supportsConvert(binary: string): boolean {
  const result = spawnSync(binary, ["convert", "--help"], { stdio: "ignore" })
  return !result.error && result.status === 0
}

/** Locate a usable `jld` binary: explicit path, $JLD_BIN, repo build output, or PATH. */
export function findJldBinary(explicit?: string): string {
  const tried: string[] = []
  const stale: string[] = []
  const seen = new Set<string>()
  const add = (candidate: string | undefined) => {
    if (!candidate) return
    const resolved = candidate.includes(path.sep) || candidate.startsWith(".")
      ? path.resolve(candidate)
      : candidate
    if (seen.has(resolved)) return
    seen.add(resolved)
    tried.push(resolved)
  }

  add(explicit)
  add(process.env.JLD_BIN)

  const here = import.meta.dirname
  const startDirs = [here, process.cwd()]
  const execDir = path.dirname(process.execPath)
  if (execDir) startDirs.push(execDir)
  for (const start of startDirs) {
    let dir = path.resolve(start)
    for (let depth = 0; depth < 6; depth++) {
      add(path.join(dir, "jld"))
      add(path.join(dir, "target", "release", "jld"))
      add(path.join(dir, "target", "debug", "jld"))
      const parent = path.dirname(dir)
      if (parent === dir) break
      dir = parent
    }
  }
  add("jld")

  for (const candidate of tried) {
    if (!candidate.includes(path.sep) && !candidate.startsWith(".")) {
      // Bare command on PATH: only use it when it actually supports `convert`.
      if (supportsConvert(candidate)) return candidate
      continue
    }
    try {
      fs.accessSync(candidate, fs.constants.X_OK)
    } catch {
      continue
    }
    if (supportsConvert(candidate)) return candidate
    stale.push(candidate)
  }
  const detail = stale.length
    ? ` found an outdated jld without the convert command at ${stale.join(", ")}`
    : " no jld binary was found"
  throw new Error(
    "cannot find a jld binary supporting `jld convert`." +
      detail +
      ". Build it with `cargo build --release` or pass --jld PATH / set JLD_BIN.",
  )
}

function cleanError(error: unknown): Error {
  const e = error as { stderr?: string; stdout?: string; message?: string }
  const raw = (e.stderr || e.stdout || e.message || String(error)).trim()
  const message = raw
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean)
    .filter((line) => line.startsWith("jld: error:") || line.startsWith("jld:"))
    .pop()
  return new Error(message ? message.replace(/^jld:\s*(error:\s*)?/, "") : raw || String(error))
}

export function catalogCachePath(): string {
  const custom = process.env.JLD_TUI_CACHE
  if (custom && custom.trim()) return path.resolve(custom.trim())
  const base = process.env.XDG_CACHE_HOME
    ? path.join(process.env.XDG_CACHE_HOME, "jld-tui")
    : path.join(os.homedir(), ".cache", "jld-tui")
  return path.join(base, "catalog.json")
}

interface CatalogEntry {
  cachedAt: number
  sessions: SessionInfo[]
}

interface DiskCatalog {
  version: number
  sources: Record<string, CatalogEntry>
}

export class JldBackend implements Backend {
  jld: string
  cacheFile: string
  private memory: Record<string, CatalogEntry> = {}
  private disk: DiskCatalog = { version: 1, sources: {} }
  private diskLoaded = false
  private inflight: Record<string, Promise<SessionInfo[]>> = {}
  private background = new Set<string>()
  private backgroundErrors: Record<string, string> = {}
  private listeners: Array<() => void> = []

  constructor(jld?: string, cacheFile?: string) {
    this.jld = findJldBinary(jld)
    this.cacheFile = cacheFile ?? catalogCachePath()
  }

  private async run(args: string[]): Promise<string> {
    try {
      const { stdout } = await execFileAsync(this.jld, args, {
        maxBuffer: 256 * 1024 * 1024,
      })
      return stdout
    } catch (error) {
      throw cleanError(error)
    }
  }

  onChange(callback: () => void): void {
    this.listeners.push(callback)
  }

  private notify(): void {
    for (const listener of this.listeners) listener()
  }

  private loadDisk(): void {
    if (this.diskLoaded) return
    this.diskLoaded = true
    try {
      if (!fs.existsSync(this.cacheFile)) return
      const parsed = JSON.parse(fs.readFileSync(this.cacheFile, "utf8"))
      if (parsed && parsed.version === 1 && parsed.sources && typeof parsed.sources === "object") {
        const sources: Record<string, CatalogEntry> = {}
        for (const [key, value] of Object.entries(parsed.sources)) {
          const entry = value as CatalogEntry
          if (entry && Array.isArray(entry.sessions)) {
            sources[key] = {
              cachedAt: Number(entry.cachedAt) || 0,
              sessions: entry.sessions,
            }
          }
        }
        this.disk = { version: 1, sources }
      }
    } catch {
      this.disk = { version: 1, sources: {} }
    }
  }

  private saveDisk(): void {
    try {
      const file = this.cacheFile
      fs.mkdirSync(path.dirname(file), { recursive: true })
      const tmp = path.join(
        path.dirname(file),
        `.${path.basename(file)}.tmp-${process.pid}-${Date.now()}`,
      )
      fs.writeFileSync(tmp, JSON.stringify(this.disk), { mode: 0o600 })
      fs.renameSync(tmp, file)
    } catch {
      // Cache writes are best effort; the catalog still lives in memory.
    }
  }

  private rebuild(source: string, background: boolean): Promise<SessionInfo[]> {
    const existing = this.inflight[source]
    if (existing) return existing
    const task = (async () => {
      const out = await this.run([
        "convert",
        "--source",
        source,
        "--list",
        "--json",
        "--with-search-text",
      ])
      const parsed = JSON.parse(out)
      if (!Array.isArray(parsed)) {
        throw new Error("jld returned an unexpected session list")
      }
      const sessions = parsed as SessionInfo[]
      const entry: CatalogEntry = { cachedAt: Date.now(), sessions }
      this.memory[source] = entry
      delete this.backgroundErrors[source]
      this.loadDisk()
      this.disk.sources[source] = entry
      this.saveDisk()
      if (background) this.notify()
      return sessions
    })()
    this.inflight[source] = task
    void task.then(
      () => {
        delete this.inflight[source]
      },
      () => {
        delete this.inflight[source]
      },
    )
    return task
  }

  private async ensureCatalog(source: string): Promise<SessionInfo[]> {
    const cached = this.memory[source]
    if (cached) return cached.sessions
    this.loadDisk()
    const onDisk = this.disk.sources[source]
    if (onDisk) {
      this.memory[source] = onDisk
      // Show cached data instantly and refresh it in the background quietly.
      this.background.add(source)
      void this.rebuild(source, true).then(
        () => {
          this.background.delete(source)
          delete this.backgroundErrors[source]
          this.notify()
        },
        (error) => {
          this.background.delete(source)
          this.backgroundErrors[source] =
            error instanceof Error ? error.message : String(error)
          this.notify()
        },
      )
      return onDisk.sessions
    }
    return this.rebuild(source, false)
  }

  async listSessions(source: string, query: string): Promise<SessionInfo[]> {
    const sessions = await this.ensureCatalog(source)
    return filterSessionList(sessions, query)
  }

  async allSessions(source: string): Promise<SessionInfo[]> {
    return this.ensureCatalog(source)
  }

  async readSession(
    session: SessionInfo,
    query = "",
    options?: ReadOptions,
  ): Promise<SessionRead> {
    return readVisibleTurns(session.path, session.format, {
      query,
      shouldCancel: options?.shouldCancel,
    })
  }

  refreshing(source?: string): boolean {
    return source ? this.background.has(source) : this.background.size > 0
  }

  refreshErrors(): Record<string, string> {
    return { ...this.backgroundErrors }
  }

  invalidateSource(source: string): void {
    delete this.backgroundErrors[source]
    this.background.delete(source)
    delete this.memory[source]
    this.loadDisk()
    delete this.disk.sources[source]
    this.saveDisk()
    clearVisibleCache(source)
  }

  async reload(source?: string): Promise<void> {
    const targets = source ? [source] : Object.keys(this.memory)
    await Promise.all(targets.map((item) => this.rebuild(item, false)))
  }

  async moveSession(
    source: string,
    dest: string,
    session: SessionInfo,
    toFormat?: string,
  ): Promise<MoveResult> {
    const args = ["convert", "--source", source, "--dest", dest, "--json"]
    if (toFormat) args.push("--to", toFormat)
    args.push("--", session.path)
    const out = await this.run(args)
    const report = JSON.parse(out)
    const target = report.target ?? {}
    if (toFormat) {
      this.loadDisk()
      if (this.memory[dest] || this.disk.sources[dest]) {
        delete this.memory[dest]
        void this.rebuild(dest, true).catch(() => {})
      }
    }
    return {
      sourceId: report.source?.id ?? session.id,
      targetFormat: report.to ?? target.format ?? "",
      targetPath: target.path,
      sessionId: target.session_id ?? "",
      written: Boolean(target.written),
      checkValid: Boolean(report.check?.valid),
      lines: Number(target.lines ?? 0),
      warnings: Array.isArray(report.warnings) ? report.warnings : [],
    }
  }

  async renameSession(session: SessionInfo, title: string): Promise<RenameResult> {
    const result = await renameSession(session, title)
    const source = session.sourcePath
    if (source && this.memory[source]) {
      // Update the cached title immediately; the next reload picks up file metadata.
      const found = this.memory[source].sessions.find((item) => item.path === session.path)
      if (found) found.title = result.title
      this.disk.sources[source] = this.memory[source]
      this.saveDisk()
    }
    return result
  }
}

export function sanitizeTitle(value: string): string {
  return value.replace(/[\r\n]+/g, " ").replace(/\s+/g, " ").trim()
}

function atomicWrite(filePath: string, content: string): void {
  const stat = fs.existsSync(filePath) ? fs.statSync(filePath) : null
  const mode = stat ? stat.mode & 0o777 : 0o600
  const dir = path.dirname(filePath)
  fs.mkdirSync(dir, { recursive: true })
  const tmp = path.join(dir, `.${path.basename(filePath)}.jld-tui-${process.pid}-${Date.now()}`)
  fs.writeFileSync(tmp, content, { mode })
  try {
    fs.chmodSync(tmp, mode)
    fs.renameSync(tmp, filePath)
  } catch (error) {
    try {
      fs.unlinkSync(tmp)
    } catch {
      // ignore cleanup failures
    }
    throw error
  }
}

function readLines(filePath: string): string[] {
  return fs
    .readFileSync(filePath, "utf8")
    .split("\n")
    .filter((line, index, lines) => line.length > 0 || index < lines.length - 1)
}

function parseLine(line: string): Record<string, unknown> | null {
  try {
    const value = JSON.parse(line)
    return value && typeof value === "object" && !Array.isArray(value)
      ? (value as Record<string, unknown>)
      : null
  } catch {
    return null
  }
}

function writeLines(filePath: string, lines: string[]): void {
  atomicWrite(filePath, lines.join("\n") + (lines.length ? "\n" : ""))
}

function renameClaude(session: SessionInfo, title: string): RenameResult {
  const lines = readLines(session.path)
  let updated = 0
  const out = lines.map((line) => {
    const obj = parseLine(line)
    if (obj && obj.type === "ai-title") {
      obj.aiTitle = title
      if (!obj.sessionId) obj.sessionId = session.id
      updated++
      return JSON.stringify(obj)
    }
    return line
  })
  if (updated === 0) {
    out.push(JSON.stringify({ type: "ai-title", aiTitle: title, sessionId: session.id }))
  }
  writeLines(session.path, out)
  return { path: session.path, title, format: "claude-code" }
}

function shortId(used: Set<string>): string {
  for (let i = 0; i < 100; i++) {
    const id = Math.random().toString(16).slice(2, 10).padEnd(8, "0")
    if (!used.has(id)) return id
  }
  return Math.random().toString(16).slice(2, 10)
}

function renamePi(session: SessionInfo, title: string): RenameResult {
  const lines = readLines(session.path)
  const used = new Set<string>()
  let parentId: string | null = null
  for (const line of lines) {
    const obj = parseLine(line)
    if (!obj) continue
    if (typeof obj.id === "string") {
      used.add(obj.id)
      parentId = obj.id
    }
  }
  const entry = {
    type: "session_info",
    id: shortId(used),
    parentId,
    timestamp: new Date().toISOString(),
    name: title,
  }
  lines.push(JSON.stringify(entry))
  writeLines(session.path, lines)
  return { path: session.path, title, format: "pi" }
}

function findCodexIndex(sessionPath: string): string {
  let current = path.dirname(sessionPath)
  for (let i = 0; i < 8; i++) {
    const candidate = path.join(current, "session_index.jsonl")
    if (fs.existsSync(candidate)) return candidate
    if (path.basename(current) === "sessions") {
      return path.join(path.dirname(current), "session_index.jsonl")
    }
    const parent = path.dirname(current)
    if (parent === current) break
    current = parent
  }
  throw new Error("cannot find Codex session_index.jsonl near this session")
}

function renameCodex(session: SessionInfo, title: string): RenameResult {
  const indexPath = findCodexIndex(session.path)
  const lines = fs.existsSync(indexPath)
    ? readLines(indexPath)
    : []
  const now = new Date().toISOString()
  let found = false
  const out = lines.map((line) => {
    const obj = parseLine(line)
    if (!obj) return line
    if (obj.id === session.id) {
      found = true
      obj.thread_name = title
      obj.updated_at = now
      return JSON.stringify(obj)
    }
    return line
  })
  if (!found) {
    out.push(JSON.stringify({ id: session.id, thread_name: title, updated_at: now }))
  }
  writeLines(indexPath, out)
  return { path: indexPath, title, format: "codex" }
}

function updateTitleField(value: unknown, title: string): number {
  if (!value || typeof value !== "object") return 0
  if (Array.isArray(value)) {
    let count = 0
    for (const item of value) count += updateTitleField(item, title)
    return count
  }
  const obj = value as Record<string, unknown>
  let count = 0
  for (const key of ["aiTitle", "thread_name", "title", "name", "displayName"]) {
    if (typeof obj[key] === "string") {
      obj[key] = title
      count++
    }
  }
  return count
}

function renameGeneric(session: SessionInfo, title: string): RenameResult {
  const lines = readLines(session.path)
  let updated = 0
  const out = lines.map((line) => {
    const obj = parseLine(line)
    if (!obj) return line
    const count = updateTitleField(obj, title)
    if (count > 0) {
      updated += count
      return JSON.stringify(obj)
    }
    return line
  })
  if (updated === 0) {
    throw new Error("this inferred schema has no title/name field to rename")
  }
  writeLines(session.path, out)
  return { path: session.path, title, format: session.format }
}

export async function renameSession(
  session: SessionInfo,
  rawTitle: string,
): Promise<RenameResult> {
  const title = sanitizeTitle(rawTitle)
  if (!title) {
    throw new Error("title cannot be empty")
  }
  return renameForFormat(session, title)
}

function renameForFormat(session: SessionInfo, title: string): RenameResult {
  switch (session.format) {
    case "claude-code":
      return renameClaude(session, title)
    case "pi":
      return renamePi(session, title)
    case "codex":
      return renameCodex(session, title)
    default:
      return renameGeneric(session, title)
  }
}

function readSlice(filePath: string, start: number, length: number): string {
  const fd = fs.openSync(filePath, "r")
  try {
    const buffer = Buffer.alloc(length)
    const read = fs.readSync(fd, buffer, 0, length, start)
    return buffer.subarray(0, read).toString("utf8")
  } finally {
    fs.closeSync(fd)
  }
}

function clip(text: string, max = 180): string {
  const single = text.replace(/\s+/g, " ").trim()
  return single.length > max ? `${single.slice(0, max - 1)}…` : single
}

/** Strip terminal controls, control characters and injected wrapper blocks from visible text. */
export function sanitizeText(value: string): string {
  return value
    .replace(/\x1b\][^\x07]*(?:\x07|\x1b\\)/g, " ")
    .replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, " ")
    .replace(/<\s*system-reminder\b[^>]*>[\s\S]*?<\s*\/\s*system-reminder\s*>/gi, " ")
    .replace(/<\s*environment_context\b[^>]*>[\s\S]*?<\s*\/\s*environment_context\s*>/gi, " ")
    .replace(/<\s*developer\b[^>]*>[\s\S]*?<\s*\/\s*developer\s*>/gi, " ")
    .replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/g, " ")
    .replace(/\r\n?/g, "\n")
    .replace(/[ \t]+/g, " ")
    .replace(/ *\n */g, "\n")
    .trim()
}

type FormatFamily = "pi" | "claude-code" | "codex" | "generic"

function formatFamily(format: string): FormatFamily {
  const value = format.toLowerCase()
  if (value === "pi") return "pi"
  if (value.includes("claude")) return "claude-code"
  if (value.includes("codex")) return "codex"
  return "generic"
}

interface ExtractResult {
  texts: string[]
  tools: string[]
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value)
}

/** Extract only visible text and collapsed tool names; never reasoning, results, args or images. */
function extractVisibleBlocks(content: unknown): ExtractResult {
  const out: ExtractResult = { texts: [], tools: [] }
  if (typeof content === "string") {
    out.texts.push(content)
    return out
  }
  if (!Array.isArray(content)) return out
  for (const item of content) {
    if (typeof item === "string") {
      out.texts.push(item)
      continue
    }
    if (Array.isArray(item)) {
      const nested = extractVisibleBlocks(item)
      out.texts.push(...nested.texts)
      out.tools.push(...nested.tools)
      continue
    }
    if (!isRecord(item)) continue
    const type = typeof item.type === "string" ? item.type.toLowerCase() : ""
    if (type === "text" || type === "input_text" || type === "output_text") {
      if (typeof item.text === "string" && item.text) out.texts.push(item.text)
    } else if (
      type === "tool_use" ||
      type === "toolcall" ||
      type === "tool_call" ||
      type === "function_call" ||
      type === "custom_tool_call"
    ) {
      const name = typeof item.name === "string" ? item.name : "tool"
      out.tools.push(name)
    }
    // Hidden reasoning, tool results, images, documents and attachments are intentionally ignored.
  }
  return out
}

function uniqueTurnId(turns: VisibleTurn[], base: string): string {
  if (!turns.some((turn) => turn.id === base)) return base
  let suffix = 2
  while (turns.some((turn) => turn.id === `${base}-${suffix}`)) suffix++
  return `${base}-${suffix}`
}

function pushMessageTurn(
  turns: VisibleTurn[],
  baseId: string,
  role: "user" | "assistant",
  texts: string[],
) {
  const text = sanitizeText(texts.join("\n"))
  if (!text) return
  turns.push({
    id: uniqueTurnId(turns, baseId),
    role,
    speaker: role === "user" ? "You" : "Assistant",
    text,
  })
}

function pushToolTurns(turns: VisibleTurn[], baseId: string, tools: string[]) {
  for (const raw of tools) {
    const name = sanitizeText(raw).replace(/\s+/g, " ") || "tool"
    turns.push({
      id: uniqueTurnId(turns, `${baseId}/tool`),
      role: "tool",
      speaker: "Tool",
      text: "",
      tool: name,
    })
  }
}

function idBase(obj: Record<string, unknown>, lineNo: number): string {
  if (typeof obj.id === "string" && obj.id) return obj.id
  if (typeof obj.uuid === "string" && obj.uuid) return obj.uuid
  const message = obj.message
  if (isRecord(message)) {
    if (typeof message.id === "string" && message.id) return message.id
    if (typeof message.timestamp === "number") return `m${message.timestamp}`
  }
  if (typeof obj.timestamp === "number") return `m${obj.timestamp}`
  return `line-${lineNo}`
}

function turnsFromRecord(
  obj: Record<string, unknown>,
  family: FormatFamily,
  lineNo: number,
): { turns: VisibleTurn[]; recognized: boolean } {
  const turns: VisibleTurn[] = []
  const base = idBase(obj, lineNo)
  if (family === "pi") {
    if (obj.type === "session" || obj.type === "session_info") {
      return { turns, recognized: true }
    }
    if (obj.type !== "message" || !isRecord(obj.message)) {
      return { turns, recognized: false }
    }
    const role = typeof obj.message.role === "string" ? obj.message.role : ""
    if (role === "user" || role === "assistant") {
      const extracted = extractVisibleBlocks(obj.message.content)
      pushMessageTurn(turns, base, role, extracted.texts)
      pushToolTurns(turns, base, extracted.tools)
      return { turns, recognized: true }
    }
    if (role === "toolResult" || role === "system" || role === "developer") {
      return { turns, recognized: true }
    }
    return { turns, recognized: false }
  }
  if (family === "claude-code") {
    if (obj.isSidechain === true || obj.isMeta === true) {
      return { turns, recognized: true }
    }
    const type = typeof obj.type === "string" ? obj.type : ""
    if (
      type === "system" ||
      type === "developer" ||
      type === "summary" ||
      type === "attachment" ||
      type === "ai-title" ||
      type === "api-request"
    ) {
      return { turns, recognized: true }
    }
    if (type !== "user" && type !== "assistant") {
      return { turns, recognized: false }
    }
    if (!isRecord(obj.message)) return { turns, recognized: true }
    const role = typeof obj.message.role === "string" ? obj.message.role : type
    if (role !== "user" && role !== "assistant") {
      return { turns, recognized: true }
    }
    const extracted = extractVisibleBlocks(obj.message.content)
    pushMessageTurn(turns, base, role, extracted.texts)
    pushToolTurns(turns, base, extracted.tools)
    return { turns, recognized: true }
  }
  if (family === "codex") {
    if (obj.type === "session_meta" || obj.type === "turn_context" || obj.type === "world_state" || obj.type === "token_usage_record") {
      return { turns, recognized: true }
    }
    if (obj.type === "event_msg") return { turns, recognized: true }
    if (obj.type !== "response_item" || !isRecord(obj.payload)) {
      return { turns, recognized: false }
    }
    const payload = obj.payload
    const ptype = typeof payload.type === "string" ? payload.type : ""
    if (ptype === "message") {
      const role = typeof payload.role === "string" ? payload.role : ""
      if (role === "user" || role === "assistant") {
        const extracted = extractVisibleBlocks(payload.content)
        pushMessageTurn(turns, base, role, extracted.texts)
        pushToolTurns(turns, base, extracted.tools)
      }
      return { turns, recognized: true }
    }
    if (ptype === "function_call" || ptype === "custom_tool_call") {
      const name = typeof payload.name === "string" ? payload.name : "tool"
      pushToolTurns(turns, base, [name])
      return { turns, recognized: true }
    }
    return { turns, recognized: true }
  }
  // Generic inferred schema: common message/role shapes, never system/developer/tool results.
  const type = typeof obj.type === "string" ? obj.type.toLowerCase() : ""
  if (
    type === "session" ||
    type === "session_meta" ||
    type === "session_info" ||
    type === "summary" ||
    type === "system" ||
    type === "developer" ||
    type === "attachment" ||
    type === "bookkeeping"
  ) {
    return { turns, recognized: true }
  }
  const message = isRecord(obj.message) ? obj.message : null
  const rawRole = message?.role ?? obj.role ?? (type === "user" || type === "assistant" ? type : "")
  const role = typeof rawRole === "string" ? rawRole.toLowerCase() : ""
  if (role === "system" || role === "developer" || role === "tool" || role.includes("result")) {
    return { turns, recognized: true }
  }
  if (type === "function_call" || type === "custom_tool_call" || type === "tool_call") {
    const name = typeof obj.name === "string" ? obj.name : "tool"
    pushToolTurns(turns, base, [name])
    return { turns, recognized: true }
  }
  if (role === "user" || role === "assistant") {
    const content = message?.content ?? obj.content ?? obj.text
    const extracted = extractVisibleBlocks(content)
    pushMessageTurn(turns, base, role, extracted.texts)
    pushToolTurns(turns, base, extracted.tools)
    return { turns, recognized: true }
  }
  return { turns, recognized: false }
}

const visibleCache = new Map<
  string,
  { mtimeMs: number; size: number; query: string; result: SessionRead }
>()
const MAX_VISIBLE_CACHE = 8
const MAX_RETAINED_TURNS = 4000
const MAX_RETAINED_CHARS = 2 * 1024 * 1024
const MAX_WINDOW_TURNS = 600
const MAX_MATCHES_PER_CLAUSE = 4
const MAX_LINE_BYTES = 2 * 1024 * 1024
const READ_CHUNK = 64 * 1024

export function clearVisibleCache(source?: string): void {
  if (!source) {
    visibleCache.clear()
    previewCache.clear()
    return
  }
  const prefix = source.endsWith(path.sep) ? source : source + path.sep
  for (const key of [...visibleCache.keys()]) {
    if (key === source || key.startsWith(prefix)) visibleCache.delete(key)
  }
  for (const key of [...previewCache.keys()]) {
    const file = key.split("|")[0] ?? ""
    if (file === source || file.startsWith(prefix)) previewCache.delete(key)
  }
}

/**
 * Bounded, streaming read of visible turns for the selected transcript only.
 *
 * The whole file is scanned asynchronously in chunks so matches after the old prefix/byte
 * limits are reachable, while retained turns stay bounded. Complete small files keep every
 * visible turn; large files retain bounded edge + per-positive-clause evidence windows and
 * mark coverage `partial`. Single lines up to 2 MiB are parsed and buffered across chunks;
 * larger records are skipped once to the next newline as unsupported size (not JSON errors)
 * and reported separately. `shouldCancel` is polled between chunks so navigation away
 * discards obsolete work.
 */
export async function readVisibleTurns(
  filePath: string,
  format: string,
  options: ReadOptions = {},
): Promise<SessionRead> {
  const query = options.query ?? ""
  const shouldCancel = options.shouldCancel
  const cancelled = () => shouldCancel?.() === true
  let stat: fs.Stats
  try {
    stat = fs.statSync(filePath)
  } catch {
    throw new Error("Session file is unavailable or was moved")
  }
  if (cancelled()) throw new Error("read cancelled")
  const cached = visibleCache.get(filePath)
  if (cached && cached.mtimeMs === stat.mtimeMs && cached.size === stat.size) {
    const complete = (cached.result.coverage ?? "complete") === "complete"
    if (complete || cached.query === query) {
      if (cancelled()) throw new Error("read cancelled")
      visibleCache.delete(filePath)
      visibleCache.set(filePath, cached)
      return cached.result
    }
  }
  if (cancelled()) throw new Error("read cancelled")
  const family = formatFamily(format)
  let partial = false
  let malformed = 0
  let oversized = 0
  let recognized = 0
  let totalTurns = 0
  let totalMessages = 0
  let totalChars = 0
  let totalFullMatches = 0
  let totalClauseMatches = 0
  let lineNo = 0
  let position = 0
  const clauses = parseSearchQuery(query)
  const queryActive = hasPositiveTerms(clauses)
  const positiveClauses = clauses.filter((clause) => !clause.exclude)
  const clauseWindowCounts = positiveClauses.map(() => 0)
  const allTurns: VisibleTurn[] = []
  let storedChars = 0
  const firstEntries: Array<{ index: number; turn: VisibleTurn }> = []
  const lastEntries: Array<{ index: number; turn: VisibleTurn }> = []
  const recentEntries: Array<{ index: number; turn: VisibleTurn }> = []
  const windowTurns = new Map<number, VisibleTurn>()
  let addNext = 0
  const addWindow = (index: number, turn: VisibleTurn) => {
    if (windowTurns.size < MAX_WINDOW_TURNS && !windowTurns.has(index)) {
      windowTurns.set(index, turn)
    }
  }
  const acceptTurn = (turn: VisibleTurn) => {
    const index = totalTurns
    totalTurns++
    if (turn.role !== "tool") totalMessages++
    const chars = turn.text.length + (turn.tool?.length ?? 0)
    totalChars += chars
    const searchText = turn.role === "tool" ? turn.tool ?? "" : turn.text
    let retainMatch = false
    if (queryActive) {
      const clauseMatch = matchClausesInText(searchText, clauses)
      if (!clauseMatch.excluded) {
        const matchedIndices: number[] = []
        for (let i = 0; i < positiveClauses.length; i++) {
          if (clauseMatch.matchedPositive[i]) matchedIndices.push(i)
        }
        if (matchedIndices.length > 0) {
          totalClauseMatches++
          if (matchedIndices.length === positiveClauses.length) totalFullMatches++
          for (const i of matchedIndices) {
            if ((clauseWindowCounts[i] ?? 0) < MAX_MATCHES_PER_CLAUSE) {
              clauseWindowCounts[i] = (clauseWindowCounts[i] ?? 0) + 1
              retainMatch = true
            }
          }
        }
      }
    }
    if (retainMatch) {
      for (const entry of recentEntries) addWindow(entry.index, entry.turn)
      addWindow(index, turn)
      addNext = 2
    } else if (addNext > 0) {
      addWindow(index, turn)
      addNext--
    }
    if (firstEntries.length < 2) firstEntries.push({ index, turn })
    lastEntries.push({ index, turn })
    if (lastEntries.length > 2) lastEntries.shift()
    recentEntries.push({ index, turn })
    if (recentEntries.length > 2) recentEntries.shift()
    if (!partial) {
      allTurns.push(turn)
      storedChars += chars
      if (totalTurns > MAX_RETAINED_TURNS || storedChars > MAX_RETAINED_CHARS) {
        partial = true
        allTurns.length = 0
        storedChars = 0
      }
    }
  }
  const processLine = (line: Buffer) => {
    lineNo++
    const text = line.toString("utf8").replace(/\r$/, "").trim()
    if (!text) return
    let parsed: unknown
    try {
      parsed = JSON.parse(text)
    } catch {
      malformed++
      return
    }
    if (!isRecord(parsed)) {
      malformed++
      return
    }
    const result = turnsFromRecord(parsed, family, lineNo)
    if (result.recognized) recognized++
    for (const turn of result.turns) acceptTurn(turn)
  }
  let lineParts: Buffer[] = []
  let lineBytes = 0
  let skippingOversized = false
  const finishLine = () => {
    if (skippingOversized) {
      skippingOversized = false
      lineParts = []
      lineBytes = 0
      return
    }
    if (lineBytes === 0) return
    const line =
      lineParts.length === 1 ? lineParts[0] ?? Buffer.alloc(0) : Buffer.concat(lineParts, lineBytes)
    lineParts = []
    lineBytes = 0
    processLine(line)
  }
  const appendSegment = (segment: Buffer) => {
    if (skippingOversized || segment.length === 0) return
    if (lineBytes + segment.length > MAX_LINE_BYTES) {
      skippingOversized = true
      oversized++
      lineParts = []
      lineBytes = 0
      return
    }
    lineParts.push(segment)
    lineBytes += segment.length
  }
  const fd = fs.openSync(filePath, "r")
  try {
    while (position < stat.size) {
      if (cancelled()) throw new Error("read cancelled")
      const want = Math.min(READ_CHUNK, stat.size - position)
      const buffer = Buffer.alloc(want)
      const read = fs.readSync(fd, buffer, 0, want, position)
      if (read <= 0) break
      position += read
      const data = buffer.subarray(0, read)
      let start = 0
      while (start < data.length) {
        const nl = data.indexOf(10, start)
        if (nl === -1) {
          appendSegment(data.subarray(start))
          break
        }
        appendSegment(data.subarray(start, nl))
        finishLine()
        start = nl + 1
      }
      await new Promise<void>((resolve) => setTimeout(resolve, 0))
    }
    if (cancelled()) throw new Error("read cancelled")
    if (!skippingOversized && lineBytes > 0) {
      const line =
        lineParts.length === 1 ? lineParts[0] ?? Buffer.alloc(0) : Buffer.concat(lineParts, lineBytes)
      processLine(line)
    }
  } finally {
    fs.closeSync(fd)
  }
  if (oversized > 0) partial = true
  const totalMatches = totalFullMatches > 0 ? totalFullMatches : totalClauseMatches
  if (cancelled()) throw new Error("read cancelled")
  let turns: VisibleTurn[]
  if (!partial) {
    turns = allTurns
  } else {
    const retained = new Map<number, VisibleTurn>()
    for (const entry of firstEntries) retained.set(entry.index, entry.turn)
    for (const entry of lastEntries) retained.set(entry.index, entry.turn)
    for (const [index, turn] of windowTurns) retained.set(index, turn)
    turns = [...retained.entries()].sort((a, b) => a[0] - b[0]).map((entry) => entry[1])
  }
  const coverage = partial ? "partial" : "complete"
  const known = formatFamily(format) !== "generic" || !format || /infer|generic|jsonl/i.test(format)
  let supported = true
  let reason: string | undefined
  if (family === "generic" && recognized === 0 && turns.length === 0) {
    supported = false
    reason = "Preview is not available for this schema; press Ctrl+O to edit the raw transcript."
  } else if (!known && turns.length === 0) {
    supported = false
    reason = "Preview is not available for this format; press Ctrl+O to edit the raw transcript."
  } else if (turns.length === 0 && malformed > 0 && recognized === 0) {
    supported = false
    reason = "No visible turns could be parsed from this transcript; press Ctrl+O to inspect it raw."
  }
  const result: SessionRead = {
    supported,
    turns,
    reason,
    truncated: partial,
    malformed,
    oversized,
    messageCount: totalMessages,
    coverage,
    totalTurns,
    totalMatches,
    query,
  }
  if (cancelled()) throw new Error("read cancelled")
  visibleCache.set(filePath, {
    mtimeMs: stat.mtimeMs,
    size: stat.size,
    query,
    result,
  })
  while (visibleCache.size > MAX_VISIBLE_CACHE) {
    const first = visibleCache.keys().next().value
    if (first === undefined) break
    visibleCache.delete(first)
  }
  return result
}

const previewCache = new Map<string, { mtimeMs: number; size: number; lines: string[] }>()

function previewTextFromTurns(turns: VisibleTurn[], maxLines: number): string[] {
  const lines: string[] = []
  for (const turn of turns) {
    if (turn.role === "tool") {
      const marker = `[tool ${turn.tool ?? "tool"}]`
      if (lines.length > 0 && lines.at(-1)?.startsWith("Assistant: ")) {
        lines[lines.length - 1] += ` ${marker}`
      } else {
        lines.push(marker)
      }
      continue
    }
    lines.push(`${turn.speaker}: ${clip(turn.text)}`)
  }
  if (lines.length > maxLines) {
    const first = lines.slice(0, 1)
    const tail = lines.slice(lines.length - (maxLines - 1))
    return [...first, "…", ...tail]
  }
  return lines
}

/** A few recent visible turns from a session file for compatible preview helpers. */
export function sessionPreview(session: SessionInfo, maxLines = 8): string[] {
  try {
    const stat = fs.statSync(session.path)
    const cacheKey = `${session.path}|${maxLines}`
    const cached = previewCache.get(cacheKey)
    if (cached && cached.mtimeMs === stat.mtimeMs && cached.size === stat.size) {
      return cached.lines
    }
    const headSize = Math.min(stat.size, 192 * 1024)
    const tailStart = Math.max(0, stat.size - 192 * 1024)
    let text = readSlice(session.path, 0, headSize)
    if (tailStart > 0) {
      const tail = readSlice(session.path, tailStart, stat.size - tailStart)
      const firstNewline = tail.indexOf("\n")
      text += "\n" + (firstNewline >= 0 ? tail.slice(firstNewline + 1) : tail)
    }
    const turns: VisibleTurn[] = []
    const family = formatFamily(session.format)
    let lineNo = 0
    for (const line of text.split("\n")) {
      lineNo++
      const trimmed = line.trim()
      if (!trimmed) continue
      const obj = parseLine(trimmed)
      if (!obj) continue
      const parsed = turnsFromRecord(obj, family, lineNo)
      turns.push(...parsed.turns)
    }
    const lines = previewTextFromTurns(turns, maxLines)
    previewCache.set(cacheKey, { mtimeMs: stat.mtimeMs, size: stat.size, lines })
    return lines
  } catch {
    return []
  }
}

