import {
  expandHome,
  loadConfig,
  saveConfig,
  suggestSourceName,
  type StoredConfig,
} from "./config.ts"

export interface CliArgs {
  sources: string[]
  dest?: string
  jld?: string
  help: boolean
}

export function parseArgs(argv: string[]): CliArgs {
  const out: CliArgs = { sources: [], help: false }
  const positionals: string[] = []
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i] ?? ""
    if (arg === "-h" || arg === "--help") {
      out.help = true
    } else if (arg === "-s" || arg === "--source") {
      const value = argv[++i]
      if (value) out.sources.push(value)
    } else if (arg.startsWith("--source=")) {
      out.sources.push(arg.slice("--source=".length))
    } else if (arg === "-d" || arg === "--dest" || arg === "--destination") {
      out.dest = argv[++i]
    } else if (arg.startsWith("--dest=")) {
      out.dest = arg.slice("--dest=".length)
    } else if (arg === "--jld") {
      out.jld = argv[++i]
    } else if (arg.startsWith("--jld=")) {
      out.jld = arg.slice("--jld=".length)
    } else if (!arg.startsWith("-")) {
      positionals.push(arg)
    }
  }
  if (out.sources.length === 0 && positionals[0]) out.sources.push(positionals[0])
  if (!out.dest && positionals[1]) out.dest = positionals[1]
  return out
}

/** Load shared sources/destination config and persist any --source additions. */
export function loadRuntimeConfig(args: CliArgs): {
  config: StoredConfig
  dest: string
} {
  const config = loadConfig()
  for (const rawSource of args.sources) {
    const normalized = expandHome(rawSource)
    if (!config.sources.some((source) => source.path === normalized)) {
      config.sources.push({
        name: suggestSourceName(normalized, config.sources),
        path: normalized,
      })
      saveConfig(config)
    }
  }
  const dest = args.dest ? expandHome(args.dest) : (process.env.JLD_DEST ?? config.dest ?? "")
  return { config, dest }
}
