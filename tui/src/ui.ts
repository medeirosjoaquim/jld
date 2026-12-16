import {
  Dialog,
  Input,
  Table,
  type AppOptions,
  type Frame,
  type Key,
  matchesShortcut,
  split,
  text,
} from "tui"
import type { Backend, SessionInfo } from "./backend.ts"
import { sanitizeTitle, sessionPreview } from "./backend.ts"
import type { Source } from "./config.ts"
import { expandHome, suggestSourceName } from "./config.ts"

export interface DialogState {
  kind: "rename" | "dest" | "add-source" | "confirm-remove" | "help"
  title: string
  value: string
  placeholder?: string
  hint?: string
  after?: "move"
  targetPath?: string
  targetName?: string
}

export interface TuiState {
  screen: "sources" | "sessions"
  sources: Source[]
  /** "__all__" or a source path. */
  selectedSourceValue: string
  /** "all", a single source, or null while on the sources screen. */
  scope: "all" | Source | null
  dest: string
  query: string
  sessions: SessionInfo[]
  selectedPath: string
  preview: string[]
  loading: boolean
  busy: boolean
  error: string
  status: string
  dialog: DialogState | null
}

export interface TuiOptions {
  sources: Source[]
  dest?: string
  backend: Backend
  debounceMs?: number
  onQuit?: () => void
  onSave?: (config: { sources: Source[]; dest: string }) => void
  validateDirectory?: (value: string) => string | null
}

export interface Controller {
  state: TuiState
  options: AppOptions
  refresh(): Promise<void>
  onChange(callback: () => void): void
  setEditor(editor: (session: SessionInfo) => string | null): void
  selected(): SessionInfo | undefined
}

const ALL = "__all__"

function shortPath(value: string, max = 52): string {
  if (value.length <= max) return value
  return "…" + value.slice(value.length - max + 1)
}

function clipCell(value: string, max = 80): string {
  const clean = value.replace(/[\r\n\t]+/g, " ").trim()
  return clean.length > max ? clean.slice(0, max - 1) + "…" : clean
}

function shortDate(value?: string | null): string {
  if (!value) return ""
  return value.slice(0, 16).replace("T", " ")
}

function displayDir(value: string): string {
  const home = process.env.HOME
  return home && value.startsWith(home) ? "~" + value.slice(home.length) : value
}

function tagSession(session: SessionInfo, source: Source): SessionInfo {
  return {
    format: session.format,
    id: session.id,
    title: session.title,
    cwd: session.cwd,
    model: session.model,
    provider: session.provider,
    path: session.path,
    started_at: session.started_at,
    updated_at: session.updated_at,
    source: source.name,
    sourcePath: source.path,
  }
}

function previewLines(session: SessionInfo | undefined): string[] {
  if (!session) return []
  const lines: string[] = []
  lines.push(`Title    ${session.title || "(untitled)"}`)
  lines.push(`Format   ${session.format}`)
  if (session.source) lines.push(`Source   ${session.source}`)
  lines.push(`Id       ${session.id}`)
  lines.push(`Project  ${session.cwd || "-"}`)
  lines.push(`Model    ${[session.provider, session.model].filter(Boolean).join(" / ") || "-"}`)
  lines.push(`Started  ${shortDate(session.started_at) || "-"}`)
  lines.push(`Updated  ${shortDate(session.updated_at) || "-"}`)
  lines.push(`Path     ${session.path}`)
  const turns = sessionPreview(session)
  if (turns.length) {
    lines.push("")
    lines.push("Recent turns")
    lines.push(...turns)
  } else {
    lines.push("")
    lines.push("Press ctrl+o to edit the transcript in $EDITOR")
  }
  return lines
}

function centeredRect(frame: Frame, columns: number, rows: number) {
  const width = Math.max(20, Math.min(columns, frame.rect.columns - 4))
  const height = Math.max(3, Math.min(rows, frame.rect.rows - 2))
  return {
    x: Math.max(0, Math.floor((frame.rect.columns - width) / 2)),
    y: Math.max(1, Math.floor((frame.rect.rows - height) / 2)),
    columns: width,
    rows: height,
  }
}

function drawHelp(
  frame: Frame,
  rect: { x: number; y: number; columns: number; rows: number },
  screen: "sources" | "sessions",
) {
  const help =
    screen === "sources"
      ? [
          "Sources",
          "  <all sessions> searches every configured source",
          "  select a source to search only that directory",
          "",
          "Actions",
          "  enter      open the selected source's sessions",
          "  ctrl+a / a add a source directory",
          "  ctrl+x / x remove the selected source (files are untouched)",
          "  f1         this help",
          "  ctrl+c / q quit",
          "",
          "Sources are stored in ~/.config/jld-tui/sources.json",
          "(or $XDG_CONFIG_HOME/jld-tui/sources.json / $JLD_TUI_CONFIG).",
          "A source is any directory of LLM sessions: Claude Code, pi,",
          "Codex or a generic JSONL schema. JLD infers the format.",
        ]
      : [
          "Search",
          "  type in the search field, tab moves focus to the list",
          "",
          "Actions (work from the search field and from the list)",
          "  esc      back to sources",
          "  ctrl+r   rename the selected session",
          "  ctrl+o   edit the selected transcript in $EDITOR",
          "  ctrl+g   move / convert the selected session to the destination",
          "  ctrl+t   change destination directory",
          "  ctrl+l   refresh the session list",
          "  ctrl+y   copy the selected session path",
          "  f1       this help",
          "  ctrl+c   quit",
          "",
          "Moving adapts the session to the destination directory's inferred schema:",
          "Claude Code, pi, Codex or a generic JSONL schema. Sources are never modified.",
        ]
  let y = rect.y + 1
  for (const line of help) {
    if (y >= rect.y + rect.rows - 1) break
    const style =
      line === "Sources" || line === "Search" || line.startsWith("Actions")
        ? frame.theme.heading
        : frame.theme.muted
    text(frame, rect.x + 2, y, clipCell(line, rect.columns - 4), style)
    y++
  }
}

export function buildTui(input: TuiOptions): Controller {
  const state: TuiState = {
    screen: "sources",
    sources: input.sources.map((source) => ({ ...source })),
    selectedSourceValue: ALL,
    scope: null,
    dest: input.dest ?? "",
    query: "",
    sessions: [],
    selectedPath: "",
    preview: [],
    loading: false,
    busy: false,
    error: "",
    status: "",
    dialog: null,
  }
  let listener: (() => void) | null = null
  let lastFrame: Frame | null = null
  let sourceNavigate: ((key: Key) => boolean) | null = null
  let sessionNavigate: ((key: Key) => boolean) | null = null
  let editor: ((session: SessionInfo) => string | null) | null = null
  let searchTimer: ReturnType<typeof setTimeout> | null = null
  let refreshSeq = 0
  const debounceMs = input.debounceMs ?? 180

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

  const selectedSource = (): Source | undefined =>
    state.sources.find((source) => source.path === state.selectedSourceValue)

  const selected = (): SessionInfo | undefined =>
    state.sessions.find((session) => session.path === state.selectedPath)

  const scopeLabel = (): string => {
    if (state.scope === "all") return "<all sessions>"
    if (state.scope) return state.scope.name
    return ""
  }

  const selectSourceRow = (value: string) => {
    if (state.selectedSourceValue === value) return
    state.selectedSourceValue = value
    notify()
  }

  const selectPath = (path: string) => {
    if (state.selectedPath === path) return
    state.selectedPath = path
    const session = state.sessions.find((item) => item.path === path)
    state.preview = previewLines(session)
    notify()
  }

  const clearEmptyResultStatus = () => {
    if (
      state.status === "No sessions match this search" ||
      state.status === "No sessions found" ||
      state.status.startsWith("No sources yet")
    ) {
      state.status = ""
    }
  }

  const refresh = async () => {
    if (state.screen !== "sessions" || !state.scope) return
    const seq = ++refreshSeq
    clearEmptyResultStatus()
    state.loading = true
    notify()
    try {
      let sessions: SessionInfo[] = []
      const failures: string[] = []
      if (state.scope === "all") {
        if (state.sources.length > 0) {
          const query = state.query
          const outcomes = await Promise.all(
            state.sources.map(async (source) => {
              try {
                const listed = await input.backend.listSessions(source.path, query)
                return { source, sessions: listed, error: "" }
              } catch (error) {
                return {
                  source,
                  sessions: [] as SessionInfo[],
                  error: error instanceof Error ? error.message : String(error),
                }
              }
            }),
          )
          if (seq !== refreshSeq) return
          for (const outcome of outcomes) {
            if (outcome.error) failures.push(`${outcome.source.name}: ${outcome.error}`)
            for (const session of outcome.sessions) {
              sessions.push(tagSession(session, outcome.source))
            }
          }
          sessions.sort((a, b) =>
            (b.updated_at ?? "").localeCompare(a.updated_at ?? "") ||
            (a.title ?? "").localeCompare(b.title ?? ""),
          )
        }
      } else {
        const source = state.scope
        const listed = await input.backend.listSessions(source.path, state.query)
        sessions = listed.map((session) => tagSession(session, source))
      }
      if (seq !== refreshSeq) return
      state.sessions = sessions
      state.loading = false
      if (failures.length > 0 && sessions.length === 0) {
        state.error = failures.join(" · ")
        state.status = ""
      } else {
        state.error = ""
        if (failures.length > 0) {
          state.status = `${failures.length} source${failures.length === 1 ? "" : "s"} failed: ${failures[0]}`
        }
      }
      const stillThere = sessions.find((session) => session.path === state.selectedPath)
      const next = stillThere ?? sessions[0]
      state.selectedPath = next?.path ?? ""
      state.preview = previewLines(next)
      if (!next) {
        state.status = state.query
          ? "No sessions match this search"
          : state.scope === "all" && state.sources.length === 0
            ? "No sources yet — press esc and add one"
            : "No sessions found"
      }
    } catch (error) {
      if (seq !== refreshSeq) return
      state.loading = false
      state.sessions = []
      state.selectedPath = ""
      state.preview = []
      state.error = error instanceof Error ? error.message : String(error)
    }
    notify()
  }

  const scheduleSearch = (value: string) => {
    state.query = value
    clearEmptyResultStatus()
    if (searchTimer) clearTimeout(searchTimer)
    if (debounceMs <= 0) {
      void refresh()
      return
    }
    searchTimer = setTimeout(() => {
      searchTimer = null
      void refresh()
    }, debounceMs)
  }

  const openDialog = (dialog: DialogState) => {
    state.dialog = dialog
    state.error = ""
    notify()
  }

  const closeDialog = () => {
    state.dialog = null
    notify()
  }

  const openScope = (value: string) => {
    let scope: "all" | Source | null = null
    if (value === ALL) {
      scope = "all"
    } else {
      scope = state.sources.find((source) => source.path === value) ?? null
    }
    if (!scope) return
    state.selectedSourceValue = value
    state.scope = scope
    state.screen = "sessions"
    state.query = ""
    state.sessions = []
    state.selectedPath = ""
    state.preview = []
    state.status = ""
    state.error = ""
    state.dialog = null
    notify()
    void refresh()
  }

  const backToSources = () => {
    state.screen = "sources"
    state.scope = null
    state.query = ""
    state.sessions = []
    state.selectedPath = ""
    state.preview = []
    state.status = ""
    state.error = ""
    state.dialog = null
    notify()
  }

  const openAddSource = () => {
    openDialog({
      kind: "add-source",
      title: "Add source",
      value: "",
      placeholder: "/path/to/sessions",
      hint: "directory of LLM sessions · enter adds · esc cancels",
    })
  }

  const openRemoveSelected = () => {
    const source = selectedSource()
    if (!source) {
      state.error = "Select a source to remove"
      state.status = ""
      notify()
      return
    }
    openDialog({
      kind: "confirm-remove",
      title: "Remove source",
      value: "",
      targetPath: source.path,
      targetName: source.name,
      hint: "enter removes · esc cancels · session files are never touched",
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
    state.sources = state.sources.filter((source) => source.path !== target.path)
    state.selectedSourceValue = ALL
    state.dialog = null
    state.error = ""
    state.status = `Removed source ${target.name} (files untouched)`
    persist()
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
      hint: "enter saves · esc cancels",
    })
  }

  const startDest = (after?: "move") => {
    openDialog({
      kind: "dest",
      title: "Destination directory",
      value: state.dest,
      placeholder: "/path/to/destination/sessions",
      hint: "enter saves · esc cancels",
      after,
    })
  }

  const openHelp = () => {
    openDialog({
      kind: "help",
      title: state.screen === "sources" ? "Sources — keys" : "Sessions — keys",
      value: "",
    })
  }

  const moveSelected = async () => {
    if (state.busy) return
    const session = selected()
    if (!session) {
      state.error = "Select a session first"
      notify()
      return
    }
    if (!state.dest.trim()) {
      startDest("move")
      return
    }
    const sourcePath =
      session.sourcePath ??
      (state.scope && state.scope !== "all" ? state.scope.path : state.sources[0]?.path ?? "")
    state.busy = true
    state.error = ""
    state.status = `Converting ${session.id} → ${displayDir(state.dest)}…`
    notify()
    try {
      const result = await input.backend.moveSession(sourcePath, state.dest, session)
      state.busy = false
      const where = result.targetPath ?? state.dest
      state.status = `Wrote ${result.targetFormat || "session"} to ${where} (${result.lines} lines${result.checkValid ? ", check valid" : ""})`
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
      state.status = `Edited ${session.path}`
      state.error = ""
      void refresh()
    }
    notify()
  }

  const submitDialog = async (rawValue: string) => {
    const dialog = state.dialog
    if (!dialog) return
    if (dialog.kind === "help") {
      closeDialog()
      return
    }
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
      if (state.sources.some((source) => source.path === expanded)) {
        openDialogError("That source is already in the list")
        return
      }
      const name = suggestSourceName(expanded, state.sources)
      state.sources.push({ name, path: expanded })
      state.selectedSourceValue = expanded
      state.dialog = null
      state.error = ""
      state.status = `Added source ${name}`
      persist()
      notify()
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
      if (dialog.after === "move") {
        await moveSelected()
      }
    }
  }

  const openDialogError = (message: string) => {
    state.error = message
    state.status = ""
    notify()
  }

  const quit = () => {
    if (input.onQuit) input.onQuit()
    else process.exit(0)
  }

  const drawSources = (
    frame: Frame,
    headerRow: { x: number; y: number; columns: number; rows: number },
    body: { x: number; y: number; columns: number; rows: number },
    footer: { x: number; y: number; columns: number; rows: number },
  ) => {
    const width = frame.rect.columns
    text(frame, 1, headerRow.y, "JLD sessions", frame.theme.heading)
    const countLabel = `${state.sources.length} source${state.sources.length === 1 ? "" : "s"}`
    text(frame, 14, headerRow.y, `sources  ·  ${countLabel}`, frame.theme.muted)

    const rows = [
      {
        value: ALL,
        cells: [
          "<all sessions>",
          state.sources.length
            ? `search across all ${state.sources.length} source${state.sources.length === 1 ? "" : "s"}`
            : "no sources yet — add one",
        ],
      },
      ...state.sources.map((source) => ({
        value: source.path,
        cells: [source.name, displayDir(source.path)],
      })),
    ]
    const columns = [{ label: "Source", width: 24 }, { label: "Path" }]
    Table.Root(
      frame,
      {
        id: "sources",
        label: "Sources",
        columns,
        rows,
        value: state.selectedSourceValue,
        highlighted: state.selectedSourceValue,
        loop: false,
        onHighlight: (value) => selectSourceRow(value),
        onValueChange: (value) => openScope(value),
      },
      (root) => {
        sourceNavigate = root.api.navigate
        Table.Content(root, body)
      },
    )

    const hints =
      "enter open   ctrl+a add source   ctrl+x remove source   f1 help   q quit"
    text(frame, 1, footer.y, clipCell(hints, width - 2), frame.theme.muted)
    if (state.error) {
      text(frame, 1, footer.y + 1, clipCell(state.error, width - 2), frame.theme.destructive)
    } else if (state.status) {
      text(frame, 1, footer.y + 1, clipCell(state.status, width - 2), frame.theme.success)
    } else {
      text(
        frame,
        1,
        footer.y + 1,
        "select a source and press enter, or choose <all sessions> to search everything",
        frame.theme.muted,
      )
    }
  }

  const drawSessions = (
    frame: Frame,
    headerRow: { x: number; y: number; columns: number; rows: number },
    searchRow: { x: number; y: number; columns: number; rows: number },
    body: { x: number; y: number; columns: number; rows: number },
    footer: { x: number; y: number; columns: number; rows: number },
  ) => {
    const width = frame.rect.columns
    const left = 1
    text(frame, left, headerRow.y, "JLD sessions", frame.theme.heading)
    const destLabel = state.dest ? displayDir(state.dest) : "(unset)"
    const schemaLine = `scope ${scopeLabel()}  →  dest ${destLabel}`
    text(
      frame,
      left + 14,
      headerRow.y,
      clipCell(schemaLine, Math.max(0, width - 16)),
      frame.theme.muted,
    )

    const tally = state.busy
      ? "working…"
      : state.loading
        ? "searching…"
        : `${state.sessions.length} session${state.sessions.length === 1 ? "" : "s"}`
    const tallyWidth = Math.min(tally.length + 2, Math.floor(width / 3))
    Input.Root(
      frame,
      {
        id: "search",
        label: "Search sessions",
        value: state.query,
        placeholder: `Search sessions in ${scopeLabel()}  (title, prompt, message text)`,
        onValueChange: scheduleSearch,
      },
      (root) =>
        Input.Field(root, {
          x: searchRow.x + left,
          y: searchRow.y,
          columns: Math.max(10, searchRow.columns - tallyWidth - 2),
          rows: 1,
        }),
    )
    text(
      frame,
      Math.max(left, width - tally.length - 1),
      searchRow.y,
      tally,
      frame.theme.muted,
    )

    const wide = body.columns >= 96
    const [listRect, previewRect] = wide
      ? split(body, "columns", [-2, -1], 1)
      : [body, { x: body.x, y: body.y, columns: 0, rows: body.rows }]

    const rows = state.sessions.map((session) => ({
      value: session.path,
      cells: [
        session.format,
        clipCell(session.title || "(untitled)", 80),
        clipCell(shortPath(session.cwd || "-", wide ? 30 : 22), 30),
        shortDate(session.updated_at),
      ],
    }))
    const columns = [
      { label: "Format", width: 11 },
      { label: "Title" },
      { label: "Project", width: wide ? 30 : 22 },
      { label: "Updated", width: 16 },
    ]
    Table.Root(
      frame,
      {
        id: "sessions",
        label: "Sessions",
        columns,
        rows,
        value: state.selectedPath,
        highlighted: state.selectedPath,
        loop: false,
        onHighlight: (value) => selectPath(value),
        onValueChange: (value) => selectPath(value),
      },
      (root) => {
        sessionNavigate = root.api.navigate
        Table.Content(root, listRect)
      },
    )
    if (!rows.length) {
      const message = state.loading
        ? "Loading sessions…"
        : state.error
          ? "Cannot list sessions"
          : state.query
            ? "No sessions match this search"
            : "No sessions found"
      text(frame, listRect.x + 2, listRect.y + 2, message, frame.theme.muted)
    }

    if (wide && previewRect.columns > 20) {
      let y = previewRect.y
      for (const line of state.preview.slice(0, previewRect.rows - 1)) {
        const content =
          line.length > previewRect.columns - 2
            ? line.slice(0, previewRect.columns - 3) + "…"
            : line
        const style =
          line.startsWith("Title") || line === "Recent turns"
            ? frame.theme.heading
            : frame.theme.muted
        text(frame, previewRect.x + 1, y, content, style)
        y++
      }
    }

    const hints =
      "esc sources  ctrl+r rename  ctrl+o edit  ctrl+g move/convert  ctrl+t dest  ctrl+l refresh  ctrl+y copy path  ctrl+c quit"
    text(frame, left, footer.y, clipCell(hints, width - 2), frame.theme.muted)
    const line = state.error
      ? state.error
      : state.busy
        ? state.status || "Working…"
        : state.status
    if (line) {
      text(
        frame,
        left,
        footer.y + 1,
        clipCell(line, width - 2),
        state.error ? frame.theme.destructive : frame.theme.success,
      )
    } else {
      text(
        frame,
        left,
        footer.y + 1,
        "tab focus list · type to search · esc back to sources",
        frame.theme.muted,
      )
    }
  }

  const drawDialog = (frame: Frame) => {
    const dialog = state.dialog
    if (!dialog) return
    if (dialog.kind === "help") {
      Dialog.Root(
        frame,
        {
          id: "help-dialog",
          label: dialog.title,
          open: true,
          onOpenChange: (open) => {
            if (!open) closeDialog()
          },
          title: dialog.title,
        },
        (root) =>
          Dialog.Content(root, centeredRect(frame, 72, 21), (content) =>
            drawHelp(frame, content.rect, state.screen),
          ),
      )
      return
    }
    if (dialog.kind === "confirm-remove") {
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
          Dialog.Content(root, centeredRect(frame, 64, 8), (content) => {
            const rect = content.rect
            text(
              frame,
              rect.x + 1,
              rect.y,
              clipCell(`Remove source "${dialog.targetName ?? ""}"?`, rect.columns - 2),
              frame.theme.primary,
            )
            text(
              frame,
              rect.x + 1,
              rect.y + 1,
              clipCell(displayDir(dialog.targetPath ?? ""), rect.columns - 2),
              frame.theme.muted,
            )
            text(
              frame,
              rect.x + 1,
              rect.y + 2,
              clipCell("session files are never touched · esc cancels", rect.columns - 2),
              frame.theme.muted,
            )
            Input.Root(
              frame,
              {
                id: "remove-confirm-input",
                label: "Confirm remove",
                value: dialog.value,
                placeholder: "press enter to remove",
                onValueChange: (value) => {
                  if (state.dialog) state.dialog.value = value
                },
                onSubmit: () => {
                  confirmRemove()
                },
              },
              (field) =>
                Input.Field(field, {
                  x: rect.x + 1,
                  y: rect.y + 4,
                  columns: Math.max(4, rect.columns - 2),
                  rows: 1,
                }),
            )
          }),
      )
      return
    }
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
        Dialog.Content(root, centeredRect(frame, 64, 6), (content) => {
          const rect = content.rect
          text(
            frame,
            rect.x + 1,
            rect.y,
            clipCell(dialog.hint ?? "enter saves · esc cancels", Math.max(1, rect.columns - 2)),
            frame.theme.muted,
          )
          Input.Root(
            frame,
            {
              id: "dialog-input",
              label: dialog.title,
              value: dialog.value,
              placeholder: dialog.placeholder,
              onValueChange: (value) => {
                if (state.dialog) state.dialog.value = value
              },
              onSubmit: (value) => {
                void submitDialog(value)
              },
            },
            (field) =>
              Input.Field(field, {
                x: rect.x + 1,
                y: rect.y + 2,
                columns: Math.max(4, rect.columns - 2),
                rows: 1,
              }),
          )
        }),
    )
  }

  const view = (frame: Frame) => {
    lastFrame = frame
    if (state.screen === "sources") {
      const [headerRow, body, footer] = split(frame.rect, "rows", [1, -1, 2])
      drawSources(frame, headerRow, body, footer)
    } else {
      const [headerRow, searchRow, body, footer] = split(frame.rect, "rows", [1, 1, -1, 2])
      drawSessions(frame, headerRow, searchRow, body, footer)
    }
    drawDialog(frame)
  }

  const keys = (key: Key, frame: Frame): boolean => {
    if (matchesShortcut(key, "ctrl+c")) {
      quit()
      return true
    }
    if (state.dialog) {
      return false
    }
    if (state.screen === "sources") {
      if (
        matchesShortcut(key, "up") ||
        matchesShortcut(key, "down") ||
        matchesShortcut(key, "pageup") ||
        matchesShortcut(key, "pagedown") ||
        matchesShortcut(key, "home") ||
        matchesShortcut(key, "end")
      ) {
        return sourceNavigate?.(key) ?? false
      }
      if (matchesShortcut(key, "ctrl+a")) {
        openAddSource()
        return true
      }
      if (matchesShortcut(key, "ctrl+x") || matchesShortcut(key, "delete")) {
        openRemoveSelected()
        return true
      }
      if (matchesShortcut(key, "f1")) {
        openHelp()
        return true
      }
      if (key.name === "char" && key.alone) {
        switch (key.text) {
          case "a":
            openAddSource()
            return true
          case "x":
            openRemoveSelected()
            return true
          case "?":
            openHelp()
            return true
          case "q":
            quit()
            return true
        }
      }
      return false
    }
    // Sessions screen.
    if (matchesShortcut(key, "escape")) {
      backToSources()
      return true
    }
    if (
      matchesShortcut(key, "up") ||
      matchesShortcut(key, "down") ||
      matchesShortcut(key, "pageup") ||
      matchesShortcut(key, "pagedown") ||
      matchesShortcut(key, "home") ||
      matchesShortcut(key, "end")
    ) {
      return sessionNavigate?.(key) ?? false
    }
    if (matchesShortcut(key, "ctrl+r")) {
      startRename()
      return true
    }
    if (matchesShortcut(key, "ctrl+o")) {
      editSelected()
      return true
    }
    if (matchesShortcut(key, "ctrl+g")) {
      void moveSelected()
      return true
    }
    if (matchesShortcut(key, "ctrl+t")) {
      startDest()
      return true
    }
    if (matchesShortcut(key, "ctrl+l")) {
      void refresh()
      return true
    }
    if (matchesShortcut(key, "ctrl+y")) {
      const session = selected()
      if (session) {
        frame.copy(session.path)
        state.status = `Copied ${session.path}`
        notify()
        return true
      }
      return false
    }
    if (matchesShortcut(key, "f1")) {
      openHelp()
      return true
    }
    if (key.name === "char" && key.alone) {
      switch (key.text) {
        case "r":
          startRename()
          return true
        case "o":
        case "e":
          editSelected()
          return true
        case "m":
          void moveSelected()
          return true
        case "g":
          void refresh()
          return true
        case "?":
          openHelp()
          return true
        case "q":
          quit()
          return true
      }
    }
    return false
  }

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
    selected,
  }
}
