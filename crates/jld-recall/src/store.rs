//! Approved projects, their sources and the per-file bookkeeping of staging.
//!
//! ```text
//! $XDG_CONFIG_HOME/jld/projects/<key>.toml      the approval: root, sources, options
//! $XDG_CACHE_HOME/jld/projects/<key>/state.json collection UUID + per-file bookkeeping
//! $XDG_CACHE_HOME/jld/projects/<key>/staging/   normalized events, one tree per source
//! $XDG_CACHE_HOME/jld/projects/<key>/<uuid>/    the generic collection (index, payload …)
//! ```
//!
//! `<key>` is the first 8 bytes of the BLAKE3 of the canonical root, in hex. A project is
//! approved exactly when its config file exists. Removing a source records it under
//! `excluded_sources` so that discovery never re-adds it silently.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use jld_engine::Collection;
use jld_sessions::{Blocks, Counts};

use crate::{
    Locations, RecallError, Result, canonical_root, create_private_dir_all, disk, session_schema,
    validate_source_name, write_atomic,
};

fn default_true() -> bool {
    true
}

/// One approved source directory of sessions.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SourceConfig {
    /// Short label, unique in the project; also the staging directory name.
    pub name: String,
    /// Absolute directory of transcripts.
    pub path: PathBuf,
    /// Preset identifier (`pi`, `claude-code`).
    pub format: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Keep tool output text (ranked below conversation). Off by default.
    #[serde(default)]
    pub include_tool_output: bool,
    /// Found by discovery rather than named by the user.
    #[serde(default)]
    pub discovered: bool,
}

impl SourceConfig {
    pub fn new(name: &str, path: PathBuf, format: &str) -> SourceConfig {
        SourceConfig {
            name: name.to_owned(),
            path,
            format: format.to_owned(),
            enabled: true,
            include_tool_output: false,
            discovered: false,
        }
    }
}

/// The approval record of a project.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ProjectConfig {
    /// Canonical project root; records whose working directory is not inside it are left out.
    pub root: PathBuf,
    /// Creation time, unix milliseconds.
    pub created: u64,
    /// Hard budget for the project's cache directory; 0 = unlimited.
    #[serde(default)]
    pub budget_bytes: u64,
    /// Events older than this (epoch ms) are not indexed; 0 = no cutoff.
    #[serde(default)]
    pub cutoff_ms: i64,
    /// Approved sources.
    #[serde(default)]
    pub sources: Vec<SourceConfig>,
    /// Sources the user removed; never re-added without a new approval.
    #[serde(default)]
    pub excluded_sources: Vec<PathBuf>,
}

/// Bookkeeping for one source file: how far it has been normalized and where its staging ends.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct FileState {
    /// Source size at the last pass.
    pub size: u64,
    pub mtime_ns: u64,
    /// Whether `mtime_ns` was fine-grained and not racy when observed.
    pub mtime_trusted: bool,
    /// Source bytes through the last complete line that was normalized.
    pub consumed_bytes: u64,
    /// Physical source lines consumed.
    pub consumed_lines: u64,
    /// BLAKE3 of the last 64 KiB of the consumed prefix (truncation/rewrite detection).
    pub tail_digest: String,
    /// Bytes of the staging file that correspond to `consumed_bytes`.
    pub staging_bytes: u64,
    /// Staging lines written.
    pub staging_lines: u64,
    /// Cumulative counters over the consumed prefix.
    pub counts: Counts,
    /// Blocks dropped inside recognized lines (thinking, images, tool payloads).
    #[serde(default)]
    pub blocks: Blocks,
    /// Events dropped because their working directory is outside the project.
    pub out_of_scope: u64,
    /// Events dropped because the record has no usable working directory.
    #[serde(default)]
    pub unknown_project: u64,
    /// Events dropped because they predate the cutoff.
    pub before_cutoff: u64,
    /// Session header facts when the format records them on a header line (pi).
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub session_cwd: Option<String>,
}

impl FileState {
    /// Bytes after the last complete line: a partially written record still being appended.
    pub fn pending_bytes(&self) -> u64 {
        self.size.saturating_sub(self.consumed_bytes)
    }

    /// A stat identical to the one we saw, with a trustworthy timestamp: nothing to do.
    pub fn unchanged(&self, size: u64, mtime_ns: u64, trusted: bool) -> bool {
        self.size == size && self.mtime_ns == mtime_ns && self.mtime_trusted && trusted
    }
}

/// Summary of the last successful refresh.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RefreshRecord {
    pub at_ms: i64,
    pub update_id: u64,
    pub files_changed: u64,
    pub bytes_read: u64,
    pub duration_ms: u64,
}

/// Persisted state of a project's cache directory.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct State {
    /// Collection UUID, hex.
    #[serde(default)]
    pub collection: Option<String>,
    /// Keyed by `<source name>/<relative path>`.
    #[serde(default)]
    pub files: BTreeMap<String, FileState>,
    #[serde(default)]
    pub last_refresh: Option<RefreshRecord>,
    /// The staging tree is ahead of the index (a pass was interrupted before the engine
    /// update); the next refresh runs the update even when nothing else changed.
    #[serde(default)]
    pub engine_dirty: bool,
    /// When the sources were last checked, successful or not.
    #[serde(default)]
    pub last_check_ms: i64,
}

impl State {
    pub fn files_of<'a>(
        &'a self,
        source: &str,
    ) -> impl Iterator<Item = (&'a String, &'a FileState)> + 'a {
        let prefix = format!("{source}/");
        self.files
            .iter()
            .filter(move |(k, _)| k.starts_with(&prefix))
    }
}

/// What forgetting a project deleted, and what it could not.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ForgetReport {
    pub root: PathBuf,
    pub config_removed: bool,
    pub cache_removed: bool,
    /// Bytes that could not be removed yet (open files); they are removed by the next `forget`.
    pub pending_bytes: u64,
}

/// An approved project, opened.
#[derive(Debug, Clone)]
pub struct Project {
    pub key: String,
    pub config: ProjectConfig,
    /// `$XDG_CACHE_HOME/jld/projects/<key>`
    pub dir: PathBuf,
    pub config_path: PathBuf,
}

impl Project {
    /// Stable key of a canonical root: 16 hex characters.
    pub fn key_for(root: &Path) -> String {
        blake3::hash(root.to_string_lossy().as_bytes()).to_hex()[..16].to_owned()
    }

    pub fn config_path_for(locs: &Locations, key: &str) -> PathBuf {
        locs.projects_config_dir().join(format!("{key}.toml"))
    }

    /// Open an approved project by key.
    pub fn open(locs: &Locations, key: &str) -> Result<Project> {
        let config_path = Self::config_path_for(locs, key);
        let text = std::fs::read_to_string(&config_path)
            .map_err(|_| RecallError::unavailable(format!("project {key} is not approved")))?;
        let config: ProjectConfig = toml::from_str(&text)
            .map_err(|e| RecallError::io(format!("{}: {e}", config_path.display())))?;
        Ok(Project {
            key: key.to_owned(),
            config,
            dir: locs.projects_cache_dir().join(key),
            config_path,
        })
    }

    /// Open the approved project whose root is `root`, if it exists.
    pub fn open_root(locs: &Locations, root: &Path) -> Result<Option<Project>> {
        let canonical = canonical_root(root)?;
        let key = Self::key_for(&canonical);
        if Self::config_path_for(locs, &key).exists() {
            Ok(Some(Self::open(locs, &key)?))
        } else {
            Ok(None)
        }
    }

    /// Approve a project: validate and persist its configuration and create its directories.
    pub fn create(locs: &Locations, config: ProjectConfig) -> Result<Project> {
        let root = canonical_root(&config.root)?;
        let mut names = std::collections::HashSet::new();
        for s in &config.sources {
            validate_source_name(&s.name)?;
            if !names.insert(s.name.clone()) {
                return Err(RecallError::usage(format!(
                    "duplicate source name {:?}",
                    s.name
                )));
            }
            if jld_sessions::normalizer(&s.format, "s", "p", "f", false).is_err() {
                return Err(RecallError::usage(format!(
                    "source {:?}: unknown format {:?}",
                    s.name, s.format
                )));
            }
        }
        let key = Self::key_for(&root);
        let config = ProjectConfig { root, ..config };
        let project = Project {
            key: key.clone(),
            config,
            dir: locs.projects_cache_dir().join(&key),
            config_path: Self::config_path_for(locs, &key),
        };
        create_private_dir_all(&locs.projects_config_dir())?;
        create_private_dir_all(&locs.projects_cache_dir())?;
        project.save()?;
        Ok(project)
    }

    /// Write the configuration atomically.
    pub fn save(&self) -> Result<()> {
        let text = toml::to_string_pretty(&self.config)
            .map_err(|e| RecallError::io(format!("cannot serialize project: {e}")))?;
        write_atomic(&self.config_path, text.as_bytes())?;
        Ok(())
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.dir.join("staging")
    }

    pub fn state_path(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    /// Display name: the root's last component.
    pub fn name(&self) -> String {
        self.config
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.config.root.to_string_lossy().into_owned())
    }

    pub fn source(&self, name: &str) -> Option<&SourceConfig> {
        self.config.sources.iter().find(|s| s.name == name)
    }

    pub fn source_mut(&mut self, name: &str) -> Option<&mut SourceConfig> {
        self.config.sources.iter_mut().find(|s| s.name == name)
    }

    /// Every approved source, enabled or not.
    pub fn sources(&self) -> &[SourceConfig] {
        &self.config.sources
    }

    /// Load the cache state; an empty state when the project has never been refreshed.
    pub fn load_state(&self) -> Result<State> {
        match std::fs::read(self.state_path()) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(RecallError::io(format!(
                "{}: {e}",
                self.state_path().display()
            ))),
        }
    }

    /// Persist the cache state atomically.
    pub fn save_state(&self, state: &State) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(state)?;
        write_atomic(&self.state_path(), &bytes)?;
        Ok(())
    }

    /// The project's collection, creating an empty one on first use.
    pub fn ensure_collection(&self, state: &mut State) -> Result<Collection> {
        if let Some(hex) = &state.collection
            && let Ok(uuid) = jld_engine::uuid_from_hex(hex)
            && let Ok(coll) = Collection::open(&self.dir, uuid)
        {
            return Ok(coll);
        }
        let uuid = *Uuid::new_v4().as_bytes();
        create_private_dir_all(&self.dir)?;
        let coll = Collection::create(&self.dir, uuid, &session_schema())?;
        state.collection = Some(jld_engine::uuid_hex(&uuid));
        self.save_state(state)?;
        Ok(coll)
    }

    /// Open the project's collection without creating one.
    pub fn open_collection(&self, state: &State) -> Result<Option<Collection>> {
        let Some(hex) = &state.collection else {
            return Ok(None);
        };
        let uuid = jld_engine::uuid_from_hex(hex)?;
        Ok(Some(Collection::open(&self.dir, uuid)?))
    }

    /// Every approved project.
    pub fn list(locs: &Locations) -> Result<Vec<Project>> {
        let dir = locs.projects_config_dir();
        let mut out = Vec::new();
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => return Ok(out),
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("toml") {
                continue;
            }
            if let Some(key) = p.file_stem().and_then(|s| s.to_str())
                && let Ok(project) = Self::open(locs, key)
            {
                out.push(project);
            }
        }
        out.sort_by(|a, b| a.config.root.cmp(&b.config.root));
        Ok(out)
    }

    /// Bytes used by the project's cache directory: staging copies and the index.
    pub fn disk_usage(&self) -> disk::Usage {
        let staging = disk::dir_size(&self.staging_dir());
        let index = disk::dir_size(&self.dir) - staging;
        disk::Usage {
            staging_bytes: staging,
            index_bytes: index,
        }
    }

    /// Forget the project: revoke approval and delete every managed copy. Source files are
    /// never touched. Files that cannot be deleted yet are reported as pending.
    pub fn forget(&self) -> Result<ForgetReport> {
        let mut report = ForgetReport {
            root: self.config.root.clone(),
            config_removed: false,
            cache_removed: false,
            pending_bytes: 0,
        };
        match std::fs::remove_file(&self.config_path) {
            Ok(()) => report.config_removed = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => report.config_removed = true,
            Err(e) => {
                return Err(RecallError::io(format!(
                    "{}: {e}",
                    self.config_path.display()
                )));
            }
        }
        match std::fs::remove_dir_all(&self.dir) {
            Ok(()) => report.cache_removed = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => report.cache_removed = true,
            Err(e) => {
                report.pending_bytes = disk::dir_size(&self.dir);
                return Err(RecallError::io(format!(
                    "approval revoked, but {} could not be removed yet ({e}); {} still to free",
                    self.dir.display(),
                    disk::human_bytes(report.pending_bytes)
                )));
            }
        }
        Ok(report)
    }
}
