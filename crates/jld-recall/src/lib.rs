//! # jld-recall
//!
//! Take a developer from a half-remembered fragment to the exchange in a local coding
//! session that resolves it — and let them verify it in the original conversation.
//!
//! This crate is a product layer **in front of** the generic engine. It never changes the
//! engine's storage format: a project's approved sources (Claude Code and pi transcripts,
//! which live outside the project directory) are normalized by the presets of `jld-sessions`
//! into a private **staging** tree of visible-text-only events, and that tree is indexed by
//! an ordinary append-only collection. Everything the engine guarantees — stable IDs,
//! pinned snapshots, atomic updates, compaction, concurrent readers — is inherited.
//!
//! ```text
//! sources ──discover (paths only)──▶ approval ──normalize──▶ staging/<source>/<relpath>.jsonl
//!                                                              │ scope- and cutoff-filtered
//!                                                              ▼
//!                                       generic jld-engine collection (one per project)
//!                                                              ▼
//!                          recall (grouped by session) · context (turns, parent links) · references
//! ```
//!
//! Modules:
//! - [`store`] — approved projects and their sources (`$XDG_CONFIG_HOME/jld/projects`),
//!   per-file bookkeeping and the collection UUID (`$XDG_CACHE_HOME/jld/projects`).
//! - [`discover`] — candidate sources from known locations, by path and metadata only.
//! - [`stage`] — crash-safe normalization of changed source files into staging.
//! - [`refresh`] — one freshness pass: stage, index, account for the disk budget, report.
//! - [`recall`] — grouped, ranked, filtered search with coverage and freshness.
//! - [`context`] — the turns around a hit, following parent links where recorded.
//! - [`reference`] — copyable, versioned references to an event at a snapshot.
//! - [`disk`], [`timefmt`] — free space, sizes, local time and relative durations.
//! - [`demo`] — a synthetic, self-contained tour that needs no personal history.

pub mod context;
pub mod demo;
pub mod discover;
pub mod disk;
pub mod recall;
pub mod reference;
pub mod refresh;
pub mod short;
pub mod stage;
pub mod store;
pub mod timefmt;

use std::io;
use std::path::{Path, PathBuf};

use jld_core::error::ErrorKind;
use jld_core::schema::Schema;

pub use context::{ContextReport, ContextRequest, Resolution};
pub use recall::{RecallReport, RecallRequest, Sort, Status};
pub use reference::Reference;
pub use refresh::{RefreshOptions, RefreshReport};
pub use store::{Project, ProjectConfig, SourceConfig, State};

/// Version of the JSON documents `recall --json` and `context --json` emit.
pub const OUTPUT_VERSION: u32 = 1;

/// Default number of sessions `recall` returns.
pub const DEFAULT_SESSIONS: usize = 5;
/// Largest number of sessions or events one `recall` returns.
pub const MAX_RESULTS: usize = 1_000;

/// A candidate source found by discovery: where it is and how big, nothing more.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CandidateSummary {
    pub name: String,
    pub path: PathBuf,
    pub format: String,
    pub files: u64,
    pub bytes: u64,
}

/// Everything the user needs to decide on a first run, before anything is read.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalInfo {
    /// Canonical project root.
    pub root: PathBuf,
    /// Candidates from known locations (metadata only).
    pub candidates: Vec<CandidateSummary>,
    /// Where the index and the normalized copies will be written.
    pub storage: PathBuf,
    /// Free bytes at `storage`.
    pub free_bytes: u64,
    /// The command that approves this project noninteractively.
    pub command: String,
}

/// Failure of the recall layer, with the exit-code class of the CLI.
#[derive(Debug)]
pub struct RecallError {
    pub kind: ErrorKind,
    pub message: String,
    /// Set when the project is not approved yet (boxed: the candidates list is large).
    pub approval: Option<Box<ApprovalInfo>>,
    /// Set when a refresh failed but a previous snapshot exists.
    pub stale_available: bool,
}

impl RecallError {
    pub fn usage(message: impl Into<String>) -> RecallError {
        RecallError {
            kind: ErrorKind::Usage,
            message: message.into(),
            approval: None,
            stale_available: false,
        }
    }

    pub fn unavailable(message: impl Into<String>) -> RecallError {
        RecallError {
            kind: ErrorKind::Unavailable,
            message: message.into(),
            approval: None,
            stale_available: false,
        }
    }

    pub fn io(message: impl Into<String>) -> RecallError {
        RecallError {
            kind: ErrorKind::Io,
            message: message.into(),
            approval: None,
            stale_available: false,
        }
    }

    pub fn with_stale(mut self) -> RecallError {
        self.stale_available = true;
        self
    }

    pub fn approval(info: ApprovalInfo) -> RecallError {
        RecallError {
            kind: ErrorKind::Usage,
            message: format!(
                "project {} is not approved; approve with: {}",
                info.root.display(),
                info.command
            ),
            approval: Some(Box::new(info)),
            stale_available: false,
        }
    }
}

impl std::fmt::Display for RecallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RecallError {}

impl From<jld_engine::EngineError> for RecallError {
    fn from(e: jld_engine::EngineError) -> RecallError {
        RecallError {
            kind: e.kind(),
            message: e.to_string(),
            approval: None,
            stale_available: false,
        }
    }
}

impl From<io::Error> for RecallError {
    fn from(e: io::Error) -> RecallError {
        RecallError::io(e.to_string())
    }
}

impl From<serde_json::Error> for RecallError {
    fn from(e: serde_json::Error) -> RecallError {
        RecallError::io(format!("json: {e}"))
    }
}

impl From<jld_core::query::QueryError> for RecallError {
    fn from(e: jld_core::query::QueryError) -> RecallError {
        RecallError::usage(e.to_string())
    }
}

impl From<jld_core::filter::FilterError> for RecallError {
    fn from(e: jld_core::filter::FilterError) -> RecallError {
        RecallError::usage(e.to_string())
    }
}

impl From<jld_core::schema::SchemaError> for RecallError {
    fn from(e: jld_core::schema::SchemaError) -> RecallError {
        RecallError::usage(e.to_string())
    }
}

impl From<jld_sessions::FormatError> for RecallError {
    fn from(e: jld_sessions::FormatError) -> RecallError {
        RecallError::usage(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, RecallError>;

/// Receives one line per phase of a long refresh. Implementations must be cheap.
pub trait Progress: Send + Sync {
    fn phase(&self, message: &str);
}

/// A progress sink that drops everything.
pub struct Silent;
impl Progress for Silent {
    fn phase(&self, _message: &str) {}
}

/// Where JLD keeps its data: the registry's directories.
#[derive(Debug, Clone)]
pub struct Locations {
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl Locations {
    /// The platform/XDG directories (`$XDG_CONFIG_HOME/jld`, `$XDG_CACHE_HOME/jld`).
    pub fn new() -> Result<Locations> {
        let reg = jld_engine::Registry::new()?;
        Ok(Locations {
            config_dir: reg.config_dir().to_path_buf(),
            cache_dir: reg.cache_dir().to_path_buf(),
        })
    }

    /// Explicit directories (tests, sandboxes).
    pub fn with_dirs(config_dir: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>) -> Locations {
        Locations {
            config_dir: config_dir.into(),
            cache_dir: cache_dir.into(),
        }
    }

    pub fn projects_config_dir(&self) -> PathBuf {
        self.config_dir.join("projects")
    }

    pub fn projects_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("projects")
    }
}

/// The index schema of a project collection: fixed, derived from the normalized event.
pub fn session_schema() -> Schema {
    Schema::from_toml(
        r#"
include = ["**/*.jsonl"]
mode = "append-only"
text = [{ path = "/text", boost = 3.0 }, { path = "/tool", boost = 1.0 }, { path = "/tool_text", boost = 0.5 }]
keyword = ["/session", "/role", "/kind", "/tool", "/outcome", "/source", "/project", "/entry", "/event_id"]
integer = ["/time_ms", "/line"]
datetime = ["/time_ms"]
boolean = []
"#,
    )
    .expect("the session schema is valid")
}

/// Current time in unix milliseconds.
pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Abbreviate the home directory as `~` for display.
pub fn tilde(path: &str) -> String {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .and_then(|h| {
            let home = h.to_string_lossy();
            path.strip_prefix(home.as_ref())
                .filter(|rest| rest.is_empty() || rest.starts_with('/'))
                .map(|rest| format!("~{rest}"))
        })
        .unwrap_or_else(|| path.to_owned())
}

/// A source name is also a directory name under staging: keep it to one safe segment.
pub fn validate_source_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !name.starts_with('.');
    if ok {
        Ok(())
    } else {
        Err(RecallError::usage(
            "source name must be 1–64 chars of [A-Za-z0-9._-] and not start with '.'",
        ))
    }
}

/// Canonicalize a directory that must exist.
pub fn canonical_root(path: &Path) -> Result<PathBuf> {
    let canonical = std::fs::canonicalize(path).map_err(|e| {
        RecallError::usage(format!("cannot resolve project {}: {e}", path.display()))
    })?;
    if !canonical.is_dir() {
        return Err(RecallError::usage(format!(
            "project {} is not a directory",
            path.display()
        )));
    }
    Ok(canonical)
}

/// Create a directory and its parents, the leaf owner-only.
pub(crate) fn create_private_dir_all(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Write a file atomically: to a unique temporary in the same directory, fsynced, then
/// renamed. Unique temporary names keep concurrent processes from clobbering each other.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "jld".to_owned());
    let tmp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        if let Some(dir) = path.parent() {
            let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
