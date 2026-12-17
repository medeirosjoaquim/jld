import * as fs from "node:fs"
import * as os from "node:os"
import * as path from "node:path"

export interface Source {
  name: string
  path: string
}

export interface StoredConfig {
  sources: Source[]
  dest?: string
}

export type MigrationFormat = "claude-code" | "pi" | "codex"

export const MIGRATION_FORMATS: Array<{ format: MigrationFormat; label: string }> = [
  { format: "claude-code", label: "Claude Code" },
  { format: "pi", label: "pi" },
  { format: "codex", label: "Codex" },
]

export function formatLabel(format: string): string {
  if (format === "claude-code") return "Claude Code"
  if (format === "pi") return "pi"
  if (format === "codex") return "Codex"
  return format
}

/** Standard destination directory for each supported format. */
export function defaultDestinationDir(format: MigrationFormat): string {
  if (format === "claude-code") {
    return path.join(agentDir("CLAUDE_CONFIG_DIR", [".claude"]), "projects")
  }
  if (format === "pi") {
    return path.join(agentDir("PI_CODING_AGENT_DIR", [".pi", "agent"]), "sessions")
  }
  return path.join(agentDir("CODEX_HOME", [".codex"]), "sessions")
}

export function expandHome(value: string): string {
  const trimmed = value.trim()
  if (trimmed === "~") return os.homedir()
  if (trimmed.startsWith("~/")) return path.join(os.homedir(), trimmed.slice(2))
  return path.resolve(trimmed)
}

export function configPath(): string {
  const custom = process.env.JLD_TUI_CONFIG
  if (custom) {
    return custom.endsWith(".json") ? custom : path.join(custom, "sources.json")
  }
  const base = process.env.XDG_CONFIG_HOME
    ? path.join(process.env.XDG_CONFIG_HOME, "jld-tui")
    : path.join(os.homedir(), ".config", "jld-tui")
  return path.join(base, "sources.json")
}

function agentDir(envName: string, fallback: string[]): string {
  const fromEnv = process.env[envName]
  if (fromEnv && fromEnv.trim()) return fromEnv
  return path.join(os.homedir(), ...fallback)
}

/** Standard session directories that exist on this machine, used on first run. */
export function defaultSources(): Source[] {
  const out: Source[] = []
  const claude = path.join(agentDir("CLAUDE_CONFIG_DIR", [".claude"]), "projects")
  const pi = path.join(agentDir("PI_CODING_AGENT_DIR", [".pi", "agent"]), "sessions")
  const codex = path.join(agentDir("CODEX_HOME", [".codex"]), "sessions")
  for (const [name, dir] of [
    ["claude", claude],
    ["pi", pi],
    ["codex", codex],
  ] as const) {
    try {
      if (fs.statSync(dir).isDirectory()) out.push({ name, path: dir })
    } catch {
      // not present on this machine
    }
  }
  return out
}

export function loadConfig(): StoredConfig {
  const file = configPath()
  if (fs.existsSync(file)) {
    try {
      const parsed = JSON.parse(fs.readFileSync(file, "utf8"))
      const sources: Source[] = []
      if (Array.isArray(parsed?.sources)) {
        for (const item of parsed.sources) {
          if (
            item &&
            typeof item.name === "string" &&
            item.name.trim() &&
            typeof item.path === "string" &&
            item.path.trim()
          ) {
            sources.push({ name: item.name.trim(), path: item.path })
          }
        }
      }
      return {
        sources,
        dest: typeof parsed?.dest === "string" && parsed.dest.trim() ? parsed.dest : undefined,
      }
    } catch {
      // Corrupt config: fall back to defaults but do not overwrite until the user changes it.
      return { sources: defaultSources() }
    }
  }
  return { sources: defaultSources() }
}

export function saveConfig(config: StoredConfig): void {
  const file = configPath()
  const dir = path.dirname(file)
  fs.mkdirSync(dir, { recursive: true })
  const tmp = path.join(dir, `.${path.basename(file)}.tmp-${process.pid}-${Date.now()}`)
  fs.writeFileSync(tmp, JSON.stringify(config, null, 2) + "\n", { mode: 0o600 })
  fs.renameSync(tmp, file)
}

export function suggestSourceName(sourcePath: string, existing: Source[]): string {
  const normalized = expandHome(sourcePath)
  let base = ""
  if (normalized.includes(`${path.sep}.claude${path.sep}`) && normalized.endsWith("projects")) {
    base = "claude"
  } else if (normalized.includes(`${path.sep}.pi${path.sep}`) && normalized.endsWith("sessions")) {
    base = "pi"
  } else if (normalized.includes(`${path.sep}.codex${path.sep}`) && normalized.endsWith("sessions")) {
    base = "codex"
  } else {
    const name = path.basename(normalized)
    const parent = path.basename(path.dirname(normalized))
    base = (name === "projects" || name === "sessions") && parent ? parent : name
  }
  const cleaned = base.replace(/[^A-Za-z0-9._-]+/g, "-").replace(/^-+|-+$/g, "") || "source"
  const taken = new Set(existing.map((source) => source.name.toLowerCase()))
  if (!taken.has(cleaned.toLowerCase())) return cleaned
  for (let i = 2; i < 1000; i++) {
    const candidate = `${cleaned}-${i}`
    if (!taken.has(candidate.toLowerCase())) return candidate
  }
  return `${cleaned}-${Date.now()}`
}

export function validateSourceDirectory(value: string): string | null {
  const normalized = expandHome(value)
  if (!normalized) return "Directory cannot be empty"
  try {
    const stat = fs.statSync(normalized)
    if (!stat.isDirectory()) return `${normalized} is not a directory`
    return null
  } catch {
    return `${normalized} does not exist`
  }
}
