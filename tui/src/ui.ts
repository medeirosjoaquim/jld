import * as fs from "node:fs"
import * as path from "node:path"
import {
  Dialog,
  Input,
  Listbox,
  type AppOptions,
  type Frame,
  type Key,
  type Rect,
  type StyleInput,
  type RootProps,
  type PrimitiveContext,
  type Controllable,
  controllable,
  createTextEditing,
  definePrimitive,
  clusterAt,
  clusterEnd,
  clusterWidth,
  matchesShortcut,
  paint,
  text,
  truncate,
  widthOf,
  wrap,
} from "tui"
import type { Backend, SessionInfo, SessionRead, VisibleTurn } from "./backend.ts"
import { readVisibleTurns, sanitizeTitle, sanitizeText } from "./backend.ts"
import type { MigrationFormat, Source } from "./config.ts"
import {
  MIGRATION_FORMATS,
  defaultDestinationDir,
  expandHome,
  formatLabel,
  suggestSourceName,
} from "./config.ts"
import {
  buildSummary,
  centerExcerpt,
  filterSessionList,
  highlightRanges,
  parseSearchQuery,
  scoreTextAgainstQuery,
  textMatchesQuery,
  type SummaryLine,
} from "./query.ts"

export interface DialogState {
  kind:
    | "rename"
    | "dest"
    | "add-source"
    | "confirm-remove"
    | "migrate"
    | "help"
    | "sources"
  title: string
  value: string
  placeholder?: string
  hint?: string
  error?: string
  after?: "move" | "migrate"
  targetPath?: string
  targetName?: string
  intent?: "pick" | "remove"
  stage?: "choose" | "confirm"
  targetFormat?: MigrationFormat | "custom"
  destDir?: string
  offset?: number
}

export interface TuiState {
  sources: Source[]
  /** Legacy field kept for compatibility: "__all__" or a source path. */
  selectedSourceValue: string
  /** Source catalog selection, independent of the Here directory filter. */
  sourceScope: "all" | "source"
  scopeSourcePath: string | null
  /** Browsing filter: sessions whose normalized cwd equals the startup directory. */
  hereOnly: boolean
  dest: string
  query: string
  /** The query whose results are currently in `sessions`. */
  resultQuery: string
  sessions: SessionInfo[]
  selectedPath: string
  loading: boolean
  busy: boolean
  error: string
  warning: string
  status: string
  dialog: DialogState | null
  inspectOpen: boolean
  readerMeta: boolean
  listOffset: number
  readerOffset: number
  readerAnchorTurnId: string | null
  readerAnchorDelta: number
  readerAuto: boolean
  readerMatchIndex: number
  turns: VisibleTurn[]
  turnsLoading: boolean
  turnsError: string
  turnsSupported: boolean
  turnsReason: string
  turnsPath: string
  turnsMalformed: number
  turnsOversized: number
  turnsTruncated: boolean
  turnsPartial: boolean
  turnsTotal: number
  turnsTotalMatches: number
  turnsQuery: string
  countsBySource: Record<string, number>
  availableCount: number
  partial: boolean
}

export interface TuiOptions {
  sources: Source[]
  dest?: string
  backend: Backend
  debounceMs?: number
  onQuit?: () => void
  onSave?: (config: { sources: Source[]; dest: string }) => void
  validateDirectory?: (value: string) => string | null
  /** Fixed startup working directory for the Here scope (defaults to process.cwd()). */
  startupCwd?: string
  /** Injectable clock for deterministic captures and tests. */
  now?: () => number
}

export interface Controller {
  state: TuiState
  options: AppOptions
  refresh(): Promise<void>
  onChange(callback: () => void): void
  setEditor(editor: (session: SessionInfo) => string | null): void
  setFocus(focus: (id: string) => void): void
  selected(): SessionInfo | undefined
}

const ALL = "__all__"
const EMPTY_LIST_READ = ""

function normPath(value: string): string {
  return path.resolve(expandHome(value))
}

function safeOneLine(value: string | null | undefined): string {
  if (!value) return ""
  return sanitizeText(String(value)).replace(/\s+/g, " ").trim()
}

function clipCell(value: string, max = 80): string {
  const clean = safeOneLine(value)
  if (max <= 0) return ""
  return widthOf(clean) > max ? truncate(clean, max) : clean
}

function displayDir(value: string): string {
  if (!value) return ""
  const home = process.env.HOME
  const shown = home && value.startsWith(home) ? "~" + value.slice(home.length) : value
  return safeOneLine(shown)
}

function parseDateMs(value?: string | null): number | null {
  if (!value) return null
  const ms = Date.parse(value)
  return Number.isFinite(ms) ? ms : null
}

function sessionActivityMs(session: SessionInfo): number | null {
  const activity = parseDateMs(session.last_activity_at)
  if (activity !== null) return activity
  const updated = parseDateMs(session.updated_at)
  if (updated !== null) return updated
  try {
    const stat = fs.statSync(session.path)
    return Number.isFinite(stat.mtimeMs) ? stat.mtimeMs : null
  } catch {
    return null
  }
}

function localDayNumber(date: Date): number {
  return Math.floor(Date.UTC(date.getFullYear(), date.getMonth(), date.getDate()) / 86_400_000)
}

function localTime(ms: number): string {
  const d = new Date(ms)
  const hh = String(d.getHours()).padStart(2, "0")
  const mm = String(d.getMinutes()).padStart(2, "0")
  return `${hh}:${mm}`
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]

function localDateLabel(ms: number, nowMs: number, includeYearWhenSame = false): string {
  const d = new Date(ms)
  const n = new Date(nowMs)
  const sameYear = d.getFullYear() === n.getFullYear()
  const base = `${MONTHS[d.getMonth()] ?? "?"} ${d.getDate()}`
  if (!sameYear || includeYearWhenSame) return `${base}, ${d.getFullYear()}`
  return base
}

function dateGroupHeader(ms: number, nowMs: number): string {
  const diff = localDayNumber(new Date(nowMs)) - localDayNumber(new Date(ms))
  if (diff === 0) return "Today"
  if (diff === 1) return "Yesterday"
  return localDateLabel(ms, nowMs)
}

function agentLabel(format: string): string {
  const value = format.toLowerCase()
  if (value === "claude-code" || value.includes("claude")) return "Claude"
  if (value === "pi") return "pi"
  if (value === "codex" || value.includes("codex")) return "Codex"
  return format
}

function normalizeSources(sources: Source[]): Source[] {
  return sources.map((source) => ({ ...source }))
}

/** Shortest distinguishing directory label for each cwd; colliding basenames gain parent suffixes. */
export function directoryLabels(sessions: SessionInfo[]): Map<string, string> {
  const groups = new Map<string, Set<string>>()
  for (const session of sessions) {
    if (!session.cwd) continue
    const base = path.basename(session.cwd) || session.cwd
    if (!groups.has(base)) groups.set(base, new Set())
    groups.get(base)?.add(session.cwd)
  }
  const out = new Map<string, string>()
  for (const [base, cwds] of groups) {
    if (cwds.size === 1) {
      out.set(base, base)
      continue
    }
    const list = [...cwds]
    const labels = new Map<string, string>()
    let maxDepth = 1
    for (let depth = 2; depth <= 8; depth++) {
      maxDepth = depth
      const candidates = new Map<string, string>()
      for (const cwd of list) {
        const parts = cwd.split(/[\\/]/).filter(Boolean)
        const suffix = parts.slice(Math.max(0, parts.length - depth)).join("/")
        candidates.set(cwd, suffix || base)
      }
      if (new Set(candidates.values()).size === list.length) {
        for (const [cwd, label] of candidates) labels.set(cwd, label)
        break
      }
    }
    if (labels.size !== list.length) {
      for (const cwd of list) labels.set(cwd, cwd)
    } else {
      for (const cwd of list) {
        if (!labels.has(cwd)) labels.set(cwd, cwd)
      }
    }
    for (const cwd of list) out.set(cwd, labels.get(cwd) ?? base)
    void maxDepth
  }
  return out
}

type ViewMode = "tiny" | "minimal" | "compact" | "stacked" | "wide"

export interface ScreenLayout {
  mode: ViewMode
  columns: number
  rows: number
  header: Rect
  divider: Rect
  footer: Rect
  list: Rect
  find: Rect | null
  summary: Rect | null
  reader: Rect | null
  listDivider: Rect | null
  findDivider: Rect | null
  summaryDivider: Rect | null
  verticalDivider: Rect | null
  compactOneLine: boolean
}

/** Pure responsive layout: resolve height before enabling wide mode. */
export function computeScreenLayout(columns: number, rows: number): ScreenLayout {
  const header: Rect = { x: 0, y: 0, columns, rows: 1 }
  const footer: Rect = { x: 0, y: Math.max(0, rows - 1), columns, rows: 1 }
  const divider: Rect = { x: 0, y: Math.min(1, Math.max(0, rows - 1)), columns, rows: 1 }
  const empty: Rect = { x: 0, y: 0, columns: 0, rows: 0 }
  const base = {
    columns,
    rows,
    header,
    divider,
    footer,
    list: empty,
    find: null,
    summary: null,
    reader: null,
    listDivider: null,
    findDivider: null,
    summaryDivider: null,
    verticalDivider: null,
    compactOneLine: false,
  }
  if (columns < 32 || rows < 8) {
    return { ...base, mode: "tiny" }
  }
  const contentX = 1
  const contentW = Math.max(1, columns - 2)
  const contentY = 2
  const contentH = Math.max(1, rows - 3)
  if (columns >= 120 && rows >= 24) {
    const listW = Math.min(
      Math.max(48, Math.floor((contentW * 46) / 100)),
      Math.max(48, contentW - 22),
    )
    const rightW = Math.max(1, contentW - listW - 1)
    const summaryH = 3
    const listH = Math.max(1, contentH - summaryH - 3)
    const list: Rect = { x: contentX, y: contentY, columns: listW, rows: listH }
    const listDivider: Rect = { x: contentX, y: list.y + list.rows, columns: listW, rows: 1 }
    const find: Rect = { x: contentX, y: listDivider.y + 1, columns: listW, rows: 1 }
    const findDivider: Rect = { x: contentX, y: find.y + 1, columns: listW, rows: 1 }
    const summary: Rect = { x: contentX, y: findDivider.y + 1, columns: listW, rows: summaryH }
    const verticalDivider: Rect = { x: contentX + listW, y: contentY, columns: 1, rows: contentH }
    const reader: Rect = { x: contentX + listW + 1, y: contentY, columns: rightW, rows: contentH }
    return {
      ...base,
      mode: "wide",
      list,
      find,
      summary,
      reader,
      listDivider,
      findDivider,
      verticalDivider,
    }
  }
  if (columns >= 80 && rows >= 20) {
    const summaryH = 3
    const listH = Math.max(1, contentH - summaryH - 3)
    const list: Rect = { x: contentX, y: contentY, columns: contentW, rows: listH }
    const listDivider: Rect = { x: contentX, y: list.y + list.rows, columns: contentW, rows: 1 }
    const find: Rect = { x: contentX, y: listDivider.y + 1, columns: contentW, rows: 1 }
    const findDivider: Rect = { x: contentX, y: find.y + 1, columns: contentW, rows: 1 }
    const summary: Rect = { x: contentX, y: findDivider.y + 1, columns: contentW, rows: summaryH }
    return { ...base, mode: "stacked", list, find, summary, listDivider, findDivider }
  }
  if (columns >= 50 && rows >= 12) {
    const summaryH = rows >= 14 ? 1 : 0
    const sepCount = summaryH > 0 ? 2 : 1
    const listH = Math.max(1, contentH - 1 - sepCount - summaryH)
    const list: Rect = { x: contentX, y: contentY, columns: contentW, rows: listH }
    const listDivider: Rect = { x: contentX, y: list.y + list.rows, columns: contentW, rows: 1 }
    const find: Rect = { x: contentX, y: listDivider.y + 1, columns: contentW, rows: 1 }
    let summary: Rect | null = null
    let findDivider: Rect | null = null
    if (summaryH > 0) {
      findDivider = { x: contentX, y: find.y + 1, columns: contentW, rows: 1 }
      summary = { x: contentX, y: findDivider.y + 1, columns: contentW, rows: summaryH }
    }
    return {
      ...base,
      mode: "compact",
      list,
      find,
      summary,
      listDivider,
      findDivider,
      compactOneLine: list.rows < 8,
    }
  }
  // Minimal picker: input near the top, one-line rows, no summary.
  const find: Rect = { x: contentX, y: contentY, columns: contentW, rows: 1 }
  const list: Rect = {
    x: contentX,
    y: contentY + 1,
    columns: contentW,
    rows: Math.max(1, contentH - 1),
  }
  return { ...base, mode: "minimal", list, find }
}

interface ActionDef {
  id: string
  key: string
  label: string
  description: string
  contexts: Array<"picker" | "inspect">
  priority: number
  footer?: boolean
}

const ACTIONS: ActionDef[] = [
  { id: "inspect", key: "Enter", label: "Inspect", description: "Open the selected session read-only at its matching turn", contexts: ["picker"], priority: 100 },
  { id: "help", key: "F1", label: "Help", description: "Contextual, scrollable help", contexts: ["picker", "inspect"], priority: 95 },
  { id: "sources", key: "F4", label: "Sources", description: "Open the Sources drawer (All, names, directories, counts)", contexts: ["picker"], priority: 90 },
  { id: "migrate", key: "Ctrl+G", label: "Migrate", description: "Copy the selected session to another agent's directory (confirm first)", contexts: ["picker", "inspect"], priority: 85 },
  { id: "select", key: "↑↓", label: "Select", description: "Move through results without moving input focus (no wrap)", contexts: ["picker"], priority: 80 },
  { id: "scope", key: "Tab", label: "All/Here", description: "Toggle the Here directory filter (session cwd equals startup directory) across selected sources", contexts: ["picker"], priority: 75 },
  { id: "scroll", key: "↑↓", label: "Scroll", description: "Scroll the reader; PageUp/PageDown, Home/End also work", contexts: ["inspect"], priority: 95 },
  { id: "match", key: "n/N", label: "Match", description: "Jump to the next/previous matching turn", contexts: ["inspect"], priority: 85 },
  { id: "info", key: "i", label: "Info", description: "Toggle metadata: path, ID, model and timestamps", contexts: ["inspect"], priority: 75 },
  { id: "back", key: "Esc", label: "Back", description: "Return to the picker with the same selection", contexts: ["inspect"], priority: 80 },
  { id: "clear", key: "Esc", label: "Clear", description: "Clear the query or quit when empty", contexts: ["picker"], priority: 70 },
  { id: "add", key: "F2", label: "Add", description: "Add a source directory", contexts: ["picker"], priority: 45, footer: false },
  { id: "remove", key: "F3", label: "Remove", description: "Remove a source (files are never touched; on All opens Sources)", contexts: ["picker"], priority: 40, footer: false },
  { id: "rename", key: "Ctrl+R", label: "Rename", description: "Rename the selected session title (format-aware)", contexts: ["picker"], priority: 35, footer: false },
  { id: "edit", key: "Ctrl+O", label: "Raw edit", description: "Open the raw transcript in $VISUAL/$EDITOR (Ctrl+E alias)", contexts: ["picker"], priority: 30, footer: false },
  { id: "dest", key: "Ctrl+T", label: "Dest", description: "Set the custom destination directory for migration", contexts: ["picker"], priority: 28, footer: false },
  { id: "copy", key: "Ctrl+Y", label: "Copy path", description: "Copy the selected session path to the clipboard", contexts: ["picker"], priority: 26, footer: false },
  { id: "refresh", key: "Ctrl+L", label: "Refresh", description: "Rebuild the catalog for the active scope and retry stale background refreshes", contexts: ["picker"], priority: 24, footer: false },
  { id: "quit", key: "Ctrl+C", label: "Quit", description: "Quit cleanly and restore the terminal", contexts: ["picker", "inspect"], priority: 20, footer: false },
]

function helpLines(context: "picker" | "inspect"): string[] {
  const lines: string[] = []
  lines.push(context === "inspect" ? "Inspect (read-only conversation)" : "Picker")
  for (const action of ACTIONS) {
    if (!action.contexts.includes(context)) continue
    lines.push(`  ${action.key.padEnd(18)} ${action.description}`)
  }
  lines.push("  type / paste / Backspace / ←→ / Home End   Edit the query")
  lines.push("  Tab / Shift+Tab    Toggle the Here directory filter (session cwd matches startup cwd)")
  if (context === "picker") {
    lines.push("  Esc                Close overlay → exit Inspect → clear query → quit")
  }
  lines.push("")
  lines.push("Changed from the sidebar version")
  lines.push("  Single-letter actions (a, x, r, o, e, m, g, q, ?) are retired and type into the query.")
  lines.push("  q no longer quits; Esc quits only when overlays, Inspect and the query are empty.")
  lines.push("  Tab toggles the Here directory filter instead of moving focus; Enter opens Inspect.")
  lines.push("  Ctrl+M is not Migrate (Enter sends carriage return); use Ctrl+G.")
  lines.push("")
  lines.push("Quit: Ctrl+C, or Esc with no overlay, no Inspect, an empty query and no error.")
  lines.push("Sources and destination live in ~/.config/jld-tui/sources.json.")
  return lines
}

export function pickerKeyHelp(context: "picker" | "inspect" = "picker"): string[] {
  return helpLines(context)
}

function centeredRect(frame: Frame, columns: number, rows: number): Rect {
  const width = Math.max(4, Math.min(Math.max(4, columns), frame.rect.columns - 2))
  const height = Math.max(2, Math.min(Math.max(2, rows), frame.rect.rows - 2))
  return {
    x: Math.max(0, Math.floor((frame.rect.columns - width) / 2)),
    y: Math.max(0, Math.floor((frame.rect.rows - height) / 2)),
    columns: width,
    rows: height,
  }
}

function withCue(style: StyleInput, cue: Partial<StyleInput>): StyleInput {
  if (typeof style === "object") return { ...style, ...cue }
  return cue
}

interface QueryInputProps extends RootProps {
  value?: string
  placeholder?: string
  focusable?: boolean
  onValueChange?: (value: string) => void
  onActionKey?: (key: Key, frame: Frame) => boolean
}

interface QueryInputState {
  value: Controllable<string>
  cursor: number
  offset: number
}

interface QueryInputApi {
  edit: (key: Key) => boolean
  clear: () => boolean
}

const QueryInput = definePrimitive({
  name: "query-input",
  raised: true,
  state: (context: PrimitiveContext<QueryInputProps>): QueryInputState => {
    const initial = context.props().value ?? ""
    return {
      value: controllable(
        context,
        "value",
        (props) => props.value,
        initial,
        (props, value, details) => props.onValueChange?.(value),
      ),
      cursor: initial.length,
      offset: 0,
    }
  },
  api: (context: PrimitiveContext<QueryInputProps>, state: QueryInputState): QueryInputApi => {
    const editing = createTextEditing()
    return {
      edit: (key: Key): boolean => {
        if (context.props().focusable === false) return false
        const value = state.value.get()
        const next = editing.edit({ value, cursor: state.cursor }, key)
        if (next === null) return false
        if (next.value === value || state.value.set(next.value, next.reason, key)) {
          state.cursor = next.cursor
          context.redraw()
        }
        return true
      },
      clear: (): boolean => state.value.set("", "clear-press", null),
    }
  },
  slots: (slot, Root) => {
    const Field = slot("field", {
      fill: true,
      focusable: (field) => (field.props as QueryInputProps).focusable !== false,
      acceptsTab: true,
      keys: (key, field) => {
        const props = field.props as QueryInputProps
        if (props.focusable === false) return false
        if (props.onActionKey?.(key, field.frame)) return true
        return field.api.edit(key)
      },
      draw: (field) => {
        const props = field.props as QueryInputProps
        const value = field.state.value.get()
        const cursor = Math.max(0, Math.min(value.length, field.state.cursor))
        field.state.cursor = cursor
        const { x, y, columns } = field.rect
        const theme = field.theme
        if (!value && props.placeholder) {
          text(field.frame, x, y, props.placeholder, theme.muted, field.rect)
        }
        const cursorColumn = widthOf(value.slice(0, cursor))
        let offset = field.state.offset
        if (cursorColumn < offset) offset = cursorColumn
        if (cursorColumn - offset >= columns) offset = cursorColumn - columns + 1
        offset = Math.max(0, offset)
        let at = 0
        let shown = 0
        let from = 0
        let to = value.length
        while (at < value.length) {
          const packed = clusterAt(value, at)
          const w = clusterWidth(packed)
          if (shown + w <= offset) {
            shown += w
            at = clusterEnd(packed)
            from = at
            continue
          }
          if (shown + w > offset + columns) {
            to = at
            break
          }
          shown += w
          at = clusterEnd(packed)
        }
        field.state.offset = offset
        text(field.frame, x, y, value.slice(from, to), 0, field.rect)
        if (field.focused) {
          field.frame.cursor = { x: x + cursorColumn - offset, y }
        }
      },
    })
    return { Root, Field }
  },
})

/** Draw text with highlighted positive query terms, clipped by cell width. */
function drawHighlighted(
  frame: Frame,
  x: number,
  y: number,
  value: string,
  maxColumns: number,
  baseStyle: StyleInput,
  highlightStyle: StyleInput,
  query: string,
) {
  const clean = safeOneLine(value)
  if (maxColumns <= 0 || !clean) return
  const clipped = widthOf(clean) > maxColumns ? truncate(clean, maxColumns) : clean
  const ranges = highlightRanges(clipped, query)
  if (ranges.length === 0) {
    text(frame, x, y, clipped, baseStyle, { x, y, columns: maxColumns, rows: 1 })
    return
  }
  let index = 0
  let column = 0
  const paintRange = (start: number, end: number, style: StyleInput) => {
    if (end <= start) return
    const slice = clipped.slice(start, end)
    const w = widthOf(slice)
    if (w <= 0) return
    text(frame, x + column, y, slice, style, { x, y, columns: maxColumns, rows: 1 })
    column += w
  }
  for (const [start, end] of ranges) {
    if (start > index) paintRange(index, Math.min(start, clipped.length), baseStyle)
    paintRange(Math.max(start, index), Math.min(end, clipped.length), highlightStyle)
    index = Math.max(index, end)
  }
  if (index < clipped.length) paintRange(index, clipped.length, baseStyle)
}

/** Draw wrapped text with highlight ranges per line, clipped to a rect. */
function drawWrappedHighlighted(
  frame: Frame,
  x: number,
  y: number,
  value: string,
  columns: number,
  rows: number,
  baseStyle: StyleInput,
  highlightStyle: StyleInput,
  query: string,
  indent = 0,
): number {
  const clean = sanitizeText(value)
  if (!clean || rows <= 0) return 0
  const width = Math.max(4, columns - indent)
  const wrapped = wrap(clean, width)
  let used = 0
  for (const line of wrapped) {
    if (used >= rows) break
    drawHighlighted(frame, x + indent, y + used, line, width, baseStyle, highlightStyle, query)
    used++
  }
  return used
}

interface ListRow {
  kind: "header" | "session" | "meta"
  text: string
  sessionIndex?: number
  meta?: string
  oneLine?: boolean
}

interface SummaryOptions {
  selected: SessionInfo | undefined
  turns: VisibleTurn[]
  turnsLoading: boolean
  turnsError: string
  turnsSupported: boolean
  turnsReason: string
  query: string
  nowMs: number
}

interface ReaderLayoutLine {
  turnIndex: number
  turnId: string
  kind: "meta" | "speaker" | "text" | "tool" | "blank"
  text: string
  indent: number
  role?: "user" | "assistant" | "tool"
}

interface ReaderLayout {
  key: string
  lines: ReaderLayoutLine[]
  turnStart: Map<string, number>
  matchLine: Map<number, number>
  matchTurns: number[]
  turnIndices: Map<number, number>
}

function buildReaderLayout(
  turns: VisibleTurn[],
  query: string,
  metaVisible: boolean,
  width: number,
  session: SessionInfo | undefined,
  nowMs: number,
): ReaderLayout {
  const clauses = parseSearchQuery(query)
  const positive = clauses.filter((clause) => !clause.exclude)
  const lines: ReaderLayoutLine[] = []
  const turnStart = new Map<string, number>()
  const matchLine = new Map<number, number>()
  const turnIndices = new Map<number, number>()
  const fullMatchTurns: number[] = []
  const clauseMatchTurns: number[] = []
  if (metaVisible && session) {
    const meta: Array<[string, string]> = [
      ["Path", session.path],
      ["ID", session.id],
      ["Model", [session.provider, session.model].filter(Boolean).join(" / ") || "unknown"],
      ["Started", session.started_at ? new Date(session.started_at).toISOString() : "unknown"],
      [
        "Updated",
        parseDateMs(session.last_activity_at) !== null
          ? new Date(parseDateMs(session.last_activity_at) as number).toISOString()
          : session.updated_at
            ? new Date(session.updated_at).toISOString()
            : sessionActivityMs(session) !== null
              ? new Date(sessionActivityMs(session) as number).toISOString()
              : "unknown",
      ],
      [
        "Source",
        session.source
          ? `${session.source} · ${displayDir(session.sourcePath ?? "")}`
          : displayDir(session.sourcePath ?? ""),
      ],
    ]
    for (const [label, raw] of meta) {
      const value = sanitizeText(raw || "unknown").replace(/\n+/g, " ")
      for (const wrappedLine of wrap(`${label}: ${value}`, Math.max(10, width))) {
        lines.push({ turnIndex: -1, turnId: "", kind: "meta", text: wrappedLine, indent: 0 })
      }
    }
    lines.push({ turnIndex: -1, turnId: "", kind: "blank", text: "", indent: 0 })
  }
  const textWidth = Math.max(6, width - 2)
  for (let i = 0; i < turns.length; i++) {
    const turn = turns[i]
    if (!turn) continue
    if (turn.role === "tool") {
      const line = `Tool ${turn.tool ?? "tool"}`
      if (!turnStart.has(turn.id)) {
        turnStart.set(turn.id, lines.length)
        turnIndices.set(i, lines.length)
      }
      const toolLineIndex = lines.length
      lines.push({ turnIndex: i, turnId: turn.id, kind: "tool", text: line, indent: 0, role: "tool" })
      lines.push({ turnIndex: i, turnId: turn.id, kind: "blank", text: "", indent: 0 })
      if (positive.length > 0) {
        const searchText = turn.tool ?? ""
        const score = scoreTextAgainstQuery(searchText, clauses)
        if (score.ok) fullMatchTurns.push(i)
        else if (score.matchedPositive > 0) clauseMatchTurns.push(i)
        if (score.matchedPositive > 0) matchLine.set(i, toolLineIndex)
      }
      continue
    }
    if (!turnStart.has(turn.id)) {
      turnStart.set(turn.id, lines.length)
      turnIndices.set(i, lines.length)
    }
    lines.push({
      turnIndex: i,
      turnId: turn.id,
      kind: "speaker",
      text: turn.role === "user" ? "You" : "Assistant",
      indent: 0,
      role: turn.role,
    })
    const wrapped = wrap(sanitizeText(turn.text), textWidth)
    let firstPositiveLine: number | null = null
    for (const wrappedLine of wrapped) {
      const lineIndex = lines.length
      lines.push({
        turnIndex: i,
        turnId: turn.id,
        kind: "text",
        text: wrappedLine,
        indent: 2,
        role: turn.role,
      })
      if (
        firstPositiveLine === null &&
        positive.length > 0 &&
        scoreTextAgainstQuery(wrappedLine, clauses).matchedPositive > 0
      ) {
        firstPositiveLine = lineIndex
      }
    }
    if (wrapped.length === 0) {
      lines.push({ turnIndex: i, turnId: turn.id, kind: "text", text: "(empty)", indent: 2, role: turn.role })
    }
    lines.push({ turnIndex: i, turnId: turn.id, kind: "blank", text: "", indent: 0 })
    if (positive.length > 0) {
      const score = scoreTextAgainstQuery(turn.text, clauses)
      if (score.ok) fullMatchTurns.push(i)
      else if (score.matchedPositive > 0) clauseMatchTurns.push(i)
      if (score.matchedPositive > 0) {
        matchLine.set(i, firstPositiveLine ?? turnStart.get(turn.id) ?? lines.length)
      }
    }
  }
  const matchTurns = fullMatchTurns.length > 0 ? fullMatchTurns : clauseMatchTurns
  void nowMs
  const key = `${turns.length}|${width}|${query}|${metaVisible}|${session?.path ?? ""}`
  return { key, lines, turnStart, matchLine, matchTurns, turnIndices }
}

export function buildTui(input: TuiOptions): Controller {
  const nowFn = input.now ?? (() => Date.now())
  const startupCwd = normPath(input.startupCwd ?? process.cwd())
  const state: TuiState = {
    sources: normalizeSources(input.sources),
    selectedSourceValue: ALL,
    sourceScope: "all",
    scopeSourcePath: null,
    hereOnly: false,
    dest: input.dest ?? "",
    query: "",
    resultQuery: "",
    sessions: [],
    selectedPath: "",
    loading: false,
    busy: false,
    error: "",
    warning: "",
    status: "",
    dialog: null,
    inspectOpen: false,
    readerMeta: false,
    listOffset: 0,
    readerOffset: 0,
    readerAnchorTurnId: null,
    readerAnchorDelta: 0,
    readerAuto: true,
    readerMatchIndex: 0,
    turns: [],
    turnsLoading: false,
    turnsError: "",
    turnsSupported: true,
    turnsReason: "",
    turnsPath: "",
    turnsMalformed: 0,
    turnsOversized: 0,
    turnsTruncated: false,
    turnsPartial: false,
    turnsTotal: 0,
    turnsTotalMatches: 0,
    turnsQuery: "",
    countsBySource: {},
    availableCount: 0,
    partial: false,
  }
  let listener: (() => void) | null = null
  let lastFrame: Frame | null = null
  let editor: ((session: SessionInfo) => string | null) | null = null
  let focusFn: ((id: string) => void) | null = null
  let searchTimer: ReturnType<typeof setTimeout> | null = null
  let refreshSeq = 0
  let turnsSeq = 0
  const debounceMs = input.debounceMs ?? 30
  const catalogBySource = new Map<string, SessionInfo[]>()
  const turnCache = new Map<string, SessionRead>()
  const MAX_TURN_CACHE = 16
  let lastReaderLayout: ReaderLayout | null = null
  let lastListColumns = -1
  let sessionsVersion = 0
  let listRowCache: { key: string; rows: ListRow[] } | null = null
  let actionKeyRouter: ((key: Key, frame: Frame) => boolean) | null = null

  const notify = () => {
    lastFrame?.redraw()
    listener?.()
  }

  const persist = () => {
    input.onSave?.({
      sources: state.sources.map((source) => ({ ...source })),
      dest: state.dest,
    })
  }

  const sessionMatchesHere = (session: SessionInfo): boolean =>
    Boolean(session.cwd) && normPath(session.cwd ?? "") === startupCwd

  const selectedSource = (): Source | undefined => {
    if (state.sourceScope === "source" && state.scopeSourcePath) {
      return state.sources.find((source) => source.path === state.scopeSourcePath)
    }
    return undefined
  }

  const hereAvailable = (): boolean => {
    if (state.hereOnly) return true
    return activeSources().some((source) =>
      (catalogBySource.get(source.path) ?? []).some(sessionMatchesHere),
    )
  }

  const selected = (): SessionInfo | undefined =>
    state.sessions.find((session) => session.path === state.selectedPath)

  const sessionTitle = (session: SessionInfo): string => {
    const title = safeOneLine(session.title)
    if (title) return title
    if (state.turnsPath === session.path) {
      const first = state.turns.find((turn) => turn.role === "user")
      if (first && safeOneLine(first.text)) return safeOneLine(first.text)
    }
    const firstSegment = session.search_text?.split(" | ")[0]
    if (firstSegment && safeOneLine(firstSegment)) return safeOneLine(firstSegment)
    return "Untitled session"
  }

  const scopeLabel = (): string => {
    const base =
      state.sourceScope === "all"
        ? "All sources"
        : selectedSource()?.name ?? "Source"
    return state.hereOnly ? `${base} · Here` : base
  }

  const activeSources = (): Source[] => {
    if (state.sourceScope === "all") return state.sources
    const source = selectedSource()
    return source ? [source] : []
  }

  const scopeValue = (): string => {
    if (state.sourceScope === "source" && state.scopeSourcePath) return state.scopeSourcePath
    return ALL
  }

  const focusSearch = () => focusFn?.("search")

  const clearTransientStatus = () => {
    state.status = ""
  }

  const tagSession = (session: SessionInfo, source: Source): SessionInfo => ({
    ...session,
    title: session.title ? safeOneLine(session.title) : session.title,
    cwd: session.cwd ? safeOneLine(session.cwd) : session.cwd,
    model: session.model ? safeOneLine(session.model) : session.model,
    provider: session.provider ? safeOneLine(session.provider) : session.provider,
    source: source.name,
    sourcePath: source.path,
    search_text: session.search_text,
    last_activity_at: session.last_activity_at,
  })

  function rebuildVisibleSessions(
    outcomes: Array<{ source: Source; filtered?: SessionInfo[]; all?: SessionInfo[]; error?: string }>,
    query: string,
  ): { sessions: SessionInfo[]; failures: string[]; stale: string[]; counts: Record<string, number> } {
    const sessions: SessionInfo[] = []
    const failures: string[] = []
    const stale: string[] = []
    const counts: Record<string, number> = {}
    const seenPaths = new Set<string>()
    const inHere = (session: SessionInfo) => !state.hereOnly || sessionMatchesHere(session)
    for (const outcome of outcomes) {
      const source = outcome.source
      if (!outcome.error && outcome.all) {
        catalogBySource.set(source.path, outcome.all)
        counts[source.path] = outcome.all.filter(inHere).length
      } else {
        counts[source.path] = (catalogBySource.get(source.path) ?? []).filter(inHere).length
      }
      let listed: SessionInfo[] = []
      if (!outcome.error) {
        listed = outcome.filtered ?? (outcome.all ?? [])
      } else {
        failures.push(`${source.name}: ${outcome.error}`)
        const cached = catalogBySource.get(source.path)
        if (cached) {
          listed = query.trim() ? filterSessionList(cached, query) : cached
          stale.push(`${source.name}: ${outcome.error}`)
        }
      }
      listed = listed.filter(inHere)
      for (const session of listed) {
        if (seenPaths.has(session.path)) continue
        seenPaths.add(session.path)
        sessions.push(tagSession(session, source))
      }
    }
    return { sessions, failures, stale, counts }
  }

  const refresh = async () => {
    const seq = ++refreshSeq
    state.loading = true
    notify()
    try {
      const sources = activeSources()
      const query = state.query
      const outcomes = await Promise.all(
        sources.map(async (source) => {
          try {
            const [filtered, all] = await Promise.all([
              input.backend.listSessions(source.path, query),
              input.backend.allSessions
                ? input.backend.allSessions(source.path)
                : input.backend.listSessions(source.path, ""),
            ])
            return { source, filtered, all }
          } catch (error) {
            return {
              source,
              error: error instanceof Error ? error.message : String(error),
            }
          }
        }),
      )
      if (seq !== refreshSeq) return
      // Also keep counts for sources outside the active scope for the Sources drawer.
      const countOnly = await Promise.all(
        state.sources
          .filter((source) => !sources.some((item) => item.path === source.path))
          .map(async (source) => {
            try {
              const all = input.backend.allSessions
                ? await input.backend.allSessions(source.path)
                : await input.backend.listSessions(source.path, "")
              return { source, all }
            } catch {
              return { source, all: catalogBySource.get(source.path) }
            }
          }),
      )
      if (seq !== refreshSeq) return
      const merged = rebuildVisibleSessions(outcomes, query)
      const inHere = (session: SessionInfo) => !state.hereOnly || sessionMatchesHere(session)
      for (const extra of countOnly) {
        if (extra.all) {
          catalogBySource.set(extra.source.path, extra.all)
          merged.counts[extra.source.path] = extra.all.filter(inHere).length
        } else {
          merged.counts[extra.source.path] =
            (catalogBySource.get(extra.source.path) ?? []).filter(inHere).length
        }
      }
      if (query.trim()) {
        // Preserve backend ordering per source: no regrouping or re-sorting here.
      } else {
        merged.sessions.sort((a, b) => {
          const ta = sessionActivityMs(a) ?? -Infinity
          const tb = sessionActivityMs(b) ?? -Infinity
          return (
            tb - ta ||
            (a.source ?? "").localeCompare(b.source ?? "") ||
            a.path.localeCompare(b.path) ||
            a.id.localeCompare(b.id)
          )
        })
      }
      const previousResultQuery = state.resultQuery
      const queryChanged = query !== previousResultQuery
      const previousPath = state.selectedPath
      const previousIndex = state.sessions.findIndex((session) => session.path === previousPath)
      state.sessions = merged.sessions
      sessionsVersion++
      state.resultQuery = query
      state.countsBySource = merged.counts
      state.availableCount = activeSources().reduce(
        (sum, source) => sum + (merged.counts[source.path] ?? 0),
        0,
      )
      const backendErrors = input.backend.refreshErrors?.() ?? {}
      const backendStale = state.sources
        .filter((source) => backendErrors[source.path])
        .map((source) => `${source.name}: ${backendErrors[source.path]}`)
      const stale = [...new Set([...merged.stale, ...backendStale])]
      state.partial = merged.failures.length > 0 || stale.length > 0
      state.warning =
        stale.length > 0 ? `Stale: ${stale.join("; ")} (Ctrl+L retry)` : ""
      state.loading = false
      if (merged.failures.length > 0 && merged.sessions.length === 0) {
        state.error = `Cannot list sessions: ${merged.failures.join(" · ")}`
      } else {
        state.error = ""
      }
      let next: SessionInfo | undefined
      if (queryChanged) {
        next = state.sessions[0]
      } else {
        next = state.sessions.find((session) => session.path === previousPath)
        if (!next && state.sessions.length > 0) {
          const nearest = Math.min(Math.max(previousIndex, 0), state.sessions.length - 1)
          next = state.sessions[nearest]
        }
      }
      const selectionChanged = (next?.path ?? "") !== previousPath
      state.selectedPath = next?.path ?? ""
      state.selectedSourceValue = scopeValue()
      if (!next) {
        state.listOffset = 0
        state.turns = []
        lastReaderLayout = null
        state.turnsPath = ""
        state.turnsLoading = false
        state.turnsError = ""
        state.turnsPartial = false
        state.turnsTotal = 0
        state.turnsTotalMatches = 0
        state.inspectOpen = false
        void loadSelectedTurns()
      } else if (selectionChanged || queryChanged) {
        state.listOffset = 0
        state.readerAuto = true
        state.readerMeta = false
        state.readerMatchIndex = 0
        void loadSelectedTurns()
      } else {
        void loadSelectedTurns(true, true)
      }
    } catch (error) {
      if (seq !== refreshSeq) return
      state.loading = false
      if (state.sessions.length === 0) {
        state.error = error instanceof Error ? error.message : String(error)
      } else {
        const backendErrors = input.backend.refreshErrors?.() ?? {}
        const stale = state.sources
          .filter((source) => backendErrors[source.path])
          .map((source) => `${source.name}: ${backendErrors[source.path]}`)
        state.warning = `Stale: ${[...new Set([...stale, "catalog refresh failed"])].join("; ")} (Ctrl+L retry)`
      }
    }
    notify()
  }

  const scheduleSearch = (value: string) => {
    state.query = value
    state.readerAuto = true
    state.readerMatchIndex = 0
    clearTransientStatus()
    if (searchTimer) clearTimeout(searchTimer)
    // Invalidate any in-flight refresh for the previous query immediately, not only when
    // the debounce timer fires.
    refreshSeq++
    notify()
    if (debounceMs <= 0) {
      void refresh()
      return
    }
    searchTimer = setTimeout(() => {
      searchTimer = null
      void refresh()
    }, debounceMs)
  }

  const clearQuery = () => {
    if (!state.query) return
    state.query = ""
    state.readerAuto = true
    clearTransientStatus()
    if (searchTimer) clearTimeout(searchTimer)
    refreshSeq++
    notify()
    void refresh()
  }

  const moveSelection = (delta: number, absolute?: number) => {
    if (state.sessions.length === 0) return
    const current = state.sessions.findIndex((session) => session.path === state.selectedPath)
    let next = absolute !== undefined ? absolute : current + delta
    if (next < 0) next = 0
    if (next >= state.sessions.length) next = state.sessions.length - 1
    if (next === current) return
    state.selectedPath = state.sessions[next]?.path ?? ""
    state.selectedSourceValue = scopeValue()
    state.readerAuto = true
    state.readerMeta = false
    state.readerMatchIndex = 0
    clearTransientStatus()
    notify()
    void loadSelectedTurns()
  }

  const moveSelectionPage = (direction: -1 | 1) => {
    const frame = lastFrame
    const layout = frame ? computeScreenLayout(frame.rect.columns, frame.rect.rows) : null
    const rows = layout?.mode === "minimal" ? 5 : layout && layout.list.rows > 4 ? layout.list.rows - 2 : 5
    moveSelection(direction * Math.max(1, Math.floor(rows / (layout?.mode === "compact" ? 2 : 2))))
  }

  const applySourceScope = (scope: "all" | "source", sourcePath: string | null) => {
    const changed = state.sourceScope !== scope || state.scopeSourcePath !== sourcePath
    state.sourceScope = scope
    state.scopeSourcePath = sourcePath
    state.selectedSourceValue = scopeValue()
    if (!changed) return
    state.listOffset = 0
    state.readerAuto = true
    state.readerMatchIndex = 0
    state.status = ""
    state.error = ""
    notify()
    void refresh()
  }

  const selectSourceInScope = (value: string) => {
    if (value === ALL) {
      applySourceScope("all", null)
      return
    }
    const source = state.sources.find((item) => item.path === value)
    if (!source) return
    applySourceScope("source", source.path)
  }

  const toggleHere = () => {
    if (!hereAvailable()) return
    state.hereOnly = !state.hereOnly
    state.listOffset = 0
    state.readerAuto = true
    state.readerMatchIndex = 0
    state.status = ""
    state.error = ""
    notify()
    void refresh()
  }

  const loadSelectedTurns = async (force = false, quiet = false) => {
    const session = selected()
    const seq = ++turnsSeq
    if (!session) {
      state.turns = []
      lastReaderLayout = null
      state.turnsPath = ""
      state.turnsLoading = false
      state.turnsError = ""
      state.turnsSupported = true
      state.turnsReason = ""
      state.turnsMalformed = 0
      state.turnsOversized = 0
      state.turnsTruncated = false
      state.turnsPartial = false
      state.turnsTotal = 0
      state.turnsTotalMatches = 0
      state.turnsQuery = ""
      notify()
      return
    }
    const pathKey = session.path
    const requestQuery = state.query
    const cached = turnCache.get(pathKey)
    const cachedComplete = cached ? (cached.coverage ?? "complete") === "complete" : false
    const cachedUsable = Boolean(
      cached && (cachedComplete || (cached.query ?? "") === requestQuery),
    )
    const needsPartialQuery = state.turnsPartial && state.turnsQuery !== requestQuery
    if (cachedUsable && cached) {
      if (!quiet) {
        const partial = (cached.coverage ?? (cached.truncated ? "partial" : "complete")) === "partial"
        state.turns = cached.turns
        lastReaderLayout = null
        state.turnsPath = pathKey
        state.turnsSupported = cached.supported
        state.turnsReason = cached.reason ?? ""
        state.turnsMalformed = cached.malformed ?? 0
        state.turnsOversized = cached.oversized ?? 0
        state.turnsTruncated = partial
        state.turnsPartial = partial
        state.turnsTotal = cached.totalTurns ?? cached.turns.length
        state.turnsTotalMatches = cached.totalMatches ?? 0
        state.turnsQuery = cached.query ?? requestQuery
        state.turnsError = ""
        state.turnsLoading = false
        if (cached.messageCount !== undefined && session.message_count !== cached.messageCount) {
          session.message_count = cached.messageCount
        }
        notify()
      }
      if (!force && quiet) return
    } else if (quiet && !force && state.turnsPath === pathKey && !needsPartialQuery) {
      return
    } else if (!quiet) {
      state.turns = []
      lastReaderLayout = null
      state.turnsPath = pathKey
      state.turnsSupported = true
      state.turnsReason = ""
      state.turnsMalformed = 0
      state.turnsOversized = 0
      state.turnsTruncated = false
      state.turnsPartial = false
      state.turnsTotal = 0
      state.turnsTotalMatches = 0
      state.turnsQuery = requestQuery
      state.turnsError = ""
      state.turnsLoading = true
      notify()
    }
    const shouldCancel = () => seq !== turnsSeq || selected()?.path !== pathKey
    try {
      const read: SessionRead = input.backend.readSession
        ? await input.backend.readSession(session, requestQuery, { shouldCancel })
        : await readVisibleTurns(session.path, session.format, {
            query: requestQuery,
            shouldCancel,
          })
      if (seq !== turnsSeq) return
      const current = selected()
      if (!current || current.path !== pathKey) return
      turnCache.delete(pathKey)
      turnCache.set(pathKey, read)
      while (turnCache.size > MAX_TURN_CACHE) {
        const oldest = turnCache.keys().next().value
        if (oldest === undefined) break
        turnCache.delete(oldest)
      }
      const partial = (read.coverage ?? (read.truncated ? "partial" : "complete")) === "partial"
      state.turns = read.turns
      lastReaderLayout = null
      state.turnsPath = pathKey
      state.turnsSupported = read.supported
      state.turnsReason = read.reason ?? ""
      state.turnsMalformed = read.malformed ?? 0
      state.turnsOversized = read.oversized ?? 0
      state.turnsTruncated = partial
      state.turnsPartial = partial
      state.turnsTotal = read.totalTurns ?? read.turns.length
      state.turnsTotalMatches = read.totalMatches ?? 0
      state.turnsQuery = requestQuery
      state.turnsError = ""
      state.turnsLoading = false
      if (read.messageCount !== undefined && current.message_count !== read.messageCount) {
        current.message_count = read.messageCount
        sessionsVersion++
      }
      if (read.branch !== undefined && current.branch !== read.branch) {
        current.branch = read.branch
        sessionsVersion++
      }
      notify()
    } catch (error) {
      if (seq !== turnsSeq) return
      const current = selected()
      if (!current || current.path !== pathKey) return
      if (error instanceof Error && error.message === "read cancelled") return
      turnCache.delete(pathKey)
      state.turns = []
      lastReaderLayout = null
      state.turnsPath = pathKey
      state.turnsLoading = false
      state.turnsPartial = false
      state.turnsTotal = 0
      state.turnsTotalMatches = 0
      state.turnsError = error instanceof Error ? error.message : String(error)
      state.turnsSupported = true
      notify()
    }
  }

  const reloadCatalog = async () => {
    const backendErrors = input.backend.refreshErrors?.() ?? {}
    const targets = new Set(activeSources().map((source) => source.path))
    for (const source of state.sources) {
      if (backendErrors[source.path]) targets.add(source.path)
    }
    const sources = [...targets]
    state.status = "Refreshing catalog…"
    state.error = ""
    notify()
    try {
      if (input.backend.reload && sources.length > 0) {
        await Promise.all(sources.map((source) => input.backend.reload?.(source)))
      }
      await refresh()
      void loadSelectedTurns(true, true)
      state.status = "Catalog refreshed"
      notify()
    } catch (error) {
      state.error = error instanceof Error ? error.message : String(error)
      notify()
    }
  }

  const openDialog = (dialog: DialogState) => {
    if (state.dialog) state.error = ""
    state.dialog = dialog
    notify()
  }

  const closeDialog = () => {
    state.dialog = null
    state.error = ""
    notify()
  }

  const openAddSource = () => {
    openDialog({
      kind: "add-source",
      title: "Add source",
      value: "",
      placeholder: "/path/to/sessions",
      hint: "Directory of LLM sessions · Enter adds · Esc cancels",
    })
  }

  const openRemoveSource = (source: Source) => {
    openDialog({
      kind: "confirm-remove",
      title: "Remove source",
      value: "remove",
      targetPath: source.path,
      targetName: source.name,
      hint: "Session files are never touched · Enter removes · Esc cancels",
    })
  }

  const openRemoveSelected = () => {
    if (state.sourceScope === "all") {
      openSourcesDrawer("remove")
      return
    }
    const source = selectedSource()
    if (!source) {
      state.error = "Select a source to remove"
      notify()
      return
    }
    openRemoveSource(source)
  }

  const openSourcesDrawer = (intent: "pick" | "remove" = "pick") => {
    const current = scopeValue()
    openDialog({
      kind: "sources",
      title: intent === "remove" ? "Remove source — choose one" : "Sources",
      value: current,
      intent,
      hint:
        intent === "remove"
          ? "↑↓ choose · Enter confirms removal · Esc cancels"
          : "↑↓ choose · Enter applies · Esc cancels",
    })
  }

  const confirmRemove = () => {
    const dialog = state.dialog
    if (!dialog || dialog.kind !== "confirm-remove") return
    const target = state.sources.find((source) => source.path === dialog.targetPath)
    if (!target) {
      closeDialog()
      return
    }
    const wasActive =
      state.sourceScope === "source" && selectedSource()?.path === target.path
    state.sources = state.sources.filter((source) => source.path !== target.path)
    if (input.backend.invalidateSource) input.backend.invalidateSource(target.path)
    catalogBySource.delete(target.path)
    delete state.countsBySource[target.path]
    const prefix = target.path.endsWith(path.sep) ? target.path : target.path + path.sep
    for (const key of [...turnCache.keys()]) {
      if (key.startsWith(prefix)) turnCache.delete(key)
    }
    state.dialog = null
    state.error = ""
    state.status = `Removed source ${target.name} (files untouched)`
    if (wasActive) {
      state.sourceScope = "all"
      state.scopeSourcePath = null
      state.selectedSourceValue = ALL
      state.sessions = []
      sessionsVersion++
      state.selectedPath = ""
      state.turns = []
      state.turnsPath = ""
    } else if (state.selectedSourceValue === target.path) {
      state.selectedSourceValue = scopeValue()
    }
    state.availableCount = Object.values(state.countsBySource).reduce((sum, value) => sum + value, 0)
    persist()
    notify()
    void refresh()
  }

  const openDialogError = (message: string) => {
    state.error = message
    if (state.dialog) state.dialog.error = message
    notify()
  }

  const startRename = () => {
    const session = selected()
    if (!session) {
      state.error = "Select a session first"
      notify()
      return
    }
    openDialog({
      kind: "rename",
      title: "Rename session",
      value: session.title ?? "",
      placeholder: "New session title",
      hint: "Enter saves · Esc cancels",
    })
  }

  const startDest = (after?: "migrate" | "move") => {
    openDialog({
      kind: "dest",
      title: "Destination directory",
      value: state.dest,
      placeholder: "/path/to/destination/sessions",
      hint: "Custom destination directory · Enter saves · Esc cancels",
      after,
    })
  }

  const migrationItems = () => [
    ...MIGRATION_FORMATS.map((item) => ({
      value: item.format,
      label: `${formatLabel(item.format).padEnd(11)} ${displayDir(defaultDestinationDir(item.format))}`,
    })),
    {
      value: "custom",
      label: `Custom dir  ${state.dest ? displayDir(state.dest) : "(choose a folder)"}`,
    },
  ]

  const startMigrate = () => {
    const session = selected()
    if (!session) {
      state.error = "Select a session first"
      notify()
      return
    }
    const preferred: MigrationFormat =
      session.format === "claude-code"
        ? "pi"
        : session.format === "pi"
          ? "codex"
          : "claude-code"
    openDialog({
      kind: "migrate",
      title: "Copy session to another agent",
      value: preferred,
      stage: "choose",
      hint: "Choose a target agent · Enter continues · Esc cancels · source stays untouched",
    })
  }

  const chooseMigrateTarget = (choice: string) => {
    const dialog = state.dialog
    if (!dialog || dialog.kind !== "migrate") return
    if (choice === "custom") {
      if (!state.dest.trim()) {
        state.dialog = null
        startDest("migrate")
        return
      }
      state.dialog = {
        kind: "migrate",
        title: "Confirm copy",
        value: "copy",
        stage: "confirm",
        targetFormat: "custom",
        destDir: state.dest,
        hint: "Enter copies · Esc cancels · source stays untouched",
      }
      notify()
      return
    }
    const target = choice as MigrationFormat
    state.dialog = {
      kind: "migrate",
      title: "Confirm copy",
      value: "copy",
      stage: "confirm",
      targetFormat: target,
      destDir: defaultDestinationDir(target),
      hint: "Enter copies · Esc cancels · source stays untouched",
    }
    notify()
  }

  const confirmMigrate = async () => {
    const dialog = state.dialog
    if (!dialog || dialog.kind !== "migrate" || dialog.stage !== "confirm") return
    const session = selected()
    if (!session) {
      state.dialog = null
      state.error = "Selected session is no longer available; refresh and choose again"
      notify()
      return
    }
    const targetFormat = dialog.targetFormat ?? "claude-code"
    const destDir =
      targetFormat === "custom"
        ? state.dest
        : dialog.destDir ?? defaultDestinationDir(targetFormat)
    if (!destDir.trim()) {
      openDialogError("Destination directory cannot be empty")
      return
    }
    const sourcePath =
      session.sourcePath ??
      selectedSource()?.path ??
      state.scopeSourcePath ??
      state.sources[0]?.path ??
      ""
    if (!sourcePath) {
      state.dialog = null
      state.error = "Source directory is unavailable"
      notify()
      return
    }
    const fromLabel = agentLabel(session.format)
    const toLabel = targetFormat === "custom" ? "Custom dir" : formatLabel(targetFormat)
    state.dialog = null
    state.busy = true
    state.error = ""
    state.status = `Copying ${fromLabel} → ${toLabel}…`
    notify()
    try {
      const result = await input.backend.moveSession(
        sourcePath,
        destDir,
        session,
        targetFormat === "custom" ? undefined : targetFormat,
      )
      state.busy = false
      const where = result.targetPath ?? destDir
      state.status = `Copied ${fromLabel} → ${toLabel}: wrote ${where} (${result.lines} lines${result.checkValid ? ", check valid" : ""})`
      if (result.warnings.length) state.status += ` · ${result.warnings[0]}`
      state.error = ""
    } catch (error) {
      state.busy = false
      state.error = error instanceof Error ? error.message : String(error)
      state.status = ""
    }
    notify()
  }

  const editSelected = () => {
    const session = selected()
    if (!session) {
      state.error = "Select a session first"
      notify()
      return
    }
    if (!editor) {
      state.error = "No editor configured (set $EDITOR or $VISUAL)"
      notify()
      return
    }
    const problem = editor(session)
    if (problem) {
      state.error = problem
      state.status = ""
    } else {
      state.status = `Edited raw transcript ${session.path}`
      state.error = ""
      void refresh()
    }
    notify()
  }

  const submitDialog = async (rawValue: string) => {
    const dialog = state.dialog
    if (!dialog) return
    if (dialog.kind === "confirm-remove") {
      confirmRemove()
      return
    }
    if (dialog.kind === "rename") {
      const value = sanitizeTitle(rawValue)
      if (!value) {
        openDialogError("Title cannot be empty")
        return
      }
      const session = selected()
      if (!session) {
        state.dialog = null
        notify()
        return
      }
      try {
        const result = await input.backend.renameSession(session, value)
        state.dialog = null
        state.status = `Renamed to "${result.title}"`
        state.error = ""
        await refresh()
      } catch (error) {
        openDialogError(error instanceof Error ? error.message : String(error))
      }
      return
    }
    if (dialog.kind === "add-source") {
      const raw = rawValue.trim()
      if (!raw) {
        openDialogError("Directory cannot be empty")
        return
      }
      const expanded = expandHome(raw)
      const problem = input.validateDirectory?.(expanded) ?? null
      if (problem) {
        openDialogError(problem)
        return
      }
      if (state.sources.some((source) => normPath(source.path) === normPath(expanded))) {
        openDialogError("That source is already in the list")
        return
      }
      const name = suggestSourceName(expanded, state.sources)
      const source = { name, path: expanded }
      state.sources.push(source)
      state.sourceScope = "source"
      state.scopeSourcePath = expanded
      state.selectedSourceValue = expanded
      state.dialog = null
      state.error = ""
      state.status = `Added source ${name}`
      state.sessions = []
      sessionsVersion++
      state.selectedPath = ""
      state.turns = []
      state.turnsPath = ""
      persist()
      notify()
      await refresh()
      return
    }
    if (dialog.kind === "dest") {
      const value = rawValue.trim()
      if (!value) {
        openDialogError("Directory cannot be empty")
        return
      }
      state.dest = expandHome(value)
      state.dialog = null
      state.error = ""
      state.status = `Destination set to ${displayDir(state.dest)}`
      persist()
      notify()
      if (dialog.after === "migrate") {
        state.dialog = {
          kind: "migrate",
          title: "Confirm copy",
          value: "copy",
          stage: "confirm",
          targetFormat: "custom",
          destDir: state.dest,
          hint: "Enter copies · Esc cancels · source stays untouched",
        }
        notify()
      }
    }
  }

  const quit = () => {
    if (input.onQuit) input.onQuit()
    else process.exit(0)
  }

  const openInspect = () => {
    const session = selected()
    if (!session) return
    state.inspectOpen = true
    state.readerAuto = true
    state.readerMeta = false
    state.readerMatchIndex = 0
    clearTransientStatus()
    notify()
  }

  const closeInspect = () => {
    state.inspectOpen = false
    clearTransientStatus()
    notify()
  }

  const currentReaderContext = () => {
    const frame = lastFrame
    if (!frame) return null
    const layout = computeScreenLayout(frame.rect.columns, frame.rect.rows)
    const width = layout.mode === "wide" && layout.reader
      ? Math.max(4, layout.reader.columns - 1)
      : layout.mode === "tiny"
        ? 0
        : Math.max(10, frame.rect.columns - 2)
    return { frame, layout, width }
  }

  const readerLayoutNow = (): ReaderLayout | null => {
    const ctx = currentReaderContext()
    if (!ctx) return null
    const session = selected()
    const cache = lastReaderLayout
    if (
      cache &&
      cache.key ===
        `${state.turns.length}|${ctx.width}|${state.query}|${state.readerMeta && state.inspectOpen}|${session?.path ?? ""}`
    ) {
      return cache
    }
    const built = buildReaderLayout(
      state.turns,
      state.query,
      state.readerMeta && state.inspectOpen,
      ctx.width,
      session,
      nowFn(),
    )
    lastReaderLayout = built
    return built
  }

  const setReaderScroll = (offset: number, layout: ReaderLayout, viewportHeight: number) => {
    const max = Math.max(0, layout.lines.length - Math.max(1, viewportHeight))
    const clamped = Math.min(max, Math.max(0, offset))
    state.readerOffset = clamped
    const line = layout.lines[clamped]
    if (line && line.turnId) {
      const start = layout.turnStart.get(line.turnId) ?? clamped
      state.readerAnchorTurnId = line.turnId
      state.readerAnchorDelta = Math.max(0, clamped - start)
    } else if (line) {
      // Blank/meta line: keep the next turn as the anchor with zero delta.
      const nextLine = layout.lines.slice(clamped).find((item) => item.turnId)
      if (nextLine) {
        state.readerAnchorTurnId = nextLine.turnId
        state.readerAnchorDelta = 0
      }
    }
    state.readerAuto = false
  }

  const readerViewportHeight = (): number => {
    const ctx = currentReaderContext()
    if (!ctx) return 10
    if (ctx.layout.mode === "wide" && ctx.layout.reader) {
      return Math.max(1, ctx.layout.reader.rows - 2)
    }
    return Math.max(1, ctx.frame.rect.rows - 5)
  }

  const scrollReader = (delta: number, absolute?: number) => {
    const layout = readerLayoutNow()
    if (!layout) return
    const viewport = readerViewportHeight()
    const next = absolute !== undefined ? absolute : state.readerOffset + delta
    setReaderScroll(next, layout, viewport)
    notify()
  }

  const jumpReaderMatch = (direction: 1 | -1) => {
    const layout = readerLayoutNow()
    if (!layout || layout.matchTurns.length === 0) return
    const total = layout.matchTurns.length
    let index = state.readerMatchIndex
    if (direction > 0) index = Math.min(total - 1, index + 1)
    else index = Math.max(0, index - 1)
    state.readerMatchIndex = index
    const turnIndex = layout.matchTurns[index]
    const turn = turnIndex !== undefined ? state.turns[turnIndex] : undefined
    if (turn) {
      const turnStartLine = layout.turnStart.get(turn.id) ?? layout.turnIndices.get(turnIndex ?? -1) ?? 0
      const start =
        turnIndex !== undefined ? layout.matchLine.get(turnIndex) ?? turnStartLine : turnStartLine
      const viewport = readerViewportHeight()
      setReaderScroll(Math.max(0, start - 2), layout, viewport)
    }
    notify()
  }

  const view = (frame: Frame) => {
    lastFrame = frame
    const columns = frame.rect.columns
    const rows = frame.rect.rows
    const nowMs = nowFn()
    const layout = computeScreenLayout(columns, rows)
    const matchHighlight: StyleInput = withCue(frame.theme.match, { bold: true, underline: true })
    const separator = (rect: Rect | null) => {
      if (!rect || rect.rows <= 0) return
      text(frame, rect.x, rect.y, "─".repeat(Math.max(0, rect.columns)), frame.theme.muted, rect)
    }

    if (layout.mode === "tiny") {
      const hint = "Resize to at least 32×8"
      const x = Math.max(0, Math.floor((columns - widthOf(hint)) / 2))
      text(frame, x, Math.floor(rows / 2), hint, frame.theme.warning)
      const quitHint = "Ctrl+C quits"
      text(
        frame,
        Math.max(0, Math.floor((columns - widthOf(quitHint)) / 2)),
        Math.min(rows - 1, Math.floor(rows / 2) + 1),
        quitHint,
        frame.theme.muted,
      )
      return
    }

    const session = selected()
    const filteredCount = state.sessions.length
    const refreshing = state.loading || (input.backend.refreshing?.(undefined) ?? false)
    const countLabel = state.query.trim()
      ? `${filteredCount} of ${state.availableCount}`
      : `${state.availableCount}`
    // Header.
    const jld = "JLD"
    text(frame, 1, 0, jld, frame.theme.primary, { x: 0, y: 0, columns, rows: 1 })
    const titleX = 1 + widthOf(jld) + 2
    if (columns >= 36) {
      text(frame, titleX, 0, state.inspectOpen ? "Inspect" : "Sessions", frame.theme.heading, layout.header)
    }
    let right = `${countLabel} · ${scopeLabel()}`
    if (state.partial) right += " · partial"
    if (refreshing) right += " · Refreshing…"
    const rightText = clipCell(right, Math.max(0, columns - titleX - 10))
    const rightX = Math.max(0, columns - widthOf(rightText) - 1)
    if (rightX > titleX + 4) {
      text(frame, rightX, 0, rightText, frame.theme.muted, layout.header)
    }
    separator(layout.divider)

    if (!(state.inspectOpen && layout.mode !== "wide")) {
    const queryTrim = state.query.trim()
    const searchCrossDay =
      queryTrim.length > 0 &&
      new Set(
        state.sessions
          .map((item) => sessionActivityMs(item))
          .filter((value): value is number => value !== null)
          .map((ms) => localDayNumber(new Date(ms))),
      ).size > 1
    const compactMeta = layout.mode === "compact" || layout.mode === "minimal"
    const oneLine = layout.mode === "minimal" || (layout.mode === "compact" && layout.compactOneLine)
    const listKey = `${sessionsVersion}|${layout.mode}|${oneLine}|${compactMeta}|${
      queryTrim ? (searchCrossDay ? "q1" : "q0") : "empty"
    }|${state.turnsPath === state.selectedPath ? state.turns.length : -1}|${localDayNumber(new Date(nowMs))}`
    let listRows: ListRow[]
    if (listRowCache?.key === listKey) {
      listRows = listRowCache.rows
    } else {
      listRows = []
    const labels = directoryLabels(state.sessions)
    let lastDay: number | null = null
    for (let i = 0; i < state.sessions.length; i++) {
      const item = state.sessions[i]
      if (!item) continue
      const dateMs = sessionActivityMs(item)
      if (!queryTrim && !oneLine && layout.mode !== "minimal") {
        if (dateMs === null) {
          if (lastDay !== -999) {
            listRows.push({ kind: "header", text: "No date" })
            lastDay = -999
          }
        } else {
          const day = localDayNumber(new Date(dateMs))
          if (day !== lastDay) {
            listRows.push({ kind: "header", text: dateGroupHeader(dateMs, nowMs) })
            lastDay = day
          }
        }
      }
      const title = sessionTitle(item)
      const parts: string[] = []
      const showMeta = !oneLine
      if (showMeta) {
        if (dateMs !== null) {
          parts.push(
            queryTrim && searchCrossDay
              ? `${localDateLabel(dateMs, nowMs, true)} ${localTime(dateMs)}`
              : localTime(dateMs),
          )
        }
        parts.push(agentLabel(item.format))
        if (!compactMeta) {
          if (item.cwd) parts.push(labels.get(item.cwd) ?? path.basename(item.cwd))
          if (item.message_count !== undefined && item.message_count !== null) {
            parts.push(`${item.message_count} message${item.message_count === 1 ? "" : "s"}`)
          }
          if (item.branch) parts.push(item.branch)
        }
        const meta = parts.join(" · ")
        listRows.push({ kind: "session", text: title, sessionIndex: i })
        if (meta) listRows.push({ kind: "meta", text: meta, sessionIndex: i })
      } else {
        const inlineMeta = [
          dateMs !== null
            ? queryTrim && searchCrossDay
              ? `${localDateLabel(dateMs, nowMs, true)} ${localTime(dateMs)}`
              : localTime(dateMs)
            : "",
          agentLabel(item.format),
        ]
          .filter(Boolean)
          .join(" · ")
        listRows.push({
          kind: "session",
          text: title,
          sessionIndex: i,
          meta: layout.mode === "compact" ? inlineMeta : undefined,
          oneLine: true,
        })
      }
    }
      listRowCache = { key: listKey, rows: listRows }
    }
    const selectedIndex = state.sessions.findIndex((item) => item.path === state.selectedPath)
    // Keep the selected row and its metadata together inside the viewport.
    const selStartRow = listRows.findIndex((row) => row.sessionIndex === selectedIndex)
    let selEndRow = selStartRow
    if (selStartRow >= 0) {
      for (let i = selStartRow + 1; i < listRows.length; i++) {
        if (listRows[i]?.kind === "meta") selEndRow = i
        else break
      }
    }
    if (layout.list.rows > 0) {
      const viewport = layout.list.rows
      const maxOffset = Math.max(0, listRows.length - viewport)
      if (selStartRow >= 0) {
        if (selStartRow < state.listOffset) state.listOffset = selStartRow
        else if (selEndRow >= state.listOffset + viewport) {
          state.listOffset = Math.max(0, selEndRow - viewport + 1)
        }
      }
      state.listOffset = Math.min(maxOffset, Math.max(0, state.listOffset))
    }
    if (layout.list.rows > 0) {
      const baseX = layout.list.x
      const width = layout.list.columns
      // In-check: list area has rows.
      if (state.sessions.length === 0) {
        let message = "No sessions found"
        let action = ""
        if (state.error) {
          message = "Cannot list sessions"
          action = state.error
        } else if (state.loading) {
          message = "Loading sessions…"
        } else if (state.sources.length === 0) {
          message = "No sources configured"
          action = "Press F2 to add a session directory."
        } else if (state.query.trim()) {
          message = "No sessions match this query"
          action = "Esc clears the query."
        } else if (selectedSource()) {
          message = "No sessions in this source"
        }
        text(frame, baseX + 1, layout.list.y + 1, clipCell(message, width - 2), frame.theme.muted, layout.list)
        if (action) {
          text(frame, baseX + 1, layout.list.y + 2, clipCell(action, width - 2), frame.theme.muted, layout.list)
        }
      } else {
        const visible = listRows.slice(state.listOffset, state.listOffset + layout.list.rows)
        let y = layout.list.y
        for (const row of visible) {
          if (y >= layout.list.y + layout.list.rows) break
          if (row.kind === "header") {
            text(frame, baseX + 1, y, clipCell(row.text, width - 2), withCue(frame.theme.muted, { bold: true }), layout.list)
            y++
            continue
          }
          if (row.kind === "meta") {
            text(
              frame,
              baseX + 2,
              y,
              truncate(row.text, Math.max(0, width - 2)),
              frame.theme.muted,
              layout.list,
            )
            y++
            continue
          }
          const isSelected = row.sessionIndex === selectedIndex
          if (isSelected) {
            text(frame, baseX, y, "›", frame.theme.primary, layout.list)
          }
          const titleStyle: StyleInput = isSelected ? withCue(frame.theme.primary, { bold: true }) : frame.theme.heading
          const titleWidth = Math.max(1, width - 2)
          if (row.oneLine) {
            const titleText = row.meta ? `${row.text}  ${row.meta}` : row.text
            drawHighlighted(
              frame,
              baseX + 2,
              y,
              titleText,
              titleWidth,
              isSelected ? titleStyle : frame.theme.heading,
              matchHighlight,
              state.query,
            )
            y++
            continue
          }
          drawHighlighted(
            frame,
            baseX + 2,
            y,
            row.text,
            titleWidth,
            titleStyle,
            matchHighlight,
            state.query,
          )
          y++
        }
      }
    }

    // Find row + query input.
    const findRect = layout.find
    const toggleVisible = hereAvailable() && findRect !== null && findRect.columns >= 44
    const toggleLabel = toggleVisible
      ? state.hereOnly
        ? "Tab All [Here]"
        : "Tab [All] Here"
      : ""
    if (findRect) {
      text(frame, findRect.x, findRect.y, "Find", withCue(frame.theme.muted, { bold: true }), findRect)
      const inputX = findRect.x + 6
      const toggleW = toggleLabel ? widthOf(toggleLabel) + 2 : 0
      const inputW = Math.max(6, findRect.columns - 6 - toggleW)
      QueryInput.Root(
        frame,
        {
          id: "search",
          label: "Search sessions",
          value: state.query,
          placeholder: "Search titles and messages…",
          focusable: !state.inspectOpen,
          autoFocus: true,
          onValueChange: scheduleSearch,
          onActionKey: (key, frame) => actionKeyRouter?.(key, frame) ?? false,
        },
        (root) =>
          QueryInput.Field(root, {
            x: inputX,
            y: findRect.y,
            columns: inputW,
            rows: 1,
          }),
      )
      if (toggleLabel) {
        const tx = findRect.x + findRect.columns - widthOf(toggleLabel)
        text(frame, tx, findRect.y, toggleLabel, frame.theme.muted, findRect)
      }
    }
    separator(layout.listDivider)
    separator(layout.findDivider)

    // Summary block.
    if (layout.summary && layout.summary.rows > 0) {
      const summaryRect = layout.summary
      const lines: SummaryLine[] = []
      if (!session) {
        lines.push({
          label: "Note",
          speaker: "",
          text:
            state.sources.length === 0
              ? "No sources configured — press F2 to add one."
              : "Select a session to see its conversation.",
          kind: "note",
        })
      } else if (state.turnsLoading && state.turns.length === 0) {
        lines.push({ label: "Note", speaker: "", text: "Loading conversation…", kind: "note" })
      } else if (state.turnsError) {
        lines.push({
          label: "Note",
          speaker: "",
          text: `Conversation unavailable: ${state.turnsError}`,
          kind: "note",
        })
      } else if (!state.turnsSupported) {
        lines.push({
          label: "Note",
          speaker: "",
          text: state.turnsReason || "Preview is not available for this format.",
          kind: "note",
        })
      } else if (state.turns.length === 0) {
        const summary = buildSummary([], state.query, session)
        if (summary.length > 0) {
          for (const line of summary) lines.push(line)
        } else {
          lines.push({ label: "Note", speaker: "", text: "No visible messages in this session.", kind: "note" })
        }
      } else {
        for (const line of buildSummary(state.turns, state.query, session)) lines.push(line)
      }
      if (session && state.turnsPartial) {
        const oversizedNote =
          state.turnsOversized > 0
            ? `; ${state.turnsOversized} oversized skipped`
            : ""
        lines.unshift({
          label: "Partial",
          speaker: "",
          text: `Showing ${state.turns.length} of ${state.turnsTotal} turns (partial${oversizedNote})`,
          kind: "note",
        })
      }
      for (let i = 0; i < Math.min(layout.summary.rows, lines.length); i++) {
        const line = lines[i]
        if (!line) continue
        const y = summaryRect.y + i
        const label = truncate(line.label.padEnd(7), 7)
        text(frame, summaryRect.x, y, label, withCue(frame.theme.muted, { bold: line.kind === "match" }), summaryRect)
        let textX = summaryRect.x + 8
        let maxW = Math.max(1, summaryRect.columns - 8)
        let baseStyle: StyleInput = frame.theme.muted
        if (line.kind === "match") baseStyle = frame.theme.heading
        if (line.kind === "note" || line.kind === "title" || line.kind === "metadata") baseStyle = frame.theme.muted
        if (line.speaker) {
          const prefix = `${line.speaker}: `
          text(frame, textX, y, clipCell(prefix, maxW), frame.theme.muted, summaryRect)
          const w = widthOf(prefix)
          textX += w
          maxW -= w
        }
        if (line.kind === "note" || line.kind === "title" || line.kind === "metadata") {
          text(frame, textX, y, clipCell(line.text, maxW), baseStyle, summaryRect)
        } else {
          const displayText = line.fullText
            ? centerExcerpt(line.fullText, state.query, Math.max(1, maxW))
            : line.text
          drawHighlighted(frame, textX, y, displayText, maxW, baseStyle, matchHighlight, state.query)
        }
      }
    }
    }

    // Reader pane: wide side-by-side or full-screen inspect on narrow screens.
    const showReader = layout.mode === "wide" || state.inspectOpen
    if (showReader) {
      const readerRect: Rect =
        layout.mode === "wide" && layout.reader
          ? layout.reader
          : { x: 1, y: 2, columns: Math.max(10, columns - 2), rows: Math.max(1, rows - 3) }
      if (layout.verticalDivider) {
        const vd = layout.verticalDivider
        for (let y = vd.y; y < vd.y + vd.rows; y++) {
          text(frame, vd.x, y, "│", frame.theme.muted)
        }
      }
      const readerPad = layout.mode === "wide" ? 1 : 0
      const rx = readerRect.x + readerPad
      const width = Math.max(4, readerRect.columns - readerPad)
      const headerRows = 2
      const title = session ? sessionTitle(session) : "No session selected"
      const readerQuery = state.query.trim()
      const layoutKey = `${state.turns.length}|${width}|${state.query}|${state.readerMeta && state.inspectOpen}|${session?.path ?? ""}`
      const previousLayout = lastReaderLayout
      const matchLayout: ReaderLayout =
        previousLayout && previousLayout.key === layoutKey
          ? previousLayout
          : buildReaderLayout(
              state.turns,
              state.query,
              state.readerMeta && state.inspectOpen,
              width,
              session,
              nowMs,
            )
      const matchCount = matchLayout.matchTurns.length
      let matchLabel = ""
      if (readerQuery) {
        const displayMatchCount = state.turnsPartial
          ? Math.max(matchCount, state.turnsTotalMatches)
          : matchCount
        if (matchCount > 0) {
          const idx = Math.min(Math.max(state.readerMatchIndex, 0), Math.max(0, matchCount - 1))
          const suffix =
            state.turnsPartial && displayMatchCount > matchCount ? " (retained window)" : ""
          matchLabel = `Match ${idx + 1} of ${displayMatchCount}${suffix}`
        } else if (session && scoreTextAgainstQuery(session.title ?? "", state.query).ok) {
          matchLabel = "Title-only match"
        } else {
          matchLabel = "No message match"
        }
      }
      text(
        frame,
        rx,
        readerRect.y,
        clipCell(state.inspectOpen ? `Inspect · ${title}` : title, width),
        withCue(frame.theme.heading, { bold: true }),
        readerRect,
      )
      let sourceLabel = session
        ? `${session.source ?? session.format} · ${matchLabel || "Conversation"}`
        : ""
      if (session && state.turnsPartial) {
        sourceLabel = `Partial ${state.turns.length} of ${state.turnsTotal} turns · ${sourceLabel}`
      }
      if (session && state.turnsMalformed > 0) {
        sourceLabel += ` · ${state.turnsMalformed} malformed line${state.turnsMalformed === 1 ? "" : "s"} skipped`
      }
      if (session && state.turnsOversized > 0) {
        sourceLabel += ` · ${state.turnsOversized} oversized line${state.turnsOversized === 1 ? "" : "s"} skipped`
      }
      text(
        frame,
        rx,
        readerRect.y + 1,
        clipCell(sourceLabel, width),
        frame.theme.muted,
        readerRect,
      )
      const contentRect: Rect = {
        x: rx,
        y: readerRect.y + headerRows,
        columns: width,
        rows: Math.max(1, readerRect.rows - headerRows),
      }
      if (!session) {
        text(frame, contentRect.x, contentRect.y, "Select a session to inspect its conversation.", frame.theme.muted, contentRect)
      } else if (state.turnsLoading && state.turns.length === 0) {
        text(frame, contentRect.x, contentRect.y, "Loading conversation…", frame.theme.muted, contentRect)
      } else if (state.turnsError) {
        text(frame, contentRect.x, contentRect.y, "Conversation unavailable", frame.theme.destructive, contentRect)
        text(frame, contentRect.x, contentRect.y + 1, clipCell(state.turnsError, width), frame.theme.muted, contentRect)
        text(frame, contentRect.x, contentRect.y + 2, "The file may have moved or been removed. Ctrl+O opens the raw transcript.", frame.theme.muted, contentRect)
      } else if (!state.turnsSupported) {
        text(frame, contentRect.x, contentRect.y, "Preview unavailable for this format", frame.theme.warning, contentRect)
        text(frame, contentRect.x, contentRect.y + 1, clipCell(state.turnsReason, width), frame.theme.muted, contentRect)
        text(frame, contentRect.x, contentRect.y + 2, "Press Ctrl+O to inspect or edit the raw transcript.", frame.theme.muted, contentRect)
      } else if (state.turns.length === 0) {
        text(frame, contentRect.x, contentRect.y, "No visible messages in this session.", frame.theme.muted, contentRect)
      } else {
        const previousKey = previousLayout?.key
        const layoutChanged = previousKey !== matchLayout.key
        const viewport = contentRect.rows
        if (state.readerAuto) {
          if (readerQuery && matchLayout.matchTurns.length > 0) {
            const index = Math.min(Math.max(state.readerMatchIndex, 0), matchLayout.matchTurns.length - 1)
            state.readerMatchIndex = index
            const turnIndex = matchLayout.matchTurns[index]
            const turn = turnIndex !== undefined ? state.turns[turnIndex] : undefined
            const turnStartLine = turn ? matchLayout.turnStart.get(turn.id) ?? 0 : 0
            const start =
              turnIndex !== undefined
                ? matchLayout.matchLine.get(turnIndex) ?? turnStartLine
                : turnStartLine
            state.readerOffset = Math.max(0, start - 2)
            state.readerAnchorTurnId = turn?.id ?? null
            state.readerAnchorDelta = Math.max(0, state.readerOffset - turnStartLine)
          } else if (!readerQuery) {
            const firstTurn = state.turns.find((turn) => turn.role === "user") ?? state.turns[0]
            const start = firstTurn ? matchLayout.turnStart.get(firstTurn.id) ?? 0 : 0
            state.readerOffset = Math.max(0, start - 1)
            state.readerAnchorTurnId = firstTurn?.id ?? null
            state.readerAnchorDelta = 0
          }
          state.readerOffset = Math.min(
            Math.max(0, matchLayout.lines.length - Math.max(1, viewport)),
            Math.max(0, state.readerOffset),
          )
        } else if (layoutChanged && state.readerAnchorTurnId) {
          const start = matchLayout.turnStart.get(state.readerAnchorTurnId)
          if (start !== undefined) {
            state.readerOffset = start + Math.min(state.readerAnchorDelta, Math.max(0, viewport - 1))
          }
          state.readerOffset = Math.min(
            Math.max(0, matchLayout.lines.length - Math.max(1, viewport)),
            Math.max(0, state.readerOffset),
          )
        } else {
          state.readerOffset = Math.min(
            Math.max(0, matchLayout.lines.length - Math.max(1, viewport)),
            Math.max(0, state.readerOffset),
          )
        }
        // Keep match index within range if the query/turns changed.
        if (matchLayout.matchTurns.length > 0) {
          state.readerMatchIndex = Math.min(state.readerMatchIndex, matchLayout.matchTurns.length - 1)
        } else {
          state.readerMatchIndex = 0
        }
        const visible = matchLayout.lines.slice(state.readerOffset, state.readerOffset + viewport)
        const matchTurns = new Set(matchLayout.matchTurns)
        let y = contentRect.y
        for (const line of visible) {
          if (y >= contentRect.y + contentRect.rows) break
          if (line.kind === "blank") {
            y++
            continue
          }
          if (line.kind === "meta") {
            text(frame, contentRect.x, y, clipCell(line.text, width), frame.theme.muted, contentRect)
            y++
            continue
          }
          if (line.kind === "speaker") {
            const isMatch = matchTurns.has(line.turnIndex)
            const style =
              line.role === "user"
                ? withCue(frame.theme.primary, { bold: true })
                : withCue(frame.theme.heading, { bold: true })
            const marker = isMatch ? "› " : ""
            text(
              frame,
              contentRect.x,
              y,
              clipCell(`${marker}${line.text}`, width),
              style,
              contentRect,
            )
            y++
            continue
          }
          if (line.kind === "tool") {
            text(frame, contentRect.x, y, clipCell(line.text, width), withCue(frame.theme.muted, { italic: true }), contentRect)
            y++
            continue
          }
          drawHighlighted(
            frame,
            contentRect.x + line.indent,
            y,
            line.text,
            Math.max(1, width - line.indent),
            frame.theme.heading,
            matchHighlight,
            state.query,
          )
          y++
        }
        if (state.turnsReason && state.turnsSupported) {
          // unsupported reason handled above
        }
        if (state.inspectOpen && matchLayout.matchTurns.length === 0 && readerQuery && state.turns.length > 0) {
          const noteY = contentRect.y + contentRect.rows - 1
          const note = "No matching message — showing the conversation"
          text(frame, contentRect.x, noteY, clipCell(note, width), frame.theme.muted, contentRect)
        }
      }
      lastReaderLayout = matchLayout
    }
    // Footer: status/error replaces hints; hints hide lower-priority actions before clipping.
    const footer = layout.footer
    text(frame, 0, footer.y, " ".repeat(columns), 0, footer)
    const statusText = state.error
      ? state.error
      : state.warning
        ? state.warning
        : state.busy
          ? state.status || "Working…"
          : state.status
    if (statusText) {
      const style = state.error
        ? frame.theme.destructive
        : state.warning
          ? frame.theme.warning
          : state.busy
            ? frame.theme.info
            : frame.theme.success
      text(frame, 1, footer.y, clipCell(statusText, Math.max(0, columns - 2)), style, footer)
    } else {
      const context: "picker" | "inspect" = state.inspectOpen ? "inspect" : "picker"
      const enabled = (action: ActionDef): boolean => {
        if (action.id === "inspect" || action.id === "migrate" || action.id === "rename" || action.id === "edit" || action.id === "copy") {
          return selected() !== undefined
        }
        if (action.id === "select") return state.sessions.length > 1
        if (action.id === "scope") return hereAvailable()
        if (action.id === "match") {
          const layoutNow = readerLayoutNow()
          return Boolean(layoutNow && layoutNow.matchTurns.length > 0)
        }
        if (action.id === "clear") return state.query.length > 0
        return true
      }
      const hints = ACTIONS.filter(
        (action) => action.footer !== false && action.contexts.includes(context) && enabled(action),
      ).sort((a, b) => b.priority - a.priority)
      let line = ""
      const maxWidth = Math.max(1, columns - 2)
      for (const action of hints) {
        const token = `${action.key} ${action.label}`
        const next = line ? `${line}   ${token}` : token
        if (widthOf(next) > maxWidth) continue
        line = next
      }
      if (!line) {
        line = context === "inspect" ? "Esc Back   F1 Help" : "Enter Inspect   F1 Help   F4 Sources"
      }
      text(frame, 1, footer.y, clipCell(line, maxWidth), frame.theme.muted, footer)
    }

    // Dialogs / overlays.
    if (state.dialog) {
      const dialog = state.dialog
      if (dialog.kind === "help") {
        const rect = centeredRect(frame, Math.min(78, columns - 2), Math.min(24, rows - 2))
        Dialog.Root(
          frame,
          {
            id: "help-dialog",
            label: "Help",
            open: true,
            onOpenChange: (open) => {
              if (!open) closeDialog()
            },
            title: "Help — JLD session picker",
            keys: (key) => {
              const page = Math.max(1, Math.min(24, frame.rect.rows - 2) - 4)
              if (matchesShortcut(key, "escape")) return false
              if (matchesShortcut(key, "down")) {
                dialog.offset = (dialog.offset ?? 0) + 1
                notify()
                return true
              }
              if (matchesShortcut(key, "up")) {
                dialog.offset = Math.max(0, (dialog.offset ?? 0) - 1)
                notify()
                return true
              }
              if (matchesShortcut(key, "pagedown")) {
                dialog.offset = (dialog.offset ?? 0) + page
                notify()
                return true
              }
              if (matchesShortcut(key, "pageup")) {
                dialog.offset = Math.max(0, (dialog.offset ?? 0) - page)
                notify()
                return true
              }
              if (matchesShortcut(key, "home")) {
                dialog.offset = 0
                notify()
                return true
              }
              if (matchesShortcut(key, "end")) {
                dialog.offset = 1_000_000
                notify()
                return true
              }
              return true
            },
          },
          (root) =>
            Dialog.Content(root, rect, (content) => {
              const area = content.rect
              const lines = helpLines(state.inspectOpen ? "inspect" : "picker")
              const wrapped: string[] = []
              for (const line of lines) {
                for (const part of wrap(line || " ", Math.max(4, area.columns - 2))) {
                  wrapped.push(part)
                }
              }
              const visibleRows = Math.max(1, area.rows - 2)
              const maxOffset = Math.max(0, wrapped.length - visibleRows)
              dialog.offset = Math.min(maxOffset, Math.max(0, dialog.offset ?? 0))
              for (let i = 0; i < visibleRows; i++) {
                const lineText = wrapped[(dialog.offset ?? 0) + i]
                if (!lineText) break
                text(frame, area.x + 1, area.y + 1 + i, lineText, frame.theme.muted, {
                  x: area.x + 1,
                  y: area.y + 1,
                  columns: Math.max(1, area.columns - 2),
                  rows: visibleRows,
                })
              }
              if (wrapped.length > visibleRows) {
                const hint = `↑↓ scroll · ${Math.min((dialog.offset ?? 0) + visibleRows, wrapped.length)}/${wrapped.length} · Esc closes`
                text(frame, area.x + 1, area.y + area.rows - 1, clipCell(hint, area.columns - 2), frame.theme.muted, area)
              }
            }),
        )
        return
      }
      if (dialog.kind === "sources") {
        const total = Object.values(state.countsBySource).reduce((sum, value) => sum + value, 0)
        const items = [
          {
            value: ALL,
            label: `All sources  ${total} session${total === 1 ? "" : "s"}`,
          },
          ...state.sources.map((source) => {
            const count = state.countsBySource[source.path] ?? catalogBySource.get(source.path)?.length ?? 0
            return {
              value: source.path,
              label: `${source.name}  ${displayDir(source.path)}  ${count} session${count === 1 ? "" : "s"}`,
            }
          }),
        ]
        const rect = centeredRect(frame, Math.min(84, columns - 2), Math.min(18, rows - 2))
        Dialog.Root(
          frame,
          {
            id: "sources-dialog",
            label: "Sources",
            open: true,
            onOpenChange: (open) => {
              if (!open) closeDialog()
            },
            title: dialog.title,
          },
          (root) =>
            Dialog.Content(root, rect, (content) => {
              const area = content.rect
              Listbox.Root(
                frame,
                {
                  id: "sources-list",
                  label: "Sources",
                  items,
                  value: dialog.value,
                  highlighted: dialog.value,
                  autoFocus: true,
                  loop: false,
                  onHighlight: (value) => {
                    if (state.dialog) state.dialog.value = value
                  },
                  onValueChange: (value) => {
                    if (dialog.intent === "remove") {
                      if (value === ALL) {
                        closeDialog()
                        return
                      }
                      const source = state.sources.find((item) => item.path === value)
                      state.dialog = null
                      if (source) openRemoveSource(source)
                      else notify()
                      return
                    }
                    selectSourceInScope(value)
                    state.dialog = null
                    notify()
                  },
                },
                (list) =>
                  Listbox.Content(list, {
                    x: area.x + 1,
                    y: area.y + 1,
                    columns: Math.max(4, area.columns - 2),
                    rows: Math.max(2, area.rows - 3),
                  }),
              )
              text(
                frame,
                area.x + 1,
                area.y + area.rows - 1,
                clipCell(dialog.hint ?? "↑↓ choose · Enter applies · Esc cancels", area.columns - 2),
                frame.theme.muted,
                area,
              )
            }),
        )
        return
      }
      if (dialog.kind === "confirm-remove") {
        const items = [
          { value: "remove", label: `Remove source "${dialog.targetName ?? ""}"` },
          { value: "cancel", label: "Cancel" },
        ]
        const rect = centeredRect(frame, Math.min(64, columns - 2), 10)
        Dialog.Root(
          frame,
          {
            id: "remove-dialog",
            label: dialog.title,
            open: true,
            onOpenChange: (open) => {
              if (!open) closeDialog()
            },
            title: dialog.title,
          },
          (root) =>
            Dialog.Content(root, rect, (content) => {
              const area = content.rect
              text(frame, area.x + 1, area.y + 1, clipCell(displayDir(dialog.targetPath ?? ""), area.columns - 2), frame.theme.muted, area)
              text(
                frame,
                area.x + 1,
                area.y + 2,
                "Session files are never touched; only the source entry is removed. Esc cancels.",
                frame.theme.muted,
                area,
              )
              Listbox.Root(
                frame,
                {
                  id: "remove-actions",
                  label: "Remove source",
                  items,
                  value: dialog.value,
                  highlighted: dialog.value,
                  autoFocus: true,
                  loop: false,
                  onHighlight: (value) => {
                    if (state.dialog) state.dialog.value = value
                  },
                  onValueChange: (value) => {
                    if (value === "remove") confirmRemove()
                    else closeDialog()
                  },
                },
                (list) =>
                  Listbox.Content(list, {
                    x: area.x + 1,
                    y: area.y + 4,
                    columns: Math.max(4, area.columns - 2),
                    rows: 2,
                  }),
              )
            }),
        )
        return
      }
      if (dialog.kind === "migrate") {
        const session = selected()
        if (dialog.stage === "confirm") {
          const items = [
            { value: "copy", label: "Copy session" },
            { value: "cancel", label: "Cancel" },
          ]
          const rect = centeredRect(frame, Math.min(76, columns - 2), 14)
          Dialog.Root(
            frame,
            {
              id: "migrate-confirm-dialog",
              label: dialog.title,
              open: true,
              onOpenChange: (open) => {
                if (!open) closeDialog()
              },
              title: dialog.title,
            },
            (root) =>
              Dialog.Content(root, rect, (content) => {
                const area = content.rect
                const lines = [
                  `Session    ${session ? sessionTitle(session) : "(unavailable)"} (${session ? formatLabel(session.format) : "?"} · ${session?.id ?? "?"})`,
                  `Source     ${session?.source ?? session?.sourcePath ?? "(unknown)"}`,
                  `Target     ${dialog.targetFormat === "custom" ? "Custom dir" : formatLabel(dialog.targetFormat ?? "")}`,
                  `Destination ${displayDir(dialog.destDir ?? state.dest)}`,
                  "The source transcript is never modified. Enter copies · Esc cancels.",
                ]
                let y = area.y + 1
                for (const line of lines) {
                  for (const part of wrap(line, Math.max(8, area.columns - 2))) {
                    if (y >= area.y + area.rows - 4) break
                    text(frame, area.x + 1, y, part, frame.theme.muted, area)
                    y++
                  }
                }
                Listbox.Root(
                  frame,
                  {
                    id: "migrate-confirm",
                    label: "Confirm copy",
                    items,
                    value: dialog.value,
                    highlighted: dialog.value,
                    autoFocus: true,
                    loop: false,
                    onHighlight: (value) => {
                      if (state.dialog) state.dialog.value = value
                    },
                    onValueChange: (value) => {
                      if (value === "copy") void confirmMigrate()
                      else closeDialog()
                    },
                  },
                  (list) =>
                    Listbox.Content(list, {
                      x: area.x + 1,
                      y: area.y + area.rows - 4,
                      columns: Math.max(4, area.columns - 2),
                      rows: 2,
                    }),
                )
              }),
          )
          return
        }
        const items = migrationItems()
        const rect = centeredRect(frame, Math.min(84, columns - 2), 18)
        Dialog.Root(
          frame,
          {
            id: "migrate-dialog",
            label: dialog.title,
            open: true,
            onOpenChange: (open) => {
              if (!open) closeDialog()
            },
            title: dialog.title,
          },
          (root) =>
            Dialog.Content(root, rect, (content) => {
              const area = content.rect
              text(
                frame,
                area.x + 1,
                area.y + 1,
                clipCell(
                  `Session  ${session ? sessionTitle(session) : "(unavailable)"} · ${session ? agentLabel(session.format) : "?"}`,
                  area.columns - 2,
                ),
                frame.theme.muted,
                area,
              )
              text(
                frame,
                area.x + 1,
                area.y + 2,
                "Copy to another agent's directory (source is never modified)",
                frame.theme.muted,
                area,
              )
              Listbox.Root(
                frame,
                {
                  id: "migrate-targets",
                  label: "Target agent",
                  items,
                  value: dialog.value,
                  highlighted: dialog.value,
                  autoFocus: true,
                  loop: false,
                  onHighlight: (value) => {
                    if (state.dialog) state.dialog.value = value
                  },
                  onValueChange: (value) => {
                    chooseMigrateTarget(value)
                  },
                },
                (list) =>
                  Listbox.Content(list, {
                    x: area.x + 1,
                    y: area.y + 4,
                    columns: Math.max(4, area.columns - 2),
                    rows: Math.min(4, Math.max(2, area.rows - 6)),
                  }),
              )
              text(
                frame,
                area.x + 1,
                area.y + area.rows - 1,
                clipCell(dialog.hint ?? "↑↓ choose · Enter continues · Esc cancels", area.columns - 2),
                frame.theme.muted,
                area,
              )
            }),
        )
        return
      }
      // Text-input dialogs: add source, rename, destination.
      const rect = centeredRect(frame, Math.min(68, columns - 2), 7)
      Dialog.Root(
        frame,
        {
          id: "input-dialog",
          label: dialog.title,
          open: true,
          onOpenChange: (open) => {
            if (!open) closeDialog()
          },
          title: dialog.title,
        },
        (root) =>
          Dialog.Content(root, rect, (content) => {
            const area = content.rect
            text(
              frame,
              area.x + 1,
              area.y + 1,
              clipCell(dialog.hint ?? "Enter saves · Esc cancels", area.columns - 2),
              frame.theme.muted,
              area,
            )
            Input.Root(
              frame,
              {
                id: "dialog-input",
                label: dialog.title,
                value: dialog.value,
                placeholder: dialog.placeholder,
                autoFocus: true,
                onValueChange: (value) => {
                  if (state.dialog) state.dialog.value = value
                },
                onSubmit: (value) => {
                  void submitDialog(value)
                },
              },
              (field) =>
                Input.Field(field, {
                  x: area.x + 1,
                  y: area.y + 3,
                  columns: Math.max(4, area.columns - 2),
                  rows: 1,
                }),
            )
            if (dialog.error) {
              text(
                frame,
                area.x + 1,
                area.y + 5,
                clipCell(dialog.error, area.columns - 2),
                frame.theme.destructive,
                area,
              )
            }
          }),
      )
    }
  }

  const keys = (key: Key, frame: Frame): boolean => {
    if (matchesShortcut(key, "ctrl+c")) {
      quit()
      return true
    }
    if (state.dialog) {
      const dialog = state.dialog
      if (dialog.kind === "help") {
        const areaRows = Math.max(1, Math.min(24, frame.rect.rows - 2) - 4)
        const page = Math.max(1, areaRows)
        if (matchesShortcut(key, "escape")) {
          closeDialog()
          return true
        }
        if (matchesShortcut(key, "down")) {
          dialog.offset = (dialog.offset ?? 0) + 1
          notify()
          return true
        }
        if (matchesShortcut(key, "up")) {
          dialog.offset = Math.max(0, (dialog.offset ?? 0) - 1)
          notify()
          return true
        }
        if (matchesShortcut(key, "pagedown")) {
          dialog.offset = (dialog.offset ?? 0) + page
          notify()
          return true
        }
        if (matchesShortcut(key, "pageup")) {
          dialog.offset = Math.max(0, (dialog.offset ?? 0) - page)
          notify()
          return true
        }
        if (matchesShortcut(key, "home")) {
          dialog.offset = 0
          notify()
          return true
        }
        if (matchesShortcut(key, "end")) {
          dialog.offset = 100000
          notify()
          return true
        }
        return true
      }
      if (matchesShortcut(key, "escape")) {
        closeDialog()
        return true
      }
      return false
    }
    if (state.inspectOpen) {
      if (matchesShortcut(key, "escape")) {
        closeInspect()
        return true
      }
      if (matchesShortcut(key, "f1")) {
        openDialog({ kind: "help", title: "Help", value: "" })
        return true
      }
      if (matchesShortcut(key, "ctrl+g")) {
        startMigrate()
        return true
      }
      const page = Math.max(1, readerViewportHeight())
      if (matchesShortcut(key, "down")) {
        scrollReader(1)
        return true
      }
      if (matchesShortcut(key, "up")) {
        scrollReader(-1)
        return true
      }
      if (matchesShortcut(key, "pagedown")) {
        scrollReader(page)
        return true
      }
      if (matchesShortcut(key, "pageup")) {
        scrollReader(-page)
        return true
      }
      if (matchesShortcut(key, "home")) {
        scrollReader(0, 0)
        return true
      }
      if (matchesShortcut(key, "end")) {
        const layoutNow = readerLayoutNow()
        const viewport = readerViewportHeight()
        if (layoutNow) scrollReader(0, Math.max(0, layoutNow.lines.length - viewport))
        return true
      }
      if (key.alone && key.text.toLowerCase() === "i") {
        state.readerMeta = !state.readerMeta
        if (state.readerMeta) {
          state.readerAuto = false
          state.readerOffset = 0
          state.readerAnchorTurnId = null
          state.readerAnchorDelta = 0
          lastReaderLayout = null
        }
        notify()
        return true
      }
      if (key.alone && (key.text === "n" || key.text === "N")) {
        jumpReaderMatch(key.text === "N" ? -1 : 1)
        return true
      }
      return true
    }
    // Picker keys.
    if (matchesShortcut(key, "f1")) {
      openDialog({ kind: "help", title: "Help", value: "" })
      return true
    }
    if (matchesShortcut(key, "f4")) {
      openSourcesDrawer("pick")
      return true
    }
    if (matchesShortcut(key, "f2")) {
      openAddSource()
      return true
    }
    if (matchesShortcut(key, "f3")) {
      openRemoveSelected()
      return true
    }
    if (matchesShortcut(key, "ctrl+g")) {
      startMigrate()
      return true
    }
    if (matchesShortcut(key, "ctrl+r")) {
      startRename()
      return true
    }
    if (matchesShortcut(key, "ctrl+o") || matchesShortcut(key, "ctrl+e")) {
      editSelected()
      return true
    }
    if (matchesShortcut(key, "ctrl+t")) {
      startDest()
      return true
    }
    if (matchesShortcut(key, "ctrl+l")) {
      void reloadCatalog()
      return true
    }
    if (matchesShortcut(key, "ctrl+y")) {
      const session = selected()
      if (session) {
        frame.copy(session.path)
        state.status = `Copied ${session.path}`
        state.error = ""
        notify()
      }
      return true
    }
    if (matchesShortcut(key, "tab") || matchesShortcut(key, "shift+tab")) {
      toggleHere()
      return true
    }
    if (matchesShortcut(key, "enter")) {
      if (selected() && state.query === state.resultQuery) openInspect()
      return true
    }
    if (matchesShortcut(key, "up")) {
      moveSelection(-1)
      return true
    }
    if (matchesShortcut(key, "down")) {
      moveSelection(1)
      return true
    }
    if (matchesShortcut(key, "pageup")) {
      moveSelectionPage(-1)
      return true
    }
    if (matchesShortcut(key, "pagedown")) {
      moveSelectionPage(1)
      return true
    }
    if (matchesShortcut(key, "escape")) {
      if (state.error) {
        state.error = ""
        notify()
        return true
      }
      if (state.status) {
        state.status = ""
        notify()
        return true
      }
      if (state.query) {
        clearQuery()
        return true
      }
      quit()
      return true
    }
    // Printable keys and editing keys stay with the focused query input.
    return false
  }

  actionKeyRouter = keys

  input.backend.onChange?.(() => {
    void refresh()
  })

  return {
    state,
    options: { view, keys, mouse: true },
    refresh,
    onChange: (callback) => {
      listener = callback
    },
    setEditor: (fn) => {
      editor = fn
    },
    setFocus: (fn) => {
      focusFn = fn
    },
    selected,
  }
}
