import { clusterAt, clusterEnd, clusterWidth, widthOf } from "tui"
import type { SessionInfo } from "./backend.ts"

/** One parsed clause of a JLD search query (terms, phrases and `-exclusions`). */
export interface QueryClause {
  phrase: string
  tokens: string[]
  exclude: boolean
}

export function analyzeTokens(text: string): string[] {
  return text.toLowerCase().match(/[\p{L}\p{N}]+/gu) ?? []
}

export function parseSearchQuery(query: string): QueryClause[] {
  const clauses: QueryClause[] = []
  let index = 0
  const text = query.trim()
  while (index < text.length) {
    while (index < text.length && /\s/.test(text[index] ?? "")) index++
    if (index >= text.length) break
    let exclude = false
    if (text[index] === "-") {
      exclude = true
      index++
    }
    let raw = ""
    if (text[index] === '"') {
      index++
      const start = index
      while (index < text.length && text[index] !== '"') index++
      raw = text.slice(start, index)
      if (text[index] === '"') index++
    } else {
      const start = index
      while (index < text.length && !/\s/.test(text[index] ?? "")) index++
      raw = text.slice(start, index)
    }
    const tokens = analyzeTokens(raw)
    if (tokens.length === 0) continue
    clauses.push({ phrase: tokens.join(" "), tokens, exclude })
  }
  return clauses
}

function countOccurrences(haystack: string, needle: string): number {
  if (!needle) return 0
  let count = 0
  let from = 0
  while (count < 5) {
    const at = haystack.indexOf(needle, from)
    if (at < 0) break
    count++
    from = at + needle.length
  }
  return count
}

interface SearchableSession {
  title?: string | null
  cwd?: string | null
  model?: string | null
  provider?: string | null
  id: string
  format: string
  path: string
  updated_at?: string | null
  search_text?: string | null
}

function fallbackSearchText(session: SearchableSession): string {
  const parts = [
    session.title ?? "",
    session.cwd ?? "",
    session.model ?? "",
    session.provider ?? "",
    session.id,
    session.format,
    session.path,
  ]
  return parts
    .map((part) => analyzeTokens(part).join(" "))
    .filter(Boolean)
    .join(" | ")
}

/** Filter a cached catalog locally, preserving the backend's documented ranking. */
export function filterSessionList<T extends SearchableSession>(sessions: T[], query: string): T[] {
  const clauses = parseSearchQuery(query)
  if (clauses.length === 0) return sessions
  const matched: Array<{ session: T; score: number }> = []
  for (const session of sessions) {
    const body = (session.search_text ?? fallbackSearchText(session)).trim()
    const separator = body.indexOf(" | ")
    const titlePart =
      session.search_text && separator >= 0
        ? body.slice(0, separator)
        : analyzeTokens(session.title ?? "").join(" ")
    const titleNorm = ` ${titlePart} `
    const hayNorm = ` ${body} `
    let score = 0
    let ok = true
    for (const clause of clauses) {
      const needle = ` ${clause.phrase} `
      if (clause.exclude) {
        if (titleNorm.includes(needle) || hayNorm.includes(needle)) {
          ok = false
          break
        }
        continue
      }
      const inTitle = countOccurrences(titleNorm, needle)
      const inBody = countOccurrences(hayNorm, needle)
      if (inTitle === 0 && inBody === 0) {
        ok = false
        break
      }
      score += inTitle * 20 + inBody
    }
    if (ok) matched.push({ session, score })
  }
  matched.sort(
    (a, b) =>
      b.score - a.score ||
      (b.session.updated_at ?? "").localeCompare(a.session.updated_at ?? "") ||
      a.session.path.localeCompare(b.session.path),
  )
  return matched.map((item) => item.session)
}

export function clauseOccurrences(tokens: string[], clause: QueryClause): number {
  if (clause.tokens.length === 0 || tokens.length < clause.tokens.length) return 0
  if (clause.tokens.length === 1) {
    const token = clause.tokens[0]
    return tokens.reduce((count, item) => count + (item === token ? 1 : 0), 0)
  }
  let count = 0
  for (let i = 0; i + clause.tokens.length <= tokens.length; i++) {
    let ok = true
    for (let j = 0; j < clause.tokens.length; j++) {
      if (tokens[i + j] !== clause.tokens[j]) {
        ok = false
        break
      }
    }
    if (ok) count++
  }
  return count
}

interface ScannedToken {
  token: string
  start: number
  end: number
}

function clauseMatchesTail(buffer: ScannedToken[], tokens: string[]): boolean {
  const len = tokens.length
  if (len === 0 || buffer.length < len) return false
  const last = buffer[buffer.length - 1]
  if (!last || last.token !== tokens[len - 1]) return false
  for (let j = len - 2; j >= 0; j--) {
    const token = buffer[buffer.length - len + j]
    if (!token || token.token !== tokens[j]) return false
  }
  return true
}

/** Stream tokens once through all clauses without materializing a token array. */
function scanClauseOccurrences(
  text: string,
  clauses: QueryClause[],
  onMatch?: (clauseIndex: number, start: number, end: number) => boolean | void,
): number[] {
  const occurrences = clauses.map(() => 0)
  if (clauses.length === 0 || !text) return occurrences
  const maxLen = clauses.reduce((max, clause) => Math.max(max, clause.tokens.length), 0)
  if (maxLen === 0) return occurrences
  const buffer: ScannedToken[] = []
  const re = /[\p{L}\p{N}]+/gu
  let match: RegExpExecArray | null
  while ((match = re.exec(text)) !== null) {
    const raw = match[0] ?? ""
    const start = match.index
    const token: ScannedToken = { token: raw.toLowerCase(), start, end: start + raw.length }
    buffer.push(token)
    if (buffer.length > maxLen) buffer.shift()
    for (let i = 0; i < clauses.length; i++) {
      const clause = clauses[i]
      if (!clause || !clauseMatchesTail(buffer, clause.tokens)) continue
      occurrences[i] = (occurrences[i] ?? 0) + 1
      if (onMatch) {
        const first = buffer[buffer.length - clause.tokens.length]
        if (onMatch(i, first?.start ?? start, token.end) === true) return occurrences
      }
    }
  }
  return occurrences
}

/** Presence of each positive clause plus whether an excluded clause occurs. */
export function matchClausesInText(
  text: string,
  query: string | QueryClause[],
): { excluded: boolean; matchedPositive: boolean[] } {
  const clauses = typeof query === "string" ? parseSearchQuery(query) : query
  const positive = clauses.filter((clause) => !clause.exclude)
  const occurrences = scanClauseOccurrences(text, clauses)
  let positiveIndex = 0
  let excluded = false
  const matchedPositive: boolean[] = []
  for (let i = 0; i < clauses.length; i++) {
    const clause = clauses[i]
    if (!clause) continue
    const present = (occurrences[i] ?? 0) > 0
    if (clause.exclude) {
      if (present) excluded = true
    } else {
      matchedPositive[positiveIndex++] = present
    }
  }
  return { excluded, matchedPositive: matchedPositive.slice(0, positive.length) }
}

function firstPositiveMatch(
  text: string,
  clauses: QueryClause[],
): { start: number; end: number } | null {
  const positive = clauses
    .map((clause, index) => ({ clause, index }))
    .filter((item) => !item.clause.exclude)
  if (positive.length === 0) return null
  let found: { start: number; end: number } | null = null
  const positiveClauses = positive.map((item) => item.clause)
  scanClauseOccurrences(text, positiveClauses, (_clauseIndex, start, end) => {
    found = { start, end }
    return true
  })
  return found
}

export interface ClauseScore {
  ok: boolean
  matchedPositive: number
  totalPositive: number
  score: number
}

/** Score one visible text against a query using the same clause semantics as search. */
export function scoreTextAgainstQuery(text: string, query: string | QueryClause[]): ClauseScore {
  const clauses = typeof query === "string" ? parseSearchQuery(query) : query
  const positive = clauses.filter((clause) => !clause.exclude)
  const occurrences = scanClauseOccurrences(text, clauses)
  let matchedPositive = 0
  let score = 0
  for (let i = 0; i < clauses.length; i++) {
    const clause = clauses[i]
    if (!clause) continue
    const count = occurrences[i] ?? 0
    if (clause.exclude) {
      if (count > 0) {
        return {
          ok: false,
          matchedPositive: 0,
          totalPositive: positive.length,
          score: 0,
        }
      }
      continue
    }
    if (count > 0) {
      matchedPositive++
      score += count
    }
  }
  return {
    ok: matchedPositive === positive.length,
    matchedPositive,
    totalPositive: positive.length,
    score,
  }
}

export function textMatchesQuery(text: string, query: string | QueryClause[]): boolean {
  return scoreTextAgainstQuery(text, query).ok
}

interface TokenSpan {
  token: string
  start: number
  end: number
}

function spans(text: string): TokenSpan[] {
  const out: TokenSpan[] = []
  const re = /[\p{L}\p{N}]+/gu
  let match: RegExpExecArray | null
  while ((match = re.exec(text)) !== null) {
    out.push({
      token: (match[0] ?? "").toLowerCase(),
      start: match.index,
      end: match.index + match[0].length,
    })
  }
  return out
}

/** Character ranges of positive query terms in `text` (excluded terms are never highlighted). */
export function highlightRanges(text: string, query: string | QueryClause[]): Array<[number, number]> {
  const clauses = typeof query === "string" ? parseSearchQuery(query) : query
  const positive = clauses.filter((clause) => !clause.exclude && clause.tokens.length > 0)
  if (positive.length === 0) return []
  const ranges: Array<[number, number]> = []
  scanClauseOccurrences(text, positive, (_clauseIndex, start, end) => {
    ranges.push([start, end])
  })
  ranges.sort((a, b) => a[0] - b[0] || a[1] - b[1])
  const merged: Array<[number, number]> = []
  for (const range of ranges) {
    const last = merged.at(-1)
    if (last && range[0] <= last[1]) {
      last[1] = Math.max(last[1], range[1])
    } else {
      merged.push([range[0], range[1]])
    }
  }
  return merged
}

/** Whether a query contains any positive clause. */
export function hasPositiveTerms(query: string | QueryClause[]): boolean {
  const clauses = typeof query === "string" ? parseSearchQuery(query) : query
  return clauses.some((clause) => !clause.exclude)
}

export type { SessionInfo }

export interface SummaryLine {
  label: string
  speaker: string
  text: string
  /** Full visible text for terminal-width-aware re-centering at render time. */
  fullText?: string
  kind: "first" | "match" | "last" | "context" | "note" | "title" | "metadata"
}

function collapse(value: string): string {
  return value.replace(/\s+/g, " ").trim()
}

function excerpt(value: string, max = 220): string {
  const clean = collapse(value)
  return clean.length > max ? clean.slice(0, max - 1) + "…" : clean
}

interface CellCluster {
  text: string
  width: number
  startCol: number
  endCol: number
}

function cellClusters(text: string): CellCluster[] {
  const out: CellCluster[] = []
  let at = 0
  let col = 0
  while (at < text.length) {
    const packed = clusterAt(text, at)
    const end = clusterEnd(packed)
    const width = clusterWidth(packed)
    out.push({ text: text.slice(at, end), width, startCol: col, endCol: col + width })
    col += width
    at = end
  }
  return out
}

/**
 * A cell-width-aware excerpt around the first positive match in `value`, with ellipses
 * when either side is cut. Wide characters and combining marks are never split.
 */
export function centerExcerpt(
  value: string,
  query: string | QueryClause[],
  maxCells = 220,
): string {
  const clean = collapse(value)
  if (!clean || maxCells <= 0) return ""
  const total = widthOf(clean)
  if (total <= maxCells) return clean
  const clauses = typeof query === "string" ? parseSearchQuery(query) : query
  const match = firstPositiveMatch(clean, clauses)
  let focusStart = 0
  let focusEnd = Math.min(total, maxCells)
  if (match) {
    focusStart = widthOf(clean.slice(0, match.start))
    focusEnd = widthOf(clean.slice(0, match.end))
  }
  const contentMax = Math.max(1, maxCells - 2)
  const focusWidth = Math.max(0, focusEnd - focusStart)
  let startCol: number
  if (focusWidth >= contentMax) {
    startCol = focusStart
  } else {
    startCol = focusStart - Math.floor((contentMax - focusWidth) / 2)
  }
  startCol = Math.max(0, Math.min(startCol, Math.max(0, total - contentMax)))
  const clusters = cellClusters(clean)
  let from = 0
  while (from < clusters.length && (clusters[from]?.endCol ?? total) <= startCol) from++
  let to = from
  let used = 0
  while (to < clusters.length) {
    const cluster = clusters[to]
    if (!cluster) break
    if (used + cluster.width > contentMax && used > 0) break
    used += cluster.width
    to++
    if (used >= contentMax) break
  }
  // Never let a window end before the focused match when it fits.
  if (focusWidth <= contentMax && to < clusters.length) {
    const lastEnd = clusters[to - 1]?.endCol ?? startCol
    if (lastEnd < focusEnd) {
      while (to < clusters.length && (clusters[to - 1]?.endCol ?? 0) < focusEnd) to++
    }
  }
  const piece = clusters
    .slice(from, to)
    .map((cluster) => cluster.text)
    .join("")
  const left = from > 0 ? "…" : ""
  const right = to < clusters.length ? "…" : ""
  return `${left}${piece}${right}`
}

function turnSearchText(turn: { role: string; text: string; tool?: string }): string {
  return turn.role === "tool" ? turn.tool ?? "" : turn.text
}

function summaryLine(
  label: string,
  turn: { speaker: string; role: string; text: string; tool?: string },
  kind: SummaryLine["kind"],
  query: string | QueryClause[],
  maxChars = 220,
): SummaryLine {
  if (turn.role === "tool") {
    return { label, speaker: turn.speaker, text: `${turn.tool ?? "tool"} (collapsed)`, kind }
  }
  const fullText = collapse(turn.text)
  const text = centerExcerpt(fullText, query, maxChars)
  return { label, speaker: turn.speaker, text, fullText, kind }
}

function addUnique(lines: SummaryLine[], line: SummaryLine, seen: Set<string>) {
  const key = `${line.kind === "note" ? "note" : ""}${collapse(line.text).toLowerCase()}`
  if (!key || seen.has(key)) return
  seen.add(key)
  lines.push(line)
}

/** Build the query-aware summary lines shown under the picker and in the side preview. */
export function buildSummary(
  turns: ReadonlyArray<{ id: string; role: "user" | "assistant" | "tool"; speaker: string; text: string; tool?: string }>,
  query: string,
  session: { title?: string | null; cwd?: string | null; model?: string | null; provider?: string | null; id: string; format: string; path: string },
): SummaryLine[] {
  const clauses = parseSearchQuery(query)
  const positive = clauses.filter((clause) => !clause.exclude)
  const lines: SummaryLine[] = []
  const seen = new Set<string>()
  if (positive.length === 0) {
    const firstTurn = turns.find((turn) => turn.role === "user") ?? turns.find((turn) => turn.role !== "tool")
    const lastTurn = [...turns].reverse().find((turn) => turn.role === "assistant") ?? [...turns].reverse().find((turn) => turn.role !== "tool")
    if (firstTurn) addUnique(lines, summaryLine("First", firstTurn, "first", clauses), seen)
    if (lastTurn && lastTurn.id !== firstTurn?.id) {
      addUnique(lines, summaryLine("Last", lastTurn, "last", clauses), seen)
    }
    return lines
  }
  const scored = turns.map((turn, index) => ({
    turn,
    index,
    score: scoreTextAgainstQuery(turnSearchText(turn), clauses),
  }))
  const full = scored.filter((item) => item.score.ok)
  if (full.length > 0) {
    const best = [...full].sort(
      (a, b) =>
        b.score.score - a.score.score ||
        (a.turn.role === "tool" ? 1 : 0) - (b.turn.role === "tool" ? 1 : 0) ||
        a.index - b.index,
    )[0]
    if (best) {
      addUnique(lines, summaryLine("Match", best.turn, "match", clauses), seen)
      const neighbor =
        turns[best.index + 1] && turns[best.index + 1]?.role !== "tool"
          ? turns[best.index + 1]
          : turns[best.index - 1] && turns[best.index - 1]?.role !== "tool"
            ? turns[best.index - 1]
            : undefined
      if (neighbor) addUnique(lines, summaryLine("Context", neighbor, "context", clauses), seen)
      const first = turns.find((turn) => turn.role === "user")
      if (first) addUnique(lines, summaryLine("First", first, "first", clauses), seen)
      const last = [...turns].reverse().find((turn) => turn.role === "assistant")
      if (last) addUnique(lines, summaryLine("Last", last, "last", clauses), seen)
      return lines.slice(0, 4)
    }
  }
  // No single turn contains all terms: find the strongest partial turn and be explicit.
  const partial = scored
    .filter((item) => item.score.matchedPositive > 0)
    .sort(
      (a, b) =>
        b.score.matchedPositive - a.score.matchedPositive ||
        b.score.score - a.score.score ||
        a.index - b.index,
    )[0]
  if (partial) {
    addUnique(lines, summaryLine("Match", partial.turn, "match", clauses), seen)
    const otherTurns = scored.filter(
      (item) => item.index !== partial.index && item.score.matchedPositive > 0,
    ).length
    addUnique(
      lines,
      {
        label: "Note",
        speaker: "",
        text: `Other query terms match in ${otherTurns} other turn${otherTurns === 1 ? "" : "s"}; no single message has every term.`,
        kind: "note",
      },
      seen,
    )
    const first = turns.find((turn) => turn.role === "user")
    if (first) addUnique(lines, summaryLine("First", first, "first", clauses), seen)
    const last = [...turns].reverse().find((turn) => turn.role === "assistant")
    if (last) addUnique(lines, summaryLine("Last", last, "last", clauses), seen)
    return lines.slice(0, 4)
  }
  if (session.title && scoreTextAgainstQuery(session.title, clauses).ok) {
    return [
      { label: "Title", speaker: "", text: `Title-only match: ${excerpt(session.title)}`, kind: "title" },
      { label: "Note", speaker: "", text: "No visible message contains all query terms.", kind: "note" },
    ]
  }
  const metadata = [session.cwd, session.model, session.provider, session.id, session.format, session.path]
    .filter(Boolean)
    .join(" ")
  if (scoreTextAgainstQuery(metadata, clauses).ok) {
    return [
      { label: "Meta", speaker: "", text: "Metadata-only match (no visible message contains all terms).", kind: "metadata" },
    ]
  }
  return []
}
