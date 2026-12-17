//! `jld`: fast local search over JSON Lines files.

mod cmds;
mod convert;
mod error;
mod output;
mod sessions;

use std::io::{self, BufWriter, Write};
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use jld_engine::discovery::{DEFAULT_DISCOVER_LIMIT, MAX_DISCOVER_LIMIT, MAX_RANGE_RECORDS};

use crate::error::CliError;
use crate::output::{PipeTolerant, diag};

#[derive(Parser)]
#[command(name = "jld", version, about = "JLD — JSON Lines Dex: the index at the back of your logs.\nIndex a directory of .jsonl/.ndjson once, then search it in milliseconds:\nranked text, phrases, -exclusions and typed --where filters, offline, no daemon.", after_help = EXIT_CODES)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

const EXIT_CODES: &str = "\
Exit codes:
  0  success, including an empty search result
  2  usage or schema error
  3  index unavailable, or no record for an ID or PATH:LINE
  4  I/O error, corruption or failed ingestion
  5  update succeeded but invalid lines were skipped";

#[derive(Subcommand)]
enum Command {
    /// Manage collections (one root, one schema, one index each)
    #[command(subcommand)]
    Collection(CollectionCommand),
    /// Index new, changed and removed files
    Update(UpdateArgs),
    /// Search by text, typed filters, or both
    Search(SearchArgs),
    /// Print the original record for an ID or PATH:LINE
    Get(GetArgs),
    /// Print several records by ID, line, line range or glob
    ///
    /// Each SPEC is one of:
    ///
    ///   ID               a record ID, as printed by `search --ids`
    ///   PATH:LINE        the record at a line (1-based)
    ///   PATH:FROM:COUNT  COUNT records from line FROM on (`PATH:FROM:` takes --lines)
    ///   PATH             the first --lines records
    ///
    /// PATH is relative to the collection root. With `*` or `?` it selects every indexed file
    /// matching it, in path order; as in a schema's `include`, only `**` crosses `/`. COUNT
    /// counts records: blank and invalid lines are passed over. A comma separates specs, so
    /// match a comma in a path with `?`.
    ///
    /// A SPEC without records is reported on stderr as `not found: SPEC`; the exit code stays 0.
    #[command(verbatim_doc_comment)]
    MultiGet(MultiGetArgs),
    /// Count records matching every filter
    Count(CountArgs),
    /// Show snapshot, size and error statistics
    Status(StatusArgs),
    /// Re-index everything, optionally with a new schema
    Rebuild(RebuildArgs),
    /// Merge segments and reclaim the space of deleted records
    ///
    /// Record IDs and filter results do not change, and source files are not read. Searches
    /// keep working meanwhile, but an update started before it finishes fails. Needs free disk
    /// space for a second copy of the index, and then of each payload file it rewrites.
    Compact(CompactArgs),
    /// Recover a past fix, decision or failure from local coding sessions
    ///
    /// Indexes the approved session sources of a project (checking them for changes first),
    /// then lists the sessions that match, best first by evidence-bearing outcomes rather
    /// than repeated retries, with a match-centered excerpt, nearby confirming context and
    /// one short `jld context @…` command per result. Run it from the project directory.
    Recall(RecallArgs),
    /// Open the turns around a record: who said what, in order
    ///
    /// Accepts the short `@…` command printed by `recall` (resolved strictly against the
    /// approved project and its current snapshot: ambiguous, revoked or stale IDs are
    /// rejected), a `jldref1.…` full reference (strict: it either resolves to the same
    /// event or reports that it expired), or a record ID with --project.
    Context(ContextArgs),
    /// Manage approved projects and their session sources
    #[command(subcommand)]
    Project(ProjectCommand),
    /// Generate and index a synthetic demo (no access to personal sessions)
    Demo(DemoArgs),
    /// Find an LLM session in one directory and rewrite it to match another directory's schema
    ///
    /// Point --source at a directory of sessions and --dest at the destination directory.
    /// The converter samples the JSONL files in each directory, infers the source and target
    /// schemas and layouts (Claude Code, pi, Codex, or a generic JSONL schema), finds a session
    /// by path, id/prefix or text query, adapts the conversation to the target schema, checks
    /// it, and copies it into the destination layout. With no directories, defaults to Codex
    /// → Claude Code in their standard locations. Existing target files are never overwritten
    /// without --force.
    #[command(verbatim_doc_comment)]
    Convert(ConvertArgs),
    /// Migrate a session between Claude Code, pi and Codex session directories
    ///
    /// A convenience command for `jld convert`: use `--from` and `--to` with
    /// `claude-code`, `pi` or `codex` to copy a session between their standard
    /// session directories (for example Codex → Claude Code, Codex → pi,
    /// Claude Code → pi, pi → Codex). `--source` / `--dest` override the
    /// directories, and `--list` / `--dry-run` / `--json` / `--force` behave as
    /// in `jld convert`. Sources are never modified.
    #[command(verbatim_doc_comment)]
    Migrate(ConvertArgs),
}

#[derive(Subcommand)]
enum CollectionCommand {
    /// Register a directory and create an empty index
    Add {
        name: String,
        /// Directory containing the JSONL files
        root: PathBuf,
        /// Schema TOML file (default: index every string as text, no filters)
        #[arg(long, value_name = "FILE")]
        schema: Option<PathBuf>,
    },
    /// List collections: name, root, uuid, files, live records (tab-separated)
    List,
    /// Show a collection's definition and status
    Show { name: String },
    /// Show the indexed fields and their most frequent values, to write filters from
    ///
    /// One block per field: type, records holding it, distinct values, and the top values with
    /// the number of records holding each. Reads index statistics only, never records or
    /// source files. Counts are exact for live documents; terms of replaced records are not
    /// shown, and are purged by `jld compact`.
    Metadata {
        name: String,
        /// Values shown per field (1-1000)
        #[arg(long, value_name = "N", default_value_t = DEFAULT_DISCOVER_LIMIT as u16,
              value_parser = clap::value_parser!(u16).range(1..=MAX_DISCOVER_LIMIT as i64))]
        limit: u16,
        /// Print the summary as JSON
        #[arg(long)]
        json: bool,
    },
    /// Remove a collection and its index (source files are untouched)
    Remove { name: String },
    /// Rename a collection, keeping its index and record IDs
    Rename { old: String, new: String },
}

#[derive(Args)]
struct Target {
    /// Collection name or UUID
    #[arg(short = 'c', long = "collection", value_name = "NAME")]
    collection: String,
}

#[derive(Args)]
struct IngestArgs {
    /// Re-read and hash every committed file, repairing hidden edits
    #[arg(long)]
    verify: bool,
    /// Abort on any invalid record, keeping the previous snapshot
    #[arg(long)]
    strict: bool,
    /// Writer threads (0 = automatic)
    #[arg(long, value_name = "N", default_value_t = 0)]
    threads: usize,
    /// Print the full report as JSON on stdout
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct UpdateArgs {
    #[command(flatten)]
    target: Target,
    #[command(flatten)]
    ingest: IngestArgs,
}

#[derive(Args)]
struct RebuildArgs {
    #[command(flatten)]
    target: Target,
    /// Replace the schema with this TOML file
    #[arg(long, value_name = "FILE")]
    schema: Option<PathBuf>,
    #[command(flatten)]
    ingest: IngestArgs,
}

#[derive(Args)]
struct SearchArgs {
    #[command(flatten)]
    target: Target,
    /// Terms are ANDed; double quotes mark phrases; -term excludes
    #[arg(allow_hyphen_values = true)]
    query: Option<String>,
    /// Filter such as '/status>=500' or '/service="api"' (repeatable, ANDed)
    #[arg(long = "where", value_name = "EXPR")]
    filters: Vec<String>,
    /// Print record IDs only
    #[arg(long, conflicts_with_all = ["raw", "jsonl"])]
    ids: bool,
    /// Print original records only
    #[arg(long, conflicts_with = "jsonl")]
    raw: bool,
    /// Print JSON envelopes: id, path, line, offset, score, record
    #[arg(long)]
    jsonl: bool,
    /// Maximum number of results (1-1000)
    #[arg(short = 'k', long, value_name = "N", default_value_t = jld_core::DEFAULT_K as u16,
          value_parser = clap::value_parser!(u16).range(1..=jld_core::MAX_K as i64))]
    limit: u16,
    /// Print the query plan, timings and counters to stderr
    #[arg(long)]
    explain: bool,
    /// Resume a filter-only search after this record (PATH:LINE or an ID): the last hit of
    /// the previous page. Filter-only results are ordered by path then line, so pages chain.
    #[arg(long, value_name = "PATH:LINE|ID")]
    after: Option<String>,
}

#[derive(Args)]
struct GetArgs {
    #[command(flatten)]
    target: Target,
    /// Record ID, as printed by `search --ids`, or the path and 1-based line of a record
    #[arg(value_name = "ID|PATH:LINE")]
    record: String,
    /// Print the original record (the default; accepted for symmetry with `search`)
    #[arg(long = "raw")]
    _raw: bool,
}

#[derive(Args)]
struct MultiGetArgs {
    #[command(flatten)]
    target: Target,
    /// ID, PATH:LINE, PATH:FROM:COUNT or PATH (comma-separated, repeatable)
    #[arg(value_name = "SPEC", required = true, value_delimiter = ',')]
    specs: Vec<String>,
    /// Print original records only
    #[arg(long, conflicts_with = "jsonl")]
    raw: bool,
    /// Print JSON envelopes as `search --jsonl` does, with a null score
    #[arg(long)]
    jsonl: bool,
    /// Records per file when a SPEC has no COUNT (1-1000)
    #[arg(long, value_name = "N", default_value_t = 10,
          value_parser = clap::value_parser!(u16).range(1..=MAX_RANGE_RECORDS as i64))]
    lines: u16,
    /// Skip files with more indexed bytes than this, with a warning (IDs are always read)
    #[arg(long, value_name = "N", default_value_t = 10 * 1024 * 1024)]
    max_bytes: u64,
}

#[derive(Args)]
struct CountArgs {
    #[command(flatten)]
    target: Target,
    /// Filter such as '/status>=500' (repeatable, ANDed; none counts every record)
    #[arg(long = "where", value_name = "EXPR")]
    filters: Vec<String>,
}

#[derive(Args)]
struct StatusArgs {
    #[command(flatten)]
    target: Target,
    /// Print the status as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct CompactArgs {
    #[command(flatten)]
    target: Target,
    /// Print the full report as JSON on stdout
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ProjectTarget {
    /// Project root (default: the current directory)
    #[arg(short = 'p', long = "project", value_name = "DIR", global = true)]
    project: Option<PathBuf>,
}

#[derive(Args)]
struct RecallArgs {
    #[command(flatten)]
    target: ProjectTarget,
    /// Terms are ANDed; double quotes mark phrases; -term excludes. One argument: quote it.
    #[arg(allow_hyphen_values = true)]
    query: Option<String>,
    /// Restrict to an approved source by name (repeatable)
    #[arg(long = "source", value_name = "NAME")]
    sources: Vec<String>,
    /// Only matching events with this role: user, assistant or tool
    #[arg(long)]
    role: Option<String>,
    /// Only events of this tool (for example bash, edit, Bash)
    #[arg(long)]
    tool: Option<String>,
    /// Only tool results that failed (events whose outcome is unknown are not matched)
    #[arg(long)]
    failed: bool,
    /// Only events since: 30d, 12h, 2w, 90m, a local date (2026-12-01) or a full instant
    #[arg(long)]
    since: Option<String>,
    /// Only events before (same forms as --since)
    #[arg(long)]
    until: Option<String>,
    /// Order sessions by relevance (default), newest or oldest
    #[arg(long, value_name = "MODE", default_value = "relevance")]
    sort: SortMode,
    /// List matching events instead of sessions
    #[arg(long)]
    ungrouped: bool,
    /// Sessions (or events with --ungrouped) to return (1-1000)
    #[arg(short = 'k', long = "limit", value_name = "N", default_value_t = jld_recall::DEFAULT_SESSIONS as u16,
          value_parser = clap::value_parser!(u16).range(1..=jld_recall::MAX_RESULTS as i64))]
    limit: u16,
    /// Answer from the last snapshot without checking sources (labelled stale)
    #[arg(long)]
    last_snapshot: bool,
    /// Print the versioned JSON report on stdout (progress and notices go to stderr)
    #[arg(long)]
    json: bool,
    /// Approve a not-yet-approved project without prompting (with the sources found in known locations)
    #[arg(long)]
    yes: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum SortMode {
    Relevance,
    Newest,
    Oldest,
}

#[derive(Args)]
struct ContextArgs {
    #[command(flatten)]
    target: ProjectTarget,
    /// A `@short` ID or `jldref1.…` reference from `recall`, or a record ID (with --project)
    #[arg(value_name = "REF|ID")]
    reference: String,
    /// Turns before the record (0-50)
    #[arg(long, value_name = "N", default_value_t = jld_recall::context::DEFAULT_TURNS as u16,
          value_parser = clap::value_parser!(u16).range(0..=jld_recall::context::MAX_TURNS as i64))]
    before: u16,
    /// Turns after the record (0-50)
    #[arg(long, value_name = "N", default_value_t = jld_recall::context::DEFAULT_TURNS as u16,
          value_parser = clap::value_parser!(u16).range(0..=jld_recall::context::MAX_TURNS as i64))]
    after: u16,
    /// Check sources for changes before opening (default: use the current snapshot)
    #[arg(long)]
    refresh: bool,
    /// Print the versioned JSON report on stdout
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ConvertArgs {
    /// Path, session id/prefix, or text query (title, prompt, visible messages)
    #[arg(value_name = "SESSION")]
    query: Option<String>,
    /// Directory of LLM sessions to search (schema inferred from its files)
    #[arg(
        long = "source",
        alias = "from-dir",
        alias = "source-dir",
        value_name = "DIR"
    )]
    source: Option<PathBuf>,
    /// Destination directory of LLM sessions (schema/layout inferred from its files)
    #[arg(
        long = "dest",
        alias = "to-dir",
        alias = "destination",
        alias = "dest-dir",
        value_name = "DIR"
    )]
    dest: Option<PathBuf>,
    /// Explicit source format override: codex, claude-code or pi (default: infer)
    #[arg(long, value_name = "FORMAT")]
    from: Option<String>,
    /// Explicit target format override: codex, claude-code or pi (default: infer)
    #[arg(long, value_name = "FORMAT")]
    to: Option<String>,
    /// Legacy alias for --dest; assumes claude-code when --to is omitted
    #[arg(long, value_name = "DIR")]
    out: Option<PathBuf>,
    /// Filter source sessions by project directory and use as fallback working directory
    #[arg(short = 'p', long = "project", value_name = "DIR")]
    project: Option<PathBuf>,
    /// Pick the newest matching session instead of requiring a clear best match
    #[arg(long)]
    latest: bool,
    /// List matching source sessions without converting
    #[arg(long)]
    list: bool,
    /// Target session id (a UUID; default: a new UUID)
    #[arg(long, value_name = "UUID")]
    session_id: Option<String>,
    /// Print the converted JSONL on stdout instead of writing a file
    #[arg(long, conflicts_with = "json")]
    stdout: bool,
    /// Validate and report without writing anything
    #[arg(long)]
    dry_run: bool,
    /// Overwrite an existing target session file
    #[arg(long)]
    force: bool,
    /// Include normalized visible search text in `--list --json` results (used by the TUI)
    #[arg(long)]
    with_search_text: bool,
    /// Print the conversion report as JSON on stdout
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct DemoArgs {
    /// Where to put the demo (default: $XDG_CACHE_HOME/jld/demo)
    #[arg(long)]
    dir: Option<PathBuf>,
    /// Append a new confirming turn to the demo's fixed session and search again
    #[arg(long)]
    append_turn: bool,
    /// Approve the demo project without prompting
    #[arg(long)]
    yes: bool,
    /// Print the recall report as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum ProjectCommand {
    /// List approved projects with their sources and disk use
    List,
    /// Show a project's approval, sources, coverage and freshness
    Show {
        #[command(flatten)]
        target: ProjectTarget,
    },
    /// Approve a project and its sources without a prompt (the copyable setup command)
    Add {
        #[command(flatten)]
        target: ProjectTarget,
        /// A directory of sessions to index (repeatable); without it, the known locations
        #[arg(long = "source", value_name = "DIR", requires = "format")]
        source: Vec<PathBuf>,
        /// Format of the --source directory: pi or claude-code (repeatable, in step with --source)
        #[arg(long = "format", value_name = "NAME", value_parser = ["pi", "claude-code"])]
        format: Vec<String>,
        /// Do not look for sources in the known locations (Claude Code, pi)
        #[arg(long)]
        no_discover: bool,
        /// Hard budget for the project's cache directory, for example 2G or 500M
        #[arg(long, value_name = "SIZE")]
        budget: Option<String>,
        /// Index only events from this date on (2026-12-01)
        #[arg(long, value_name = "DATE")]
        cutoff: Option<String>,
        /// Keep tool output for these sources (repeatable); it is ranked below conversation
        #[arg(long = "include-tool-output", value_name = "SOURCE")]
        include_tool_output: Vec<String>,
        /// Name sources by their directory name when a --source is given without a name
        #[arg(long = "name", value_name = "NAME")]
        name: Vec<String>,
    },
    /// Resume indexing a source
    Enable {
        source: String,
        #[command(flatten)]
        target: ProjectTarget,
    },
    /// Stop indexing a source (its data is kept; enable it again later)
    Disable {
        source: String,
        #[command(flatten)]
        target: ProjectTarget,
    },
    /// Remove a source and its staged copy; it is not re-added without a new approval
    Remove {
        source: String,
        #[command(flatten)]
        target: ProjectTarget,
    },
    /// Revoke approval and delete every local copy (source files are never touched)
    Forget {
        #[command(flatten)]
        target: ProjectTarget,
        /// Skip the confirmation prompt
        #[arg(long)]
        yes: bool,
    },
}

fn run(command: Command, out: &mut dyn Write) -> error::Result {
    match command {
        Command::Collection(c) => match c {
            CollectionCommand::Add { name, root, schema } => {
                cmds::collection_add(&name, &root, schema.as_deref())
            }
            CollectionCommand::List => cmds::collection_list(out),
            CollectionCommand::Show { name } => cmds::collection_show(&name, out),
            CollectionCommand::Metadata { name, limit, json } => {
                cmds::collection_metadata(&name, usize::from(limit), json, out)
            }
            CollectionCommand::Remove { name } => cmds::collection_remove(&name),
            CollectionCommand::Rename { old, new } => cmds::collection_rename(&old, &new),
        },
        Command::Update(a) => cmds::update(&a, out),
        Command::Search(a) => cmds::search(&a, out),
        Command::Get(a) => cmds::get(&a, out),
        Command::MultiGet(a) => cmds::multi_get(&a, out),
        Command::Count(a) => cmds::count(&a, out),
        Command::Status(a) => cmds::status(&a, out),
        Command::Rebuild(a) => cmds::rebuild(&a, out),
        Command::Compact(a) => cmds::compact(&a, out),
        Command::Recall(a) => sessions::recall(&a, out),
        Command::Context(a) => sessions::context(&a, out),
        Command::Project(c) => sessions::project(c, out),
        Command::Demo(a) => sessions::demo(&a, out),
        Command::Convert(a) => convert::convert(&a, out),
        Command::Migrate(a) => convert::convert(&a, out),
    }
}

fn main() {
    let cli = Cli::parse();
    let mut out = BufWriter::new(PipeTolerant::new(io::stdout().lock()));
    let mut result = run(cli.command, &mut out);
    // Flush partial results even after a failure; the first error wins.
    if let Err(e) = out.flush() {
        result = result.and(Err(CliError::from(e)));
    }
    if let Err(CliError(e)) = &result {
        diag(&format!("jld: error: {}", e.message.trim_end()));
    }
    std::process::exit(error::exit_code(&result));
}
