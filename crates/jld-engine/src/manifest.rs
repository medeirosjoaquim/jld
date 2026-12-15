//! The immutable per-snapshot **manifest** (JLD.SPEC.MD §4 "Manifest").
//!
//! A manifest is written and fsynced *before* the engine commit that references it. The
//! commit payload (`"<update_id>:<hex digest>"`) names the manifest that belongs to that
//! snapshot, so a reader that opens commit *N* always reads manifest *N*: never a newer
//! one (would list files it cannot have) nor an older one (would miss files it does have).
//!
//! The file table records, per live file: identity (dev/inode), size, observed mtime and
//! whether it was trusted, content digest, the number of committed bytes and lines, the
//! file number (monotonic, allocated in sorted-path order when first seen), the file
//! generation (bumped on every replacement — this is what invalidates old record IDs), and
//! per-file error counters. Append-only files additionally carry chunk digests of their
//! committed prefix for `update --verify`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use jld_core::INDEX_FORMAT_VERSION;
use jld_core::analyzer::ANALYZER_VERSION;
use jld_core::schema::ErrorCounts;
use jld_core::schema::Mode;

/// Size of one chunk in an append-only file's committed prefix, for `--verify`.
pub const VERIFY_CHUNK_BYTES: u64 = 1024 * 1024;

/// Append-only checkpoint information.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AppendCheckpoint {
    /// BLAKE3 digests of consecutive `VERIFY_CHUNK_BYTES` chunks of the committed prefix.
    /// The last chunk may be shorter.
    pub chunk_digests: Vec<String>,
    /// BLAKE3 digest of the last `TAIL_DIGEST_BYTES` (64 KiB) of the committed prefix.
    pub tail_digest: String,
}

/// One live file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Path relative to the collection root, `/`-separated.
    pub path: String,
    /// Stable file number, allocated monotonically in sorted-path order per batch.
    pub file_no: u32,
    /// Generation; bumped on replacement. Record IDs embed it.
    pub generation: u32,
    /// `st_dev` of the file when indexed.
    pub dev: u64,
    /// `st_ino` of the file when indexed.
    pub ino: u64,
    /// Size in bytes at the time of the update.
    pub size: u64,
    /// Observed `st_mtim` in nanoseconds since the epoch.
    pub mtime_ns: u64,
    /// Whether `mtime_ns` was considered trustworthy (fine granularity and not racy).
    pub mtime_trusted: bool,
    /// Hex BLAKE3 of the indexed content (whole file, or the committed prefix in append-only).
    pub digest: String,
    /// Bytes of the file covered by the index (== `size` for mutable files).
    pub committed_bytes: u64,
    /// Physical lines in the committed prefix.
    pub lines: u64,
    /// Records indexed and live for this file generation.
    pub live_records: u64,
    /// Lines skipped because they were invalid or oversized.
    pub skipped_lines: u64,
    /// Blank lines (ignored for indexing, not an error).
    #[serde(default)]
    pub blank_lines: u64,
    /// Record-level error counts (blank lines are not errors).
    pub record_errors: ErrorCounts,
    /// Field-level error counts.
    pub field_errors: ErrorCounts,
    /// Present in append-only mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append: Option<AppendCheckpoint>,
    /// Update ids whose payload files hold this file's blocks (several after appends).
    #[serde(default)]
    pub payload_updates: Vec<u64>,
}

impl FileEntry {
    /// Fast-path test: same identity, size and trusted timestamp as when indexed.
    pub fn stat_matches(&self, dev: u64, ino: u64, size: u64, mtime_ns: u64) -> bool {
        self.dev == dev
            && self.ino == ino
            && self.size == size
            && self.mtime_ns == mtime_ns
            && self.mtime_trusted
    }
}

/// The manifest of one snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub update_id: u64,
    /// Unix time in milliseconds when this manifest was written.
    pub created_unix_ms: u64,
    pub index_format_version: u32,
    pub analyzer_version: u32,
    /// Hex fingerprint of the schema the documents were indexed with.
    pub schema_fingerprint: String,
    pub mode: Mode,
    /// Live files sorted by path.
    pub files: Vec<FileEntry>,
    /// Next file number to allocate.
    pub next_file_no: u32,
    /// Total live records.
    pub live_records: u64,
    /// Total payload blocks written by this and previous updates (block ids are global).
    pub payload_blocks: u64,
    /// Total uncompressed payload bytes.
    pub payload_bytes: u64,
    /// Update ids whose payload files are still referenced by live records.
    #[serde(default)]
    pub payload_updates: Vec<u64>,
    /// Codec of each payload file by update id (absent = LZ4, the default).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub payload_codecs: BTreeMap<u64, jld_core::schema::PayloadCodec>,
    /// Record-level error counts over all live files.
    pub record_errors: ErrorCounts,
    /// Field-level error counts over all live files.
    pub field_errors: ErrorCounts,
    /// Skipped lines over all live files.
    pub skipped_lines: u64,
}

impl Manifest {
    pub fn empty(schema_fingerprint: String, mode: Mode) -> Manifest {
        Manifest {
            update_id: 0,
            created_unix_ms: 0,
            index_format_version: INDEX_FORMAT_VERSION,
            analyzer_version: ANALYZER_VERSION,
            schema_fingerprint,
            mode,
            files: Vec::new(),
            next_file_no: 0,
            live_records: 0,
            payload_blocks: 0,
            payload_bytes: 0,
            payload_updates: Vec::new(),
            payload_codecs: BTreeMap::new(),
            record_errors: BTreeMap::new(),
            field_errors: BTreeMap::new(),
            skipped_lines: 0,
        }
    }

    pub fn entry_by_path(&self, path: &str) -> Option<&FileEntry> {
        self.files
            .binary_search_by(|e| e.path.as_str().cmp(path))
            .ok()
            .map(|i| &self.files[i])
    }

    pub fn entry_by_file_no(&self, file_no: u32) -> Option<&FileEntry> {
        self.files.iter().find(|e| e.file_no == file_no)
    }

    /// Update the derived totals from the file entries.
    pub fn recompute_totals(&mut self) {
        self.live_records = self.files.iter().map(|f| f.live_records).sum();
        self.skipped_lines = self.files.iter().map(|f| f.skipped_lines).sum();
        let mut pu: Vec<u64> = Vec::new();
        for f in &self.files {
            for u in &f.payload_updates {
                if !pu.contains(u) {
                    pu.push(*u);
                }
            }
        }
        pu.sort_unstable();
        self.payload_updates = pu;
        let mut re: ErrorCounts = BTreeMap::new();
        let mut fe: ErrorCounts = BTreeMap::new();
        for f in &self.files {
            for (k, v) in &f.record_errors {
                *re.entry(k.clone()).or_default() += v;
            }
            for (k, v) in &f.field_errors {
                *fe.entry(k.clone()).or_default() += v;
            }
        }
        self.record_errors = re;
        self.field_errors = fe;
    }

    /// Check that the manifest is readable by this build.
    pub fn check_versions(&self) -> Result<(), super::EngineError> {
        if self.index_format_version != INDEX_FORMAT_VERSION
            || self.analyzer_version != ANALYZER_VERSION
        {
            return Err(super::EngineError::IncompatibleFormat(format!(
                "manifest is index format {} / analyzer {}, this build is {} / {}",
                self.index_format_version,
                self.analyzer_version,
                INDEX_FORMAT_VERSION,
                ANALYZER_VERSION
            )));
        }
        Ok(())
    }
}

/// Serialise a manifest to bytes (compact JSON) and compute its digest.
pub fn encode_manifest(m: &Manifest) -> Result<(Vec<u8>, String), super::EngineError> {
    let bytes = serde_json::to_vec(m)?;
    let digest = hex_digest(&bytes);
    Ok((bytes, digest))
}

pub fn decode_manifest(bytes: &[u8]) -> Result<Manifest, super::EngineError> {
    let m: Manifest = serde_json::from_slice(bytes)?;
    m.check_versions()?;
    Ok(m)
}

pub fn hex_digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Path helpers for the manifest directory.
#[derive(Debug, Clone)]
pub struct ManifestStore {
    dir: PathBuf,
}

impl ManifestStore {
    pub fn new(dir: impl Into<PathBuf>) -> ManifestStore {
        ManifestStore { dir: dir.into() }
    }

    pub fn path_for(&self, update_id: u64) -> PathBuf {
        self.dir.join(format!("m-{update_id:012}.json"))
    }

    /// Write a manifest durably. The file is immutable once written.
    pub fn write(&self, m: &Manifest) -> Result<String, super::EngineError> {
        let (bytes, digest) = encode_manifest(m)?;
        std::fs::create_dir_all(&self.dir)?;
        let path = self.path_for(m.update_id);
        let tmp = path.with_extension("tmp");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &path)?;
        sync_dir(&self.dir)?;
        Ok(digest)
    }

    pub fn read(&self, update_id: u64) -> Result<Manifest, super::EngineError> {
        decode_manifest(&self.read_raw(update_id)?)
    }

    /// Raw bytes of a manifest (for digest verification before decoding).
    pub fn read_raw(&self, update_id: u64) -> Result<Vec<u8>, super::EngineError> {
        let path = self.path_for(update_id);
        let bytes = std::fs::read(&path).map_err(|e| {
            super::EngineError::Corruption(format!("manifest {} missing: {e}", path.display()))
        })?;
        Ok(bytes)
    }

    /// Delete every manifest except the given ids.
    pub fn retain(&self, keep: &[u64]) -> Result<(), super::EngineError> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(_) => return Ok(()),
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if let Some(id) = name
                .strip_prefix("m-")
                .and_then(|s| s.strip_suffix(".json"))
                && let Ok(id) = id.parse::<u64>()
                && !keep.contains(&id)
            {
                let _ = std::fs::remove_file(&p);
            }
            if name.ends_with(".tmp") {
                let _ = std::fs::remove_file(&p);
            }
        }
        Ok(())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// fsync a directory so a rename/create inside it is durable.
pub fn sync_dir(dir: &Path) -> std::io::Result<()> {
    let f = std::fs::File::open(dir)?;
    f.sync_all()
}
