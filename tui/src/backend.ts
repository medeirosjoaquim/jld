import { execFile, spawnSync } from "node:child_process"
import * as fs from "node:fs"
import * as path from "node:path"
import { promisify } from "node:util"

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
  /** Set by the UI when merging across sources. */
  source?: string
  sourcePath?: string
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
  moveSession(source: string, dest: string, session: SessionInfo): Promise<MoveResult>
  renameSession(session: SessionInfo, title: string): Promise<RenameResult>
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

export class JldBackend implements Backend {
  jld: string

  constructor(jld?: string) {
    this.jld = findJldBinary(jld)
  }

  private async run(args: string[]): Promise<string> {
    try {
      const { stdout } = await execFileAsync(this.jld, args, {
        maxBuffer: 64 * 1024 * 1024,
      })
      return stdout
    } catch (error) {
      throw cleanError(error)
    }
  }

  async listSessions(source: string, query: string): Promise<SessionInfo[]> {
    const args = ["convert", "--source", source, "--list", "--json"]
    if (query.trim()) {
      args.push("--", query.trim())
    }
    const out = await this.run(args)
    const parsed = JSON.parse(out)
    if (!Array.isArray(parsed)) {
      throw new Error("jld returned an unexpected session list")
    }
    return parsed as SessionInfo[]
  }

  async moveSession(source: string, dest: string, session: SessionInfo): Promise<MoveResult> {
    const args = ["convert", "--source", source, "--dest", dest, "--json", "--", session.path]
    const out = await this.run(args)
    const report = JSON.parse(out)
    const target = report.target ?? {}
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
    return renameSession(session, title)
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

function contentTexts(content: unknown): string[] {
  if (typeof content === "string") return content.trim() ? [content] : []
  if (!Array.isArray(content)) return []
  const out: string[] = []
  for (const block of content) {
    if (!block || typeof block !== "object") continue
    const b = block as Record<string, unknown>
    const type = typeof b.type === "string" ? b.type.toLowerCase() : ""
    if (type.includes("text")) {
      if (typeof b.text === "string" && b.text.trim()) out.push(b.text)
    } else if (type === "tool_use" || type === "toolcall" || type === "function_call") {
      const name = typeof b.name === "string" ? b.name : "tool"
      out.push(`[tool ${name}]`)
    } else if (type === "tool_result" || type === "toolresult") {
      const inner = contentTexts(b.content)
      if (inner.length) out.push(`[result] ${inner.join(" ")}`)
    }
  }
  return out
}

function previewFromObject(obj: Record<string, unknown>): string[] {
  const out: string[] = []
  const type = typeof obj.type === "string" ? obj.type : ""
  const message =
    obj.message && typeof obj.message === "object"
      ? (obj.message as Record<string, unknown>)
      : null
  if (type === "user" || type === "assistant") {
    const role = type === "user" ? "You" : "Assistant"
    const texts = contentTexts(message?.content)
    if (texts.length) out.push(`${role}: ${clip(texts.join(" "))}`)
    return out
  }
  if (type === "message" && message) {
    const role = typeof message.role === "string" ? message.role : ""
    if (role === "user" || role === "assistant") {
      const label = role === "user" ? "You" : "Assistant"
      const texts = contentTexts(message.content)
      if (texts.length) out.push(`${label}: ${clip(texts.join(" "))}`)
    }
    return out
  }
  if (type === "response_item" && obj.payload && typeof obj.payload === "object") {
    const p = obj.payload as Record<string, unknown>
    if (p.type === "message") {
      const role = p.role === "user" ? "You" : p.role === "assistant" ? "Assistant" : ""
      const texts = contentTexts(p.content)
      if (role && texts.length) out.push(`${role}: ${clip(texts.join(" "))}`)
    } else if (p.type === "function_call" || p.type === "custom_tool_call") {
      out.push(`[tool ${typeof p.name === "string" ? p.name : "tool"}]`)
    }
  }
  return out
}

/** A few recent visible turns from a session file for the preview pane. */
export function sessionPreview(session: SessionInfo, maxLines = 8): string[] {
  try {
    const stat = fs.statSync(session.path)
    const headSize = Math.min(stat.size, 192 * 1024)
    const tailStart = Math.max(0, stat.size - 192 * 1024)
    let text = readSlice(session.path, 0, headSize)
    if (tailStart > 0) {
      const tail = readSlice(session.path, tailStart, stat.size - tailStart)
      const firstNewline = tail.indexOf("\n")
      text += "\n" + (firstNewline >= 0 ? tail.slice(firstNewline + 1) : tail)
    }
    const preview: string[] = []
    for (const line of text.split("\n")) {
      if (!line.trim()) continue
      const obj = parseLine(line.trim())
      if (!obj) continue
      preview.push(...previewFromObject(obj))
    }
    // Keep the first user turn plus the newest turns.
    if (preview.length > maxLines) {
      const first = preview.slice(0, 1)
      const tail = preview.slice(preview.length - (maxLines - 1))
      return [...first, "…", ...tail]
    }
    return preview
  } catch {
    return []
  }
}
