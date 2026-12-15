//! # jld-engine
//!
//! Snapshot-based JSONL search on top of [Tantivy].
//!
//! * A [`Collection`] owns one root, one schema and one index. Its data lives under
//!   `$XDG_CACHE_HOME/jld/<uuid>/` in self-contained **generations** (`g-<n>/`), each
//!   holding `schema.toml`, the Tantivy `index/`, immutable `manifests/` and compressed
//!   `payload/` blocks. The `CURRENT` file names the active generation; a schema change
//!   ([`Collection::rebuild`]) builds a sibling generation and switches `CURRENT` atomically.
//! * [`Collection::update`] runs one atomic snapshot transition (see [`writer`]).
//! * [`Collection::snapshot`] opens a [`Snapshot`]: a pinned (engine commit, manifest) pair
//!   that answers [`Snapshot::search`], [`Snapshot::count`] and [`Snapshot::get`] without
//!   touching any source file.
//! * [`Registry`] maps collection *names* to UUIDs under `$XDG_CONFIG_HOME/jld/`.
//!
//! Exit-code mapping lives in [`jld_core::error`]; [`EngineError::kind`] classifies engine
//! failures for the CLI.

pub mod compact;
pub mod discovery;
pub mod error;
pub mod fields;
pub mod framing;
pub mod manifest;
pub mod payload;
pub mod pipeline;
pub mod reader;
pub mod registry;
pub mod writer;

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jld_core::schema::ErrorCounts;
use jld_core::schema::{Mode, Schema};

pub use compact::CompactReport;
pub use discovery::{
    BooleanSummary, FieldSummary, IntegerSummary, KeywordSummary, TextFieldSummary,
};
pub use error::{EngineError, Result};
pub use reader::{Cursor, Explain, Hit, PayloadMode, SearchRequest, Snapshot};
pub use registry::{CollectionDef, Registry};
pub use writer::{ErrorReport, UpdateOptions, UpdateReport, set_thread_failpoint};

/// Commit payload: `"<update_id>:<hex digest of the manifest bytes>"`.
pub fn commit_payload(update_id: u64, digest: &str) -> String {
    format!("{update_id}:{digest}")
}

pub fn parse_commit_payload(p: &str) -> Result<(u64, String)> {
    let (id, d) = p
        .split_once(':')
        .ok_or_else(|| EngineError::Corruption(format!("bad commit payload {p:?}")))?;
    let id = id
        .parse::<u64>()
        .map_err(|_| EngineError::Corruption(format!("bad commit payload {p:?}")))?;
    Ok((id, d.to_string()))
}

/// Load and digest-verify the manifest named by a commit payload.
pub(crate) fn load_manifest_for_payload(
    p: &str,
    store: &manifest::ManifestStore,
) -> Result<manifest::Manifest> {
    let (id, digest) = parse_commit_payload(p)?;
    let bytes = store.read_raw(id)?;
    let actual = manifest::hex_digest(&bytes);
    if actual != digest {
        return Err(EngineError::Corruption(format!(
            "manifest {id} digest mismatch"
        )));
    }
    manifest::decode_manifest(&bytes)
}

pub fn uuid_hex(u: &[u8; 16]) -> String {
    u.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn uuid_from_hex(s: &str) -> Result<[u8; 16]> {
    let s = s.trim();
    if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(EngineError::CollectionNotFound(
            s.to_string(),
            "bad uuid".into(),
        ));
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = u8::from_str_radix(&s[2 * i..2 * i + 2], 16)
            .map_err(|_| EngineError::CollectionNotFound(s.to_string(), "bad uuid".into()))?;
    }
    Ok(out)
}

/// Disk usage of a snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct DiskUsage {
    pub index_bytes: u64,
    pub manifest_bytes: u64,
    pub payload_bytes: u64,
}

/// Reported by `jld status`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Status {
    pub uuid: String,
    pub schema_fingerprint: String,
    pub mode: Mode,
    pub analyzer_version: u32,
    pub index_format_version: u32,
    pub snapshot_update_id: u64,
    pub snapshot_created_unix_ms: u64,
    pub files: u64,
    pub live_records: u64,
    pub skipped_lines: u64,
    pub blank_lines: u64,
    pub record_errors: ErrorCounts,
    pub field_errors: ErrorCounts,
    /// Files whose tail bytes are not yet committed (append-only partial lines).
    pub pending_tail_files: u64,
    pub pending_tail_bytes: u64,
    pub segments: usize,
    /// Deleted documents still occupying segments; `jld compact` purges them.
    pub deleted_docs: u64,
    /// `deleted_docs` over all documents in the segments, live or not (0.0–1.0).
    pub deleted_fraction: f32,
    /// Compressed bytes of payload blocks no live record refers to.
    pub payload_dead_bytes: u64,
    pub payload_live_bytes: u64,
    /// Payload files (`.dat` + `.idx` pairs) the snapshot refers to.
    pub payload_files: u64,
    pub disk: DiskUsage,
}

/// An open collection.
#[derive(Debug)]
pub struct Collection {
    dir: PathBuf,
    uuid: [u8; 16],
    schema: Arc<Schema>,
    fields: Arc<fields::FieldMap>,
    gen_dir: PathBuf,
    gen_no: u64,
}

/// Default name of the per-collection directory under the cache root.
pub fn collection_dir(cache_root: &Path, uuid: &[u8; 16]) -> PathBuf {
    cache_root.join(uuid_hex(uuid))
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(rd) = std::fs::read_dir(path) {
        for e in rd.flatten() {
            let p = e.path();
            if let Ok(md) = e.metadata() {
                if md.is_dir() {
                    total += dir_size(&p);
                } else {
                    total += md.len();
                }
            }
        }
    }
    total
}

fn set_owner_only(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Create `path` (and parents) and restrict the leaf to the owner. Parent directories are
/// user-managed (e.g. `~/.cache/jld`) and are left alone.
fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    set_owner_only(path)
}

/// Create a fresh generation directory with an empty committed snapshot and return its
/// manifest store path and generation number.
fn create_generation(base: &Path, gen_no: u64, uuid: [u8; 16], schema: &Schema) -> Result<PathBuf> {
    let gen_dir = base.join(format!("g-{gen_no}"));
    if gen_dir.exists() {
        std::fs::remove_dir_all(&gen_dir)?;
    }
    create_private_dir_all(&gen_dir)?;
    let (tschema, _) = fields::build_tantivy_schema(schema);
    let index_dir = gen_dir.join("index");
    std::fs::create_dir_all(&index_dir)?;
    let index = tantivy::Index::create_in_dir(&index_dir, tschema)?;
    fields::register_tokenizer(&index);
    {
        use std::io::Write as _;
        let mut f = File::create(gen_dir.join("schema.toml"))?;
        f.write_all(schema.to_toml()?.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::create_dir_all(gen_dir.join("payload"))?;
    let store = manifest::ManifestStore::new(gen_dir.join("manifests"));
    let m = manifest::Manifest::empty(schema.fingerprint(), schema.mode);
    let digest = store.write(&m)?;
    let mut writer =
        index.writer_with_num_threads::<tantivy::TantivyDocument>(1, 16 * 1024 * 1024 + 1)?;
    let mut prepared = writer.prepare_commit()?;
    prepared.set_payload(&commit_payload(0, &digest));
    prepared.commit()?;
    writer.wait_merging_threads()?;
    manifest::sync_dir(&index_dir)?;
    manifest::sync_dir(&gen_dir)?;
    let _ = uuid;
    Ok(gen_dir)
}

fn read_current(dir: &Path) -> Result<u64> {
    let s = std::fs::read_to_string(dir.join("CURRENT")).map_err(|_| {
        EngineError::CollectionNotFound(dir.display().to_string(), "CURRENT missing".into())
    })?;
    let s = s.trim();
    let n = s
        .strip_prefix("g-")
        .and_then(|n| n.parse::<u64>().ok())
        .ok_or_else(|| EngineError::Corruption(format!("bad CURRENT {s:?}")))?;
    Ok(n)
}

fn write_current(dir: &Path, gen_no: u64) -> Result<()> {
    let tmp = dir.join("CURRENT.tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(format!("g-{gen_no}\n").as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, dir.join("CURRENT"))?;
    manifest::sync_dir(dir)?;
    Ok(())
}

/// Run one update, restarting the whole thing (fresh writer, fresh payload staging) when a
/// source file changes under us; give up after three unstable attempts.
fn run_update_with_retries(
    coll: &Collection,
    root: &Path,
    opts: &UpdateOptions,
) -> Result<UpdateReport> {
    let mut last: Option<String> = None;
    for attempt in 0..3 {
        match (writer::Updater {
            coll,
            opts: opts.clone(),
        })
        .run(root)
        {
            Ok(mut r) => {
                r.restarts = attempt as u64;
                return Ok(r);
            }
            Err(EngineError::Unstable(msg)) => last = Some(msg),
            Err(e) => return Err(e),
        }
    }
    Err(EngineError::Traversal(format!(
        "sources kept changing during update ({}); nothing was committed",
        last.unwrap_or_default()
    )))
}

impl Collection {
    /// Create a new collection with an empty committed snapshot.
    pub fn create(cache_root: &Path, uuid: [u8; 16], schema: &Schema) -> Result<Collection> {
        schema.validate()?;
        let dir = collection_dir(cache_root, &uuid);
        if dir.exists() {
            return Err(EngineError::Other(format!(
                "collection {} already exists",
                uuid_hex(&uuid)
            )));
        }
        create_private_dir_all(&dir)?;
        {
            use std::io::Write as _;
            let mut f = File::create(dir.join("collection.toml"))?;
            let created = writer::now_ms();
            f.write_all(
                format!("uuid = \"{}\"\ncreated = {created}\n", uuid_hex(&uuid)).as_bytes(),
            )?;
            f.sync_all()?;
        }
        let gen_dir = create_generation(&dir, 0, uuid, schema)?;
        write_current(&dir, 0)?;
        let (_, fields) = fields::build_tantivy_schema(schema);
        Ok(Collection {
            dir,
            uuid,
            schema: Arc::new(schema.clone()),
            fields,
            gen_dir,
            gen_no: 0,
        })
    }

    /// Open an existing collection by UUID.
    pub fn open(cache_root: &Path, uuid: [u8; 16]) -> Result<Collection> {
        let dir = collection_dir(cache_root, &uuid);
        if !dir.is_dir() {
            return Err(EngineError::CollectionNotFound(
                uuid_hex(&uuid),
                format!("{} does not exist", dir.display()),
            ));
        }
        let gen_no = read_current(&dir)?;
        let gen_dir = dir.join(format!("g-{gen_no}"));
        let schema_toml = std::fs::read_to_string(gen_dir.join("schema.toml"))
            .map_err(|e| EngineError::Corruption(format!("schema.toml: {e}")))?;
        let schema = Schema::from_toml(&schema_toml)?;
        let (_, fields) = fields::build_tantivy_schema(&schema);
        Ok(Collection {
            dir,
            uuid,
            schema: Arc::new(schema),
            fields,
            gen_dir,
            gen_no,
        })
    }

    /// Remove the collection's data from the cache.
    pub fn destroy(cache_root: &Path, uuid: &[u8; 16]) -> Result<()> {
        let dir = collection_dir(cache_root, uuid);
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn uuid(&self) -> [u8; 16] {
        self.uuid
    }

    pub fn uuid_hex(&self) -> String {
        uuid_hex(&self.uuid)
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    pub fn fields(&self) -> &Arc<fields::FieldMap> {
        &self.fields
    }

    pub fn gen_dir(&self) -> &Path {
        &self.gen_dir
    }

    pub fn gen_no(&self) -> u64 {
        self.gen_no
    }

    fn take_writer_lock(&self) -> Result<File> {
        let f = File::create(self.dir.join("writer.lock"))?;
        match fs2::FileExt::try_lock_exclusive(&f) {
            Ok(()) => Ok(f),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(EngineError::Locked),
            Err(e) => Err(EngineError::Io(std::io::Error::new(
                e.kind(),
                format!("writer.lock: {e}"),
            ))),
        }
    }

    /// Open the current committed snapshot. Readers never take locks.
    pub fn snapshot(&self) -> Result<Snapshot> {
        Snapshot::open(
            &self.gen_dir,
            self.uuid,
            self.schema.clone(),
            self.fields.clone(),
        )
    }

    /// Index, refresh and prune the collection from its root.
    ///
    /// A source that keeps changing while it is read (`EngineError::Unstable`) makes the
    /// whole update restart from a clean writer — never a per-file retry, because documents
    /// added by the failed attempt would otherwise be committed as duplicates. After three
    /// unstable attempts the update fails with the previous snapshot intact.
    pub fn update(&self, root: &Path, opts: &UpdateOptions) -> Result<UpdateReport> {
        let _lock = self.take_writer_lock()?;
        run_update_with_retries(self, root, opts)
    }

    /// Re-index everything. With `Some(schema)` the schema is replaced atomically: a sibling
    /// generation is built and validated first, then `CURRENT` is switched, then the old
    /// generation is removed.
    pub fn rebuild(
        &mut self,
        root: &Path,
        schema: Option<&Schema>,
        opts: &UpdateOptions,
    ) -> Result<UpdateReport> {
        let _lock = self.take_writer_lock()?;
        let new_schema = match schema {
            Some(s) => {
                s.validate()?;
                s.clone()
            }
            None => (*self.schema).clone(),
        };
        let next = self.gen_no + 1;
        let gen_dir = create_generation(&self.dir, next, self.uuid, &new_schema)?;
        let (_, fields) = fields::build_tantivy_schema(&new_schema);
        let staged = Collection {
            dir: self.dir.clone(),
            uuid: self.uuid,
            schema: Arc::new(new_schema),
            fields,
            gen_dir,
            gen_no: next,
        };
        let report = run_update_with_retries(&staged, root, opts)?;
        write_current(&self.dir, next)?;
        // The handle now follows the switched generation.
        self.schema = staged.schema.clone();
        self.fields = staged.fields.clone();
        self.gen_dir = staged.gen_dir.clone();
        self.gen_no = next;
        // Remove stale generations.
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some(n) = name.strip_prefix("g-")
                    && n != next.to_string()
                    && n.chars().all(|c| c.is_ascii_digit())
                {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        Ok(report)
    }

    /// Merge all segments into one and reclaim payload blocks of deleted records. The
    /// logical content (records, IDs, snapshot id) does not change. See [`compact`].
    pub fn compact(&self) -> Result<CompactReport> {
        let _lock = self.take_writer_lock()?;
        compact::run(self)
    }

    /// Status of the current snapshot.
    pub fn status(&self) -> Result<Status> {
        let snap = self.snapshot()?;
        let m = snap.manifest();
        let mut pending_tail_bytes = 0u64;
        let mut pending_tail_files = 0u64;
        for f in &m.files {
            if f.size > f.committed_bytes {
                pending_tail_bytes += f.size - f.committed_bytes;
                pending_tail_files += 1;
            }
        }
        let searcher = snap.searcher();
        let (mut deleted_docs, mut max_docs) = (0u64, 0u64);
        for sr in searcher.segment_readers() {
            deleted_docs += u64::from(sr.num_deleted_docs());
            max_docs += u64::from(sr.max_doc());
        }
        let live_blocks = payload::LiveBlocks::scan(&searcher)?;
        let (mut payload_live_bytes, mut payload_dead_bytes) = (0u64, 0u64);
        for id in &m.payload_updates {
            let (live, dead) = snap
                .payload_store()
                .file(*id)?
                .live_dead_bytes(|local| live_blocks.contains(*id, local));
            payload_live_bytes += live;
            payload_dead_bytes += dead;
        }
        Ok(Status {
            uuid: self.uuid_hex(),
            schema_fingerprint: m.schema_fingerprint.clone(),
            mode: m.mode,
            analyzer_version: m.analyzer_version,
            index_format_version: m.index_format_version,
            snapshot_update_id: m.update_id,
            snapshot_created_unix_ms: m.created_unix_ms,
            files: m.files.len() as u64,
            live_records: m.live_records,
            skipped_lines: m.skipped_lines,
            blank_lines: m.files.iter().map(|f| f.blank_lines).sum(),
            record_errors: m.record_errors.clone(),
            field_errors: m.field_errors.clone(),
            pending_tail_files,
            pending_tail_bytes,
            segments: searcher.segment_readers().len(),
            deleted_docs,
            deleted_fraction: if max_docs == 0 {
                0.0
            } else {
                (deleted_docs as f64 / max_docs as f64) as f32
            },
            payload_dead_bytes,
            payload_live_bytes,
            payload_files: m.payload_updates.len() as u64,
            disk: DiskUsage {
                index_bytes: dir_size(&self.gen_dir.join("index")),
                manifest_bytes: dir_size(&self.gen_dir.join("manifests")),
                payload_bytes: dir_size(&self.gen_dir.join("payload")),
            },
        })
    }
}
