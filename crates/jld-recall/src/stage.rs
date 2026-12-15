//! Crash-safe normalization of source files into staging.
//!
//! One source file maps to one staging file, `staging/<source>/<relative path>`, holding
//! one compact JSON event per line in source order. Bringing a staging file up to date
//! follows one of three plans, decided from stat and a digest alone:
//!
//! | Plan | When | Work |
//! | --- | --- | --- |
//! | [`Plan::Unchanged`] | size, mtime and trust flag identical to the last pass | none |
//! | [`Plan::Append`] | the file grew and the last 64 KiB of the normalized prefix still hash to the recorded digest | normalize only the new bytes; the preset is warmed on the previous 256 KiB so cross-line state (tool names, session header) is rebuilt |
//! | [`Plan::Full`] | anything else: new, rewritten, truncated, rotated | normalize from byte 0 into a `.tmp` file |
//!
//! Every line is normalized by the format preset; events are then dropped when their
//! working directory is outside the project or their time predates the cutoff. Only what
//! survives is written, so an excluded field is absent from the staging copy, the index and
//! the payload by construction.
//!
//! Crash safety: appends are fsynced before the caller records the new size; a `Full` pass
//! is staged to `.tmp` and renamed only at commit time. After a crash the next pass
//! truncates an append back to the recorded size and deletes stray `.tmp` files, so the
//! staging tree never holds bytes the bookkeeping does not account for.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use jld_engine::framing::LineFramer;
use jld_engine::writer::stat_file;
use jld_sessions::{Blocks, Counts, Event, LineOutcome, Normalizer, is_within};

use crate::store::{FileState, SourceConfig};
use crate::{RecallError, Result};

/// Bytes of the normalized prefix hashed to detect truncation and rewrites.
pub const TAIL_DIGEST_BYTES: u64 = 64 * 1024;
/// Bytes before an append boundary replayed through the preset to rebuild its state.
pub const WARMUP_BYTES: u64 = 256 * 1024;

/// How a staging file is brought up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Plan {
    Unchanged,
    Append,
    Full,
}

/// What happened to a record's events after normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    In,
    OtherProject,
    UnknownProject,
    BeforeCutoff,
}

/// Scope and time policy applied to every event.
#[derive(Debug, Clone)]
pub struct StageOptions {
    /// Cleaned canonical project root.
    pub root: String,
    /// Events older than this (epoch ms) are dropped; 0 disables.
    pub cutoff_ms: i64,
    /// Lines longer than this are drained and counted as malformed.
    pub max_line_bytes: usize,
}

impl Default for StageOptions {
    fn default() -> StageOptions {
        StageOptions {
            root: String::new(),
            cutoff_ms: 0,
            max_line_bytes: jld_core::DEFAULT_MAX_LINE_BYTES,
        }
    }
}

/// The result of normalizing one source file.
#[derive(Debug, Clone)]
pub struct Staged {
    /// `<source>/<relative path>`.
    pub key: String,
    pub plan: Plan,
    /// Final staging path.
    pub staging: PathBuf,
    /// `Full` passes write here until [`commit`].
    pub tmp: Option<PathBuf>,
    /// Bookkeeping before the pass.
    pub before: Option<FileState>,
    /// Bookkeeping after the pass (equal to `before` when nothing was consumed).
    pub after: FileState,
    /// Source bytes read.
    pub bytes_read: u64,
    /// The preset stopped understanding the file: nothing visible was recognized although
    /// the previous pass recognized events. The previous staging is kept untouched.
    pub incompatible: bool,
}

impl Staged {
    /// Staging bytes this pass adds (negative when a file shrank).
    pub fn delta_bytes(&self) -> i64 {
        let before = self.before.as_ref().map_or(0, |b| b.staging_bytes);
        self.after.staging_bytes as i64 - before as i64
    }

    /// Whether the staging tree changed.
    pub fn changed(&self) -> bool {
        match self.plan {
            Plan::Unchanged => false,
            Plan::Append => self
                .before
                .as_ref()
                .is_none_or(|b| b.consumed_bytes != self.after.consumed_bytes),
            Plan::Full => true,
        }
    }
}

/// Decide how to bring `src` up to date. Symlinks are refused.
pub fn plan(src: &Path, prev: Option<&FileState>) -> Result<Plan> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return Err(RecallError::usage(format!(
            "{} is a symlink; symlinks are never read",
            src.display()
        )));
    }
    let st = stat_file(src)?;
    let Some(prev) = prev else {
        return Ok(Plan::Full);
    };
    if prev.unchanged(st.size, st.mtime_ns, st.trusted) {
        return Ok(Plan::Unchanged);
    }
    if st.size >= prev.consumed_bytes && tail_matches(src, prev)? {
        return Ok(Plan::Append);
    }
    Ok(Plan::Full)
}

/// Whether the last [`TAIL_DIGEST_BYTES`] of the normalized prefix still match.
fn tail_matches(src: &Path, prev: &FileState) -> Result<bool> {
    if prev.consumed_bytes == 0 {
        return Ok(true);
    }
    let mut file = File::open(src)?;
    let start = prev.consumed_bytes.saturating_sub(TAIL_DIGEST_BYTES);
    let digest = hash_range(&mut file, start, prev.consumed_bytes)?;
    Ok(digest == prev.tail_digest)
}

/// BLAKE3 of `[start, end)` of a file.
fn hash_range(file: &mut File, start: u64, end: u64) -> Result<String> {
    file.seek(SeekFrom::Start(start))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 64 << 10];
    let mut remaining = end.saturating_sub(start);
    while remaining > 0 {
        let want = (buf.len() as u64).min(remaining) as usize;
        let mut filled = 0;
        while filled < want {
            let n = file.read(&mut buf[filled..want])?;
            if n == 0 {
                return Err(RecallError::io("file shrank while it was being read"));
            }
            filled += n;
        }
        hasher.update(&buf[..want]);
        remaining -= want as u64;
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Replay the bytes before an append boundary through the preset, without counting.
fn warmup(file: &mut File, normalizer: &mut dyn Normalizer, consumed: u64) -> Result<()> {
    let start = consumed.saturating_sub(WARMUP_BYTES);
    let len = (consumed - start) as usize;
    file.seek(SeekFrom::Start(start))?;
    let mut data = vec![0u8; len];
    file.read_exact(&mut data)?;
    let mut first = start > 0;
    for line in data.split(|b| *b == b'\n') {
        if std::mem::take(&mut first) || line.is_empty() {
            continue;
        }
        let _ = normalizer.feed(0, line);
    }
    Ok(())
}

fn classify(opts: &StageOptions, ev: &Event) -> Kept {
    match ev.project.as_deref() {
        Some(p) if is_within(&opts.root, p) => {}
        Some(_) => return Kept::OtherProject,
        None => return Kept::UnknownProject,
    }
    if opts.cutoff_ms > 0 && ev.time_ms.is_some_and(|t| t < opts.cutoff_ms) {
        return Kept::BeforeCutoff;
    }
    Kept::In
}

/// Normalize one source file into its staging file according to `plan`. `rel` is the file's
/// path relative to its source directory; every event carries it.
#[allow(clippy::too_many_arguments)]
pub fn stage(
    src: &Path,
    rel: &str,
    prev: Option<&FileState>,
    plan: Plan,
    staging: &Path,
    source: &SourceConfig,
    key: &str,
    opts: &StageOptions,
) -> Result<Staged> {
    let st = stat_file(src)?;
    let fallback_session = src
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".to_owned());
    let mut normalizer = jld_sessions::normalizer(
        &source.format,
        &source.name,
        rel,
        &fallback_session,
        source.include_tool_output,
    )?;

    let mut file = File::open(src)?;
    let mut warm_read = 0;
    let (start_offset, start_line, mut out, start_staging_bytes, tmp) = match plan {
        Plan::Append => {
            let p = prev.expect("Append needs previous bookkeeping");
            if p.staging_bytes > 0 && !staging.exists() {
                // The staging copy vanished under us: rebuild it from the source.
                return stage(src, rel, prev, Plan::Full, staging, source, key, opts);
            }
            warm_read = p.consumed_bytes - p.consumed_bytes.saturating_sub(WARMUP_BYTES);
            warmup(&mut file, normalizer.as_mut(), p.consumed_bytes)?;
            normalizer.reset_excluded_blocks();
            if let Some(parent) = staging.parent() {
                crate::create_private_dir_all(parent)?;
            }
            let f = OpenOptions::new().create(true).append(true).open(staging)?;
            // Undo any bytes a crash left beyond what the bookkeeping accounts for.
            if f.metadata()?.len() != p.staging_bytes {
                let w = OpenOptions::new().write(true).open(staging)?;
                w.set_len(p.staging_bytes)?;
            }
            (
                p.consumed_bytes,
                p.consumed_lines,
                Box::new(f),
                p.staging_bytes,
                None,
            )
        }
        Plan::Full => {
            let tmp = staging.with_extension("jsonl.tmp");
            if let Some(parent) = tmp.parent() {
                crate::create_private_dir_all(parent)?;
            }
            let f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp)?;
            (0, 0, Box::new(f), 0, Some(tmp))
        }
        Plan::Unchanged => unreachable!("Unchanged files are not staged"),
    };

    // An append continues the previous counters; a full pass starts from zero.
    let mut counts = prev.map_or_else(Counts::default, |p| p.counts);
    let mut out_of_scope = prev.map_or(0, |p| p.out_of_scope);
    let mut unknown_project = prev.map_or(0, |p| p.unknown_project);
    let mut before_cutoff = prev.map_or(0, |p| p.before_cutoff);
    let mut staging_lines = prev.map_or(0, |p| p.staging_lines);
    let mut blocks = prev.map(|p| p.blocks).unwrap_or_default();
    if plan == Plan::Full {
        counts = Counts::default();
        out_of_scope = 0;
        unknown_project = 0;
        before_cutoff = 0;
        staging_lines = 0;
        blocks = Blocks::default();
    }
    let mut consumed_bytes = start_offset;
    let mut consumed_lines = start_line;
    let mut buf: Vec<u8> = Vec::with_capacity(64 << 10);

    let mut framer = LineFramer::new_at(
        &mut file,
        st.size.saturating_sub(start_offset),
        opts.max_line_bytes,
        start_offset,
        start_line,
    );
    while let Some(line) = framer.next_line()? {
        if !line.has_lf {
            break; // a record still being written: a pending tail, picked up next time
        }
        let outcome = if line.oversized {
            LineOutcome::Malformed("oversized_line")
        } else {
            normalizer.feed(line.no, line.bytes)
        };
        counts.add(&outcome);
        if let LineOutcome::Events(events) = &outcome {
            for ev in events {
                match classify(opts, ev) {
                    Kept::In => {
                        serde_json::to_writer(&mut buf, ev)?;
                        buf.push(b'\n');
                        staging_lines += 1;
                    }
                    Kept::OtherProject => out_of_scope += 1,
                    Kept::UnknownProject => unknown_project += 1,
                    Kept::BeforeCutoff => before_cutoff += 1,
                }
            }
        }
        consumed_bytes = line.end;
        consumed_lines = line.no;
    }
    let mut bytes_read = warm_read + framer.bytes_read;
    if !buf.is_empty() || matches!(plan, Plan::Full) {
        out.write_all(&buf)?;
    }
    out.flush()?;
    out.sync_all()?;
    drop(out);

    let tail_start = consumed_bytes.saturating_sub(TAIL_DIGEST_BYTES);
    let tail_digest = hash_range(&mut file, tail_start, consumed_bytes)?;
    bytes_read += consumed_bytes - tail_start;

    let after = FileState {
        size: st.size,
        mtime_ns: st.mtime_ns,
        mtime_trusted: st.trusted,
        consumed_bytes,
        consumed_lines,
        tail_digest,
        staging_bytes: start_staging_bytes + buf.len() as u64,
        staging_lines,
        counts,
        blocks: {
            let mut b = blocks;
            b.hidden += normalizer.excluded_blocks().hidden;
            b.image += normalizer.excluded_blocks().image;
            b.attachment += normalizer.excluded_blocks().attachment;
            b.tool_payload += normalizer.excluded_blocks().tool_payload;
            b
        },
        out_of_scope,
        unknown_project,
        before_cutoff,
        session: normalizer.session().map(str::to_owned),
        session_cwd: normalizer.session_cwd().map(str::to_owned),
    };
    let incompatible = plan == Plan::Full
        && prev.is_some_and(|p| p.counts.recognized > 0)
        && after.counts.recognized == 0
        && after.counts.unrecognized > 0;
    if incompatible {
        if let Some(tmp) = &tmp {
            let _ = std::fs::remove_file(tmp);
        }
        let before = prev.expect("checked above").clone();
        return Ok(Staged {
            key: key.to_owned(),
            plan,
            staging: staging.to_path_buf(),
            tmp: None,
            before: Some(before.clone()),
            after: before,
            bytes_read,
            incompatible: true,
        });
    }
    Ok(Staged {
        key: key.to_owned(),
        plan,
        staging: staging.to_path_buf(),
        tmp,
        before: prev.cloned(),
        after,
        bytes_read,
        incompatible: false,
    })
}

/// Make a `Full` pass visible: rename its `.tmp` into place. Appends are already durable.
pub fn commit(staged: &Staged) -> Result<()> {
    if let Some(tmp) = &staged.tmp {
        if let Some(parent) = staged.staging.parent() {
            crate::create_private_dir_all(parent)?;
        }
        std::fs::rename(tmp, &staged.staging)?;
    }
    Ok(())
}

/// Undo a pass that must not become visible (disk budget exceeded, refresh aborted).
pub fn rollback(staged: &Staged) -> Result<()> {
    match staged.plan {
        Plan::Full => {
            if let Some(tmp) = &staged.tmp {
                let _ = std::fs::remove_file(tmp);
            }
            if staged.before.is_none() {
                let _ = std::fs::remove_file(&staged.staging);
            }
        }
        Plan::Append => {
            if let Some(before) = &staged.before {
                let w = OpenOptions::new().write(true).open(&staged.staging)?;
                w.set_len(before.staging_bytes)?;
            }
        }
        Plan::Unchanged => {}
    }
    Ok(())
}
