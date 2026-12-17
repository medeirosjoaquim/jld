import assert from "node:assert/strict"
import test from "node:test"
import { widthOf } from "tui"
import {
  buildSummary,
  filterSessionList,
  highlightRanges,
  parseSearchQuery,
  scoreTextAgainstQuery,
  textMatchesQuery,
} from "../src/query.ts"
import type { SessionInfo } from "../src/backend.ts"

const session = (title: string, searchText: string): SessionInfo => ({
  format: "pi",
  id: "s1",
  title,
  cwd: "/work/shop",
  path: "/src/s1.jsonl",
  updated_at: "2026-12-16T09:00:00Z",
  search_text: searchText,
})

test("query parser keeps terms, phrases and exclusions", () => {
  const clauses = parseSearchQuery('"migration lock" -billing timeout')
  assert.equal(clauses.length, 3)
  assert.deepEqual(clauses[0], { phrase: "migration lock", tokens: ["migration", "lock"], exclude: false })
  assert.equal(clauses[1]?.exclude, true)
  assert.deepEqual(clauses[2]?.tokens, ["timeout"])
  assert.equal(textMatchesQuery("The migration lock timed out — timeout", clauses), true)
  assert.equal(textMatchesQuery("The migration lock timed out", 'migration lock -billing'), true)
  assert.equal(textMatchesQuery("The billing migration lock", clauses), false)
})

test("filtering preserves backend phrase/exclusion semantics and ordering", () => {
  const sessions = [
    session("Migration lock recovery", "migration lock recovery | the migration lock fixed | work shop"),
    session("Billing", "billing | billing migration lock settings | work billing"),
    session("Other", "other | unrelated content | work other"),
  ]
  const filtered = filterSessionList(sessions, '"migration lock" -billing')
  assert.equal(filtered.length, 1)
  assert.equal(filtered[0]?.title, "Migration lock recovery")
  assert.equal(filterSessionList(sessions, "missing term").length, 0)
})

test("highlight ranges cover positive terms/phrases and never excluded terms", () => {
  const ranges = highlightRanges("The Migration lock failed while billing ran", "migration lock -billing")
  const highlighted = ranges.map(([start, end]) => "The Migration lock failed while billing ran".slice(start, end))
  assert.deepEqual(highlighted, ["Migration", "lock"])
  const phrase = highlightRanges("migration lock timeout", '"migration lock"')
  assert.deepEqual(phrase, [[0, 14]])
})

test("split-turn matches report partial terms and never infer success", () => {
  const turns = [
    { id: "u1", role: "user" as const, speaker: "You", text: "alpha occurs in this turn" },
    { id: "a1", role: "assistant" as const, speaker: "Assistant", text: "beta occurs in another turn" },
  ]
  const scored = scoreTextAgainstQuery(turns[0]!.text, "alpha beta")
  assert.equal(scored.ok, false)
  assert.equal(scored.matchedPositive, 1)
  assert.equal(scored.totalPositive, 2)
  const lines = buildSummary(turns, "alpha beta", { id: "s1", format: "pi", path: "/s1.jsonl", title: "Split" })
  assert.equal(lines[0]?.label, "Match")
  assert.match(lines[1]?.text ?? "", /Other query terms match in 1 other turn/)
  assert.ok(lines.every((line) => !/confirmed|solved/i.test(line.text)))
})

test("summary shows first/last without a query, title-only honestly and deduplicates", () => {
  const turns = [
    { id: "u1", role: "user" as const, speaker: "You", text: "What fixed the migration?" },
    { id: "a1", role: "assistant" as const, speaker: "Assistant", text: "Migration lock fixed by chunking." },
    { id: "u2", role: "user" as const, speaker: "You", text: "Great, ship it." },
  ]
  const meta = { id: "s1", format: "pi", path: "/s1.jsonl", title: "Migration lock recovery" }
  const empty = buildSummary(turns, "", meta)
  assert.deepEqual(empty.map((line) => line.label), ["First", "Last"])
  assert.match(empty[0]?.text ?? "", /What fixed/)
  assert.match(empty[1]?.text ?? "", /chunking/)
  const matched = buildSummary(turns, "migration lock", meta)
  assert.equal(matched[0]?.label, "Match")
  const texts = matched.map((line) => line.text.toLowerCase())
  assert.equal(new Set(texts).size, texts.length, "no duplicate excerpts")
  const titleOnly = buildSummary(
    [{ id: "u1", role: "user" as const, speaker: "You", text: "No relevant text here." }],
    "quokka marker",
    { ...meta, title: "Quokka marker title" },
  )
  assert.equal(titleOnly[0]?.label, "Title")
  assert.match(titleOnly[0]?.text ?? "", /Title-only match/)
  assert.match(titleOnly[1]?.text ?? "", /No visible message/)
})

test("N3 · summary excerpts center on positive match offsets", () => {
  const meta = { id: "s1", format: "pi", path: "/s1.jsonl", title: "Long" }
  const long = (prefix: string, suffix: string) => `${prefix}needle${suffix}`
  for (const text of [
    long("", " " + "tail ".repeat(60)),
    long("intro ".repeat(30), " tail ".repeat(30)),
    long("intro ".repeat(60), " tail"),
  ]) {
    const lines = buildSummary([{ id: "u1", role: "user", speaker: "You", text }], "needle", meta)
    assert.equal(lines[0]?.kind, "match")
    assert.match(lines[0]?.text ?? "", /needle/)
    assert.ok(widthOf(lines[0]?.text ?? "") <= 220)
  }
  const phraseText = "intro ".repeat(60) + '"needle phrase" tail'
  const phrase = buildSummary([{ id: "u1", role: "user", speaker: "You", text: phraseText }], '"needle phrase"', meta)
  assert.match(phrase[0]?.text ?? "", /needle phrase/)
  const excluded = buildSummary([{ id: "u1", role: "user", speaker: "You", text: long("intro ".repeat(60), " tail") }], "needle -absent", meta)
  assert.match(excluded[0]?.text ?? "", /needle/)
  const wide = "漢".repeat(80) + " needle " + "語".repeat(40)
  const wideLines = buildSummary([{ id: "u1", role: "user", speaker: "You", text: wide }], "needle", meta)
  assert.match(wideLines[0]?.text ?? "", /needle/)
  assert.ok(widthOf(wideLines[0]?.text ?? "") <= 220)
})
