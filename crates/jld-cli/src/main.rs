//! `jld`: fast local search over JSON Lines files.

mod cmds;
mod error;
mod output;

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
