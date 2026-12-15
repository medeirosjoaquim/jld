//! One freshness pass over a project's approved sources.
//!
//! ```text
//! discover (paths) ─▶ for each enabled source: list files ─▶ plan + stage each change
//!      ─▶ budget check (rollback everything if it would be crossed)
//!      ─▶ commit staged files, delete staging of vanished sources
//!      ─▶ engine update of the staging tree ─▶ bookkeeping, coverage, report
//! ```
//!
//! Nothing becomes visible before the budget check passes: `Full` passes sit in `.tmp`
//! files and vanished files are only unlinked at commit time. The engine update itself is
//! atomic; a crash before it leaves the `engine_dirty` flag set so the next refresh runs it.

use std::path::{Path, PathBuf};
use std::time::Instant;

use jld_engine::{Collection, UpdateOptions};
use jld_sessions::{Blocks, Counts};

use crate::discover;
use crate::disk::{self, Usage};
use crate::stage::{self, Plan, StageOptions, Staged};
use crate::store::{FileState, Project, SourceConfig, State};
use crate::{CandidateSummary, Progress, RecallError, Result, now_ms};

/// Extra bytes the index and payload are expected to need per staging byte (payload
/// compresses to about half; the inverted index with positions costs about the same again).
pub const INDEX_GROWTH_FACTOR_NUM: u64 = 5;
pub const INDEX_GROWTH_FACTOR_DEN: u64 = 4;

#[derive(Debug, Clone, Copy, Default)]
pub struct RefreshOptions {
    /// Re-normalize every file from byte 0 (`--verify`-like), ignoring stat and digests.
    pub force_full: bool,
}

/// State of a source after a refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceStatus {
    Ok,
    /// The directory cannot be read.
    Unavailable,
    Disabled,
    /// Readable but holding no session files.
    Empty,
    /// Every file that used to have visible events is no longer understood.
    Incompatible,
}

/// Lines that produced no event, by reason.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Excluded {
    pub hidden: u64,
    pub image: u64,
    pub attachment: u64,
    pub tool_payload: u64,
    pub bookkeeping: u64,
    pub sidechain: u64,
    pub system: u64,
}

impl Excluded {
    fn from_counts(c: &Counts) -> Excluded {
        Excluded {
            hidden: c.excluded_hidden,
            image: c.excluded_image,
            attachment: c.excluded_attachment,
            tool_payload: c.excluded_tool_payload,
            bookkeeping: c.excluded_bookkeeping,
            sidechain: c.excluded_sidechain,
            system: c.excluded_system,
        }
    }

    pub fn total(&self) -> u64 {
        self.hidden
            + self.image
            + self.attachment
            + self.tool_payload
            + self.bookkeeping
            + self.sidechain
            + self.system
    }
}

/// What a source holds after the pass, cumulative over its files.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SourceCoverage {
    pub name: String,
    pub format: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub status: SourceStatus,
    /// Source files tracked.
    pub files: u64,
    /// Source lines that produced at least one visible event.
    pub recognized: u64,
    /// Events written to staging.
    pub events: u64,
    pub excluded: Excluded,
    /// Blocks dropped inside recognized lines.
    pub excluded_blocks: Blocks,
    pub malformed: u64,
    pub unrecognized: u64,
    /// Events of other projects found in the same files (sessions of other projects
    /// live next to each other in pi's layout).
    pub out_of_scope: u64,
    /// Events whose record carries no usable working directory.
    pub unknown_project: u64,
    pub before_cutoff: u64,
    /// Files whose last line is still being written.
    pub pending_tails: u64,
    pub pending_bytes: u64,
    /// Files the preset no longer understands; their previous staging is kept.
    pub incompatible_files: Vec<String>,
    pub skipped_symlinks: u64,
    pub staging_bytes: u64,
    /// Filters this source cannot support (empty for the bundled presets).
    pub unsupported_filters: Vec<String>,
}

/// Summary of one refresh.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RefreshReport {
    pub at_ms: i64,
    pub update_id: Option<u64>,
    /// Whether anything in the staging tree changed.
    pub changed: bool,
    pub files_changed: u64,
    pub bytes_read: u64,
    pub duration_ms: u64,
    pub coverage: Vec<SourceCoverage>,
    /// Sources found in known locations that the user has not approved.
    pub unapproved: Vec<CandidateSummary>,
    pub usage: Usage,
    /// True when the engine still owes an update (a previous pass was interrupted).
    pub index_dirty: bool,
}

/// Sum of a file list's counters.
fn sum_files<'a>(
    files: impl Iterator<Item = &'a FileState>,
) -> (Counts, Blocks, u64, u64, u64, u64, u64, u64) {
    let mut counts = Counts::default();
    let mut blocks = Blocks::default();
    let (
        mut out_of_scope,
        mut unknown,
        mut cutoff,
        mut pending,
        mut pending_bytes,
        mut staging_bytes,
    ) = (0, 0, 0, 0, 0, 0);
    for f in files {
        counts.merge(&f.counts);
        blocks.hidden += f.blocks.hidden;
        blocks.image += f.blocks.image;
        blocks.attachment += f.blocks.attachment;
        blocks.tool_payload += f.blocks.tool_payload;
        out_of_scope += f.out_of_scope;
        unknown += f.unknown_project;
        cutoff += f.before_cutoff;
        if f.pending_bytes() > 0 {
            pending += 1;
            pending_bytes += f.pending_bytes();
        }
        staging_bytes += f.staging_bytes;
    }
    (
        counts,
        blocks,
        out_of_scope,
        unknown,
        cutoff,
        pending,
        pending_bytes,
        staging_bytes,
    )
}

/// Coverage of one source from the bookkeeping, without touching the sources.
pub fn coverage_of_state(
    source: &SourceConfig,
    state: &State,
    status: SourceStatus,
    skipped_symlinks: u64,
    incompatible: Vec<String>,
) -> SourceCoverage {
    let (counts, blocks, out_of_scope, unknown, cutoff, pending, pending_bytes, staging_bytes) =
        sum_files(state.files_of(&source.name).map(|(_, f)| f));
    let files = state.files_of(&source.name).count() as u64;
    let status = if status == SourceStatus::Ok && !incompatible.is_empty() {
        SourceStatus::Incompatible
    } else if status == SourceStatus::Ok && files == 0 {
        SourceStatus::Empty
    } else {
        status
    };
    SourceCoverage {
        name: source.name.clone(),
        format: source.format.clone(),
        path: source.path.clone(),
        enabled: source.enabled,
        status,
        files,
        recognized: counts.recognized,
        events: counts.events - out_of_scope - unknown - cutoff,
        excluded: Excluded::from_counts(&counts),
        excluded_blocks: blocks,
        malformed: counts.malformed,
        unrecognized: counts.unrecognized,
        out_of_scope,
        unknown_project: unknown,
        before_cutoff: cutoff,
        pending_tails: pending,
        pending_bytes,
        incompatible_files: incompatible,
        skipped_symlinks,
        staging_bytes,
        unsupported_filters: Vec::new(),
    }
}

/// Remove `.tmp` files a crashed `Full` pass left behind.
fn cleanup_tmps(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let Ok(ty) = e.file_type() else { continue };
        let p = e.path();
        if ty.is_dir() {
            cleanup_tmps(&p);
        } else if p.extension().and_then(|s| s.to_str()) == Some("tmp") {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Projected cache size after adding `delta` staging bytes.
fn projected(usage: &Usage, delta: i64) -> u64 {
    if delta <= 0 {
        return usage.total().saturating_sub((-delta) as u64);
    }
    let growth = delta as u64;
    usage.total() + growth + growth * INDEX_GROWTH_FACTOR_NUM / INDEX_GROWTH_FACTOR_DEN
}

/// Sources found in known locations that are neither approved nor explicitly excluded.
pub fn unapproved_sources(project: &Project) -> Vec<CandidateSummary> {
    let approved: Vec<PathBuf> = project
        .sources()
        .iter()
        .map(|s| s.path.clone())
        .chain(project.config.excluded_sources.iter().cloned())
        .collect();
    discover::discover(&project.config.root)
        .into_iter()
        .filter(|c| !approved.iter().any(|p| p == &c.path))
        .map(|c| c.summary())
        .collect()
}

/// Bring the project's index up to date with its sources.
pub fn refresh(
    project: &Project,
    state: &mut State,
    opts: &RefreshOptions,
    progress: &dyn Progress,
) -> Result<RefreshReport> {
    let start = Instant::now();
    let at = now_ms();
    let staging_dir = project.staging_dir();
    let root = project.config.root.to_string_lossy();
    let stage_opts = StageOptions {
        root: root.to_string(),
        cutoff_ms: project.config.cutoff_ms,
        ..StageOptions::default()
    };
    let budget = project.config.budget_bytes;
    let usage_before = project.disk_usage();
    let unapproved = unapproved_sources(project);
    if opts.force_full {
        progress.phase("re-reading every approved session file");
    }
    cleanup_tmps(&staging_dir);

    let mut staged: Vec<Staged> = Vec::new();
    let mut removed: Vec<(String, PathBuf)> = Vec::new();
    let mut coverage: Vec<SourceCoverage> = Vec::new();
    let mut delta: i64 = 0;
    let (mut files_changed, mut bytes_read) = (0u64, 0u64);

    let sources: Vec<SourceConfig> = project.sources().to_vec();
    for source in &sources {
        if !source.enabled {
            coverage.push(coverage_of_state(
                source,
                state,
                SourceStatus::Disabled,
                0,
                Vec::new(),
            ));
            continue;
        }
        let listing = match discover::list_files(&source.path) {
            Ok(l) => l,
            Err(e) => {
                rollback_all(&staged);
                return Err(RecallError::io(format!(
                    "source {:?} is unavailable: {}",
                    source.name, e.message
                ))
                .with_stale());
            }
        };
        let mut seen = std::collections::HashSet::new();
        let mut incompatible = Vec::new();
        for path in &listing.files {
            let rel = match path.strip_prefix(&source.path) {
                Ok(r) => r.to_string_lossy().replace('\\', "/"),
                Err(_) => continue,
            };
            let key = format!("{}/{}", source.name, rel);
            seen.insert(key.clone());
            let prev = state.files.get(&key);
            let plan = if opts.force_full {
                Plan::Full
            } else {
                stage::plan(path, prev)?
            };
            if plan == Plan::Unchanged {
                continue;
            }
            let staging = staging_dir.join(&source.name).join(&rel);
            let s = stage::stage(path, &rel, prev, plan, &staging, source, &key, &stage_opts)?;
            bytes_read += s.bytes_read;
            if s.incompatible {
                incompatible.push(key.clone());
                staged.push(s);
                continue;
            }
            if !s.changed() {
                // Only the stat moved: remember it without touching the staging tree.
                if let Some(prev) = state.files.get_mut(&key) {
                    prev.size = s.after.size;
                    prev.mtime_ns = s.after.mtime_ns;
                    prev.mtime_trusted = s.after.mtime_trusted;
                }
                continue;
            }
            delta += s.delta_bytes();
            if budget > 0 && projected(&usage_before, delta) > budget {
                rollback_all(&staged);
                rollback_all(std::slice::from_ref(&s));
                return Err(RecallError::io(format!(
                    "disk budget of {} would be exceeded ({} used, ≈{} projected); nothing was changed",
                    disk::human_bytes(budget),
                    disk::human_bytes(usage_before.total()),
                    disk::human_bytes(projected(&usage_before, delta))
                )));
            }
            files_changed += 1;
            progress.phase(&format!(
                "normalized {key} ({})",
                crate::disk::human_bytes(s.bytes_read)
            ));
            staged.push(s);
        }
        for (key, _) in state.files_of(&source.name) {
            if !seen.contains(key) {
                let rel = key[source.name.len() + 1..].to_owned();
                removed.push((key.clone(), staging_dir.join(&source.name).join(rel)));
            }
        }
        coverage.push(coverage_of_state(
            source,
            state,
            SourceStatus::Ok,
            listing.skipped_symlinks,
            incompatible,
        ));
    }

    // Commit: make every change visible, then let the engine index it.
    let any_removed = !removed.is_empty();
    for s in &staged {
        if !s.incompatible {
            stage::commit(s)?;
        }
    }
    for s in &staged {
        if !s.incompatible {
            state.files.insert(s.key.clone(), s.after.clone());
        }
    }
    for (key, path) in &removed {
        let _ = std::fs::remove_file(path);
        state.files.remove(key);
    }
    let changed = files_changed > 0 || any_removed;
    if changed {
        state.engine_dirty = true;
    }

    let mut update_id = state.last_refresh.as_ref().map(|r| r.update_id);
    let need_update = changed || state.engine_dirty || state.collection.is_none();
    if need_update {
        progress.phase("indexing");
        let coll = project.ensure_collection(state)?;
        let report = coll.update(&staging_dir, &UpdateOptions::default())?;
        update_id = Some(report.update_id);
        state.engine_dirty = false;
    }
    // The record always describes the latest check, whether or not anything changed.
    state.last_refresh = Some(crate::store::RefreshRecord {
        at_ms: at,
        update_id: update_id.unwrap_or(0),
        files_changed,
        bytes_read,
        duration_ms: start.elapsed().as_millis() as u64,
    });
    state.last_check_ms = at;
    project.save_state(state)?;

    // Coverage reflects the state after the pass. `Disabled` and `Incompatible` are only
    // known from the pass itself; `Ok` and `Empty` are derived from the bookkeeping.
    for c in &mut coverage {
        let status = match c.status {
            SourceStatus::Disabled => SourceStatus::Disabled,
            SourceStatus::Incompatible => SourceStatus::Incompatible,
            _ => SourceStatus::Ok,
        };
        let skipped = c.skipped_symlinks;
        let incompatible = std::mem::take(&mut c.incompatible_files);
        let name = c.name.clone();
        if let Some(source) = project.source(&name) {
            *c = coverage_of_state(source, state, status, skipped, incompatible);
        }
    }

    Ok(RefreshReport {
        at_ms: at,
        update_id,
        changed,
        files_changed,
        bytes_read,
        duration_ms: start.elapsed().as_millis() as u64,
        coverage,
        unapproved,
        usage: project.disk_usage(),
        index_dirty: state.engine_dirty,
    })
}

fn rollback_all(staged: &[Staged]) {
    for s in staged.iter().rev() {
        if !s.incompatible {
            let _ = stage::rollback(s);
        }
    }
}

/// Open the project's collection for reading.
pub fn open_collection(project: &Project, state: &mut State) -> Result<Collection> {
    project.ensure_collection(state)
}

/// Size estimate for a source from a bounded sample of its content. Read only after the
/// user approved inspecting the source.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Estimate {
    pub source: String,
    pub source_bytes: u64,
    pub sampled_files: u64,
    pub sampled_bytes: u64,
    /// Staging bytes per source byte in the sample (0 when nothing could be sampled).
    pub ratio: f64,
    pub estimated_bytes: u64,
    pub low: u64,
    pub high: u64,
}

/// Estimate what a source will occupy, with an explicit uncertainty range. The sample is
/// the first 128 KiB of up to four files; the range is half to double the estimate because
/// tool-heavy sessions normalize far smaller than conversation-heavy ones.
pub fn estimate(project: &Project, source: &SourceConfig) -> Result<Estimate> {
    use std::io::Read;
    let listing = discover::list_files(&source.path)?;
    let root = project.config.root.to_string_lossy();
    let step = (listing.files.len() / 4).max(1);
    let (mut sampled_files, mut sampled_bytes, mut staged_bytes) = (0u64, 0u64, 0u64);
    for path in listing.files.iter().step_by(step).take(4) {
        let mut f = std::fs::File::open(path)?;
        let mut buf = vec![0u8; 128 * 1024];
        let n = f.read(&mut buf)?;
        let cut = match buf[..n].iter().rposition(|b| *b == b'\n') {
            Some(i) => i + 1,
            None => continue,
        };
        let data = &buf[..cut];
        if data.is_empty() {
            continue;
        }
        let rel = path
            .strip_prefix(&source.path)
            .map_err(|_| RecallError::io("bad path"))?;
        let fallback = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut normalizer = jld_sessions::normalizer(
            &source.format,
            &source.name,
            &rel.to_string_lossy(),
            &fallback,
            source.include_tool_output,
        )?;
        let mut lines = 0;
        for (i, line) in data.split(|b| *b == b'\n').enumerate() {
            if line.is_empty() {
                continue;
            }
            if let jld_sessions::LineOutcome::Events(events) = normalizer.feed(i as u64 + 1, line) {
                for ev in events {
                    let inside = ev
                        .project
                        .as_deref()
                        .is_some_and(|p| jld_sessions::is_within(&root, p));
                    if inside {
                        staged_bytes +=
                            serde_json::to_vec(&ev).map_err(RecallError::from)?.len() as u64 + 1;
                        lines += 1;
                    }
                }
            }
        }
        let _ = lines;
        sampled_files += 1;
        sampled_bytes += cut as u64;
    }
    let ratio = if sampled_bytes > 0 {
        staged_bytes as f64 / sampled_bytes as f64
    } else {
        0.5
    };
    let estimated = (listing.bytes as f64 * ratio) as u64;
    Ok(Estimate {
        source: source.name.clone(),
        source_bytes: listing.bytes,
        sampled_files,
        sampled_bytes,
        ratio,
        estimated_bytes: estimated * (INDEX_GROWTH_FACTOR_NUM + INDEX_GROWTH_FACTOR_DEN)
            / INDEX_GROWTH_FACTOR_DEN,
        low: estimated / 2,
        high: estimated * 2 * (INDEX_GROWTH_FACTOR_NUM + INDEX_GROWTH_FACTOR_DEN)
            / INDEX_GROWTH_FACTOR_DEN,
    })
}

/// Coverage of every approved source from the bookkeeping alone (`--last-snapshot`).
pub fn coverage_of_project(project: &Project, state: &State) -> Vec<SourceCoverage> {
    project
        .sources()
        .iter()
        .map(|source| {
            let status = if !source.enabled {
                SourceStatus::Disabled
            } else if state.files_of(&source.name).next().is_none() {
                SourceStatus::Empty
            } else {
                SourceStatus::Ok
            };
            coverage_of_state(source, state, status, 0, Vec::new())
        })
        .collect()
}
