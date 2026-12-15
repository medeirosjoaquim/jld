//! Payload storage: the original record bytes, stored once in compressed blocks.
//!
//! Every update writes one immutable pair of files under `payload/`:
//!
//! - `p-<update_id>.dat` — concatenated LZ4 **blocks** (raw block format, no frame).
//! - `p-<update_id>.idx` — one 24-byte entry per block:
//!   `u64 raw_size ‖ u64 offset_in_dat ‖ u64 compressed_size`.
//!
//! A document stores `(block_id, offset_in_block, len)` in fast columns, where
//! `block_id = update_id << 32 | local_block`. Retrieval decompresses exactly one block
//! (default target 256 KiB uncompressed) per hit, and only for hits that need a payload:
//! `--ids` and `count` never read a block (opening a snapshot only maps the files). Readers keep a small LRU of decompressed
//! blocks (bounded by [`BLOCK_CACHE_BYTES`]) so repeated queries over hot ranges avoid
//! re-decompressing.
//!
//! Blocks are flushed at (roughly) [`PAYLOAD_BLOCK_BYTES`] of raw bytes; a single record
//! larger than that gets a block of its own, so block size is bounded by the maximum line
//! length plus one record.
//!
//! # Compacted generations
//!
//! Compaction ([`crate::compact`]) drops blocks that no live record references. It never
//! modifies a published file: it writes a complete new pair `p-<update_id>.<gen>.dat/.idx`
//! and then atomically replaces the pointer file `p-<update_id>.current`, which holds the
//! generation number in decimal. Without a pointer the generation is 0, the unsuffixed pair
//! written by the update. The index keeps one entry per original block, so block ids are
//! stable; a dropped block has `raw_size = 0` and `compressed_size = 0`.
//!
//! Both file names of a pair carry the generation and readers take the generation from one
//! pointer read, so a reader can never combine the `.dat` of one generation with the `.idx`
//! of another. Files of any other generation are garbage.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufWriter, Error, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use jld_core::schema::PayloadCodec;
use memmap2::Mmap;

/// Block size in force for a write: the schema's `payload_block_bytes`, unless
/// `JLD_PAYLOAD_BLOCK_BYTES` overrides it (benchmarks). The index entry stores each
/// block's true size, so files written with different sizes mix freely.
pub fn block_limit(schema_block_bytes: usize) -> usize {
    match std::env::var("JLD_PAYLOAD_BLOCK_BYTES") {
        Ok(v) => v
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|n| (16 * 1024..=64 * 1024 * 1024).contains(n))
            .unwrap_or(schema_block_bytes),
        Err(_) => schema_block_bytes,
    }
}

/// Compress one block with `codec`.
fn compress_block(codec: PayloadCodec, data: &[u8]) -> Vec<u8> {
    match codec {
        PayloadCodec::Lz4 => lz4_flex::block::compress(data),
        // Level 3 is zstd's default: a good balance between size and the ~0.1–0.3 ms
        // a random lookup spends decompressing one block.
        PayloadCodec::Zstd => {
            zstd::bulk::compress(data, 3).expect("zstd compression of a buffer cannot fail")
        }
    }
}

/// Decompress one block of `raw` bytes with `codec`.
fn decompress_with(codec: PayloadCodec, block: &[u8], raw: u64) -> std::io::Result<Vec<u8>> {
    match codec {
        PayloadCodec::Lz4 => {
            let mut out = vec![0u8; raw as usize];
            let written = lz4_flex::block::decompress_into(block, &mut out)
                .map_err(|e| std::io::Error::new(ErrorKind::InvalidData, format!("lz4: {e}")))?;
            if written as u64 != raw {
                return Err(std::io::Error::new(
                    ErrorKind::InvalidData,
                    "payload block size mismatch",
                ));
            }
            Ok(out)
        }
        PayloadCodec::Zstd => zstd::bulk::decompress(block, raw as usize)
            .map_err(|e| std::io::Error::new(ErrorKind::InvalidData, format!("zstd: {e}"))),
    }
}

/// Size of one index entry.
pub const IDX_ENTRY_BYTES: usize = 24;
/// Upper bound on decompressed blocks kept in memory by one snapshot.
pub const BLOCK_CACHE_BYTES: usize = 16 * 1024 * 1024;

#[inline]
pub fn split_block_id(block_id: u64) -> (u64, u32) {
    (block_id >> 32, (block_id & 0xffff_ffff) as u32)
}

#[inline]
pub fn make_block_id(update_id: u64, local: u32) -> u64 {
    (update_id << 32) | local as u64
}

// ---------------------------------------------------------------------------
// Writer
// ---------------------------------------------------------------------------

/// Write-side block builder for one update.
pub struct PayloadWriter {
    dir: PathBuf,
    update_id: u64,
    codec: PayloadCodec,
    block_bytes: usize,
    dat: Option<BufWriter<File>>,
    idx: Option<BufWriter<File>>,
    buf: Vec<u8>,
    blocks: u32,
    dat_offset: u64,
    raw_bytes: u64,
    compressed_bytes: u64,
    finished: bool,
}

impl PayloadWriter {
    pub fn create(
        dir: &Path,
        update_id: u64,
        codec: PayloadCodec,
        block_bytes: usize,
    ) -> std::io::Result<PayloadWriter> {
        std::fs::create_dir_all(dir)?;
        let dat_path = PayloadWriter::tmp_dat_path(dir, update_id);
        let idx_path = PayloadWriter::tmp_idx_path(dir, update_id);
        let dat = BufWriter::with_capacity(1 << 20, File::create(&dat_path)?);
        let idx = BufWriter::with_capacity(1 << 16, File::create(&idx_path)?);
        Ok(PayloadWriter {
            dir: dir.to_path_buf(),
            update_id,
            codec,
            block_bytes,
            dat: Some(dat),
            idx: Some(idx),
            buf: Vec::with_capacity(block_bytes + 64 * 1024),
            blocks: 0,
            dat_offset: 0,
            raw_bytes: 0,
            compressed_bytes: 0,
            finished: false,
        })
    }

    fn dat_path(dir: &Path, update_id: u64) -> PathBuf {
        dir.join(format!("p-{update_id:012}.dat"))
    }
    fn idx_path(dir: &Path, update_id: u64) -> PathBuf {
        dir.join(format!("p-{update_id:012}.idx"))
    }
    fn tmp_dat_path(dir: &Path, update_id: u64) -> PathBuf {
        dir.join(format!("p-{update_id:012}.dat.tmp"))
    }
    fn tmp_idx_path(dir: &Path, update_id: u64) -> PathBuf {
        dir.join(format!("p-{update_id:012}.idx.tmp"))
    }

    /// Append one record. Returns `(block_id, offset_in_block, len)`.
    pub fn push(&mut self, record: &[u8]) -> std::io::Result<(u64, u32, u32)> {
        debug_assert!(!self.finished);
        if !self.buf.is_empty() && self.buf.len() + record.len() > self.block_bytes {
            self.flush_block()?;
        }
        let off = self.buf.len() as u32;
        self.buf.extend_from_slice(record);
        self.raw_bytes += record.len() as u64;
        Ok((
            make_block_id(self.update_id, self.blocks),
            off,
            record.len() as u32,
        ))
    }

    fn flush_block(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let dat = self.dat.as_mut().expect("payload writer closed");
        let idx = self.idx.as_mut().expect("payload writer closed");
        let compressed = compress_block(self.codec, &self.buf);
        dat.write_all(&compressed)?;
        idx.write_all(&(self.buf.len() as u64).to_le_bytes())?;
        idx.write_all(&self.dat_offset.to_le_bytes())?;
        idx.write_all(&(compressed.len() as u64).to_le_bytes())?;
        self.dat_offset += compressed.len() as u64;
        self.compressed_bytes += compressed.len() as u64;
        self.blocks += 1;
        self.buf.clear();
        Ok(())
    }

    /// Flush the final block, fsync both files and rename them to their final names.
    /// Returns `(blocks, raw_bytes)`. If no record was ever pushed, nothing is written and
    /// the temporary files are removed.
    pub fn finish(mut self) -> std::io::Result<(u32, u64, u64)> {
        self.flush_block()?;
        let mut dat = self.dat.take().expect("payload writer closed");
        let mut idx = self.idx.take().expect("payload writer closed");
        dat.flush()?;
        idx.flush()?;
        let dat_file = dat.into_inner().map_err(|e| e.into_error())?;
        let idx_file = idx.into_inner().map_err(|e| e.into_error())?;
        dat_file.sync_all()?;
        idx_file.sync_all()?;
        drop(dat_file);
        drop(idx_file);
        std::fs::rename(
            Self::tmp_dat_path(&self.dir, self.update_id),
            Self::dat_path(&self.dir, self.update_id),
        )?;
        std::fs::rename(
            Self::tmp_idx_path(&self.dir, self.update_id),
            Self::idx_path(&self.dir, self.update_id),
        )?;
        crate::manifest::sync_dir(&self.dir)?;
        Ok((self.blocks, self.raw_bytes, self.compressed_bytes))
    }

    /// Discard everything written so far.
    pub fn abort(mut self) {
        self.dat.take();
        self.idx.take();
        let _ = std::fs::remove_file(Self::tmp_dat_path(&self.dir, self.update_id));
        let _ = std::fs::remove_file(Self::tmp_idx_path(&self.dir, self.update_id));
    }

    pub fn blocks(&self) -> u32 {
        self.blocks
    }

    pub fn raw_bytes(&self) -> u64 {
        self.raw_bytes
    }
}

// ---------------------------------------------------------------------------
// File names, generations and garbage
// ---------------------------------------------------------------------------

/// The `.dat` and `.idx` paths of one generation (0 = the unsuffixed pair of the update).
fn pair_paths(dir: &Path, update_id: u64, generation: u64) -> (PathBuf, PathBuf) {
    let stem = match generation {
        0 => format!("p-{update_id:012}"),
        g => format!("p-{update_id:012}.{g}"),
    };
    (
        dir.join(format!("{stem}.dat")),
        dir.join(format!("{stem}.idx")),
    )
}

fn pointer_path(dir: &Path, update_id: u64) -> PathBuf {
    dir.join(format!("p-{update_id:012}.current"))
}

/// The published generation of an update's payload pair.
pub(crate) fn current_generation(dir: &Path, update_id: u64) -> std::io::Result<u64> {
    let path = pointer_path(dir, update_id);
    match std::fs::read_to_string(&path) {
        Ok(s) => s.trim().parse().map_err(|_| {
            Error::new(
                ErrorKind::InvalidData,
                format!("bad payload pointer {}", path.display()),
            )
        }),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

/// Atomically and durably publish `generation`, whose pair must already be durable.
pub(crate) fn switch_generation(
    dir: &Path,
    update_id: u64,
    generation: u64,
) -> std::io::Result<()> {
    let path = pointer_path(dir, update_id);
    let tmp = dir.join(format!("p-{update_id:012}.current.tmp"));
    let mut f = File::create(&tmp)?;
    f.write_all(format!("{generation}\n").as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, &path)?;
    crate::manifest::sync_dir(dir)
}

/// Remove one generation's pair (missing files are fine).
pub(crate) fn remove_generation(
    dir: &Path,
    update_id: u64,
    generation: u64,
) -> std::io::Result<()> {
    let (dat, idx) = pair_paths(dir, update_id, generation);
    for p in [dat, idx] {
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// What a name in `payload/` denotes.
#[derive(Debug, PartialEq, Eq)]
enum PayloadName {
    Pair { update_id: u64, generation: u64 },
    Pointer { update_id: u64 },
    Temporary,
}

fn parse_name(name: &str) -> Option<PayloadName> {
    if name.ends_with(".tmp") {
        return Some(PayloadName::Temporary);
    }
    let (stem, ext) = name.strip_prefix("p-")?.rsplit_once('.')?;
    match ext {
        "current" => Some(PayloadName::Pointer {
            update_id: stem.parse().ok()?,
        }),
        "dat" | "idx" => {
            let (id, generation) = match stem.split_once('.') {
                Some((id, g)) => (id, g.parse().ok()?),
                None => (stem, 0),
            };
            Some(PayloadName::Pair {
                update_id: id.parse().ok()?,
                generation,
            })
        }
        _ => None,
    }
}

/// Remove the files for which `garbage` returns true. Unrecognised names are left alone.
fn remove_matching(
    dir: &Path,
    garbage: impl Fn(&PayloadName) -> std::io::Result<bool>,
) -> std::io::Result<()> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for e in rd {
        let e = e?;
        if let Some(name) = e.file_name().to_str().and_then(parse_name)
            && garbage(&name)?
        {
            std::fs::remove_file(e.path())?;
        }
    }
    Ok(())
}

/// Remove temporary files and every file of updates other than the ones to keep.
pub fn retain_payload_files(dir: &Path, keep: &[u64]) -> std::io::Result<()> {
    remove_matching(dir, |name| {
        Ok(match name {
            PayloadName::Temporary => true,
            PayloadName::Pair { update_id, .. } | PayloadName::Pointer { update_id } => {
                !keep.contains(update_id)
            }
        })
    })
}

/// Remove pairs of kept updates that the pointer does not name: superseded generations and
/// the remains of an interrupted compaction. The caller holds the writer lock.
pub(crate) fn remove_unpublished_generations(dir: &Path) -> std::io::Result<()> {
    // A previous switch may be visible but not yet durable; make it durable before
    // deleting the generation that a power loss could otherwise bring back.
    crate::manifest::sync_dir(dir)?;
    remove_matching(dir, |name| match name {
        PayloadName::Pair {
            update_id,
            generation,
        } => Ok(*generation != current_generation(dir, *update_id)?),
        _ => Ok(false),
    })
}

// ---------------------------------------------------------------------------
// Reader
// ---------------------------------------------------------------------------

pub(crate) struct PayloadFile {
    dat: Mmap,
    idx: Mmap,
    generation: u64,
    codec: PayloadCodec,
}

impl PayloadFile {
    /// Open the published generation. A compaction may switch generations and delete the
    /// old pair between reading the pointer and opening the files; the pointer has then
    /// moved, so look again. Any generation serves every live record.
    fn open(dir: &Path, update_id: u64, codec: PayloadCodec) -> std::io::Result<PayloadFile> {
        let mut generation = current_generation(dir, update_id)?;
        loop {
            match Self::open_generation(dir, update_id, generation, codec) {
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    let now = current_generation(dir, update_id)?;
                    if now == generation {
                        return Err(e);
                    }
                    generation = now;
                }
                r => return r,
            }
        }
    }

    fn open_generation(
        dir: &Path,
        update_id: u64,
        generation: u64,
        codec: PayloadCodec,
    ) -> std::io::Result<PayloadFile> {
        let (dat_path, idx_path) = pair_paths(dir, update_id, generation);
        let dat_file = File::open(&dat_path)?;
        let idx_file = File::open(&idx_path)?;
        // SAFETY: payload files are immutable once published; the OS keeps the inode
        // alive for our mapping even if a later update or compaction unlinks them.
        let dat = unsafe { Mmap::map(&dat_file)? };
        let idx = unsafe { Mmap::map(&idx_file)? };
        Ok(PayloadFile {
            dat,
            idx,
            generation,
            codec,
        })
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    fn num_blocks(&self) -> u32 {
        (self.idx.len() / IDX_ENTRY_BYTES) as u32
    }

    /// Compressed bytes of the blocks `is_live` accepts and of the others.
    pub(crate) fn live_dead_bytes(&self, is_live: impl Fn(u32) -> bool) -> (u64, u64) {
        let (mut live, mut dead) = (0, 0);
        for local in 0..self.num_blocks() {
            let (_, _, comp) = self.entry(local).expect("local < num_blocks");
            if is_live(local) {
                live += comp;
            } else {
                dead += comp;
            }
        }
        (live, dead)
    }

    /// Write `generation` of this pair, keeping only the blocks `is_live` accepts. Blocks
    /// are copied without recompression. Both files and their directory entries are durable
    /// on return, but nothing refers to them until [`switch_generation`].
    pub(crate) fn write_compacted(
        &self,
        dir: &Path,
        update_id: u64,
        generation: u64,
        is_live: impl Fn(u32) -> bool,
    ) -> std::io::Result<()> {
        let (dat_path, idx_path) = pair_paths(dir, update_id, generation);
        let mut dat = BufWriter::with_capacity(1 << 20, File::create(dat_path)?);
        let mut idx = BufWriter::with_capacity(1 << 16, File::create(idx_path)?);
        let mut end = 0u64;
        for local in 0..self.num_blocks() {
            let (raw, comp) = if is_live(local) {
                let (raw, block) = self.compressed_block(local)?;
                dat.write_all(block)?;
                (raw, block.len() as u64)
            } else {
                (0, 0)
            };
            for v in [raw, end, comp] {
                idx.write_all(&v.to_le_bytes())?;
            }
            end += comp;
        }
        for w in [dat, idx] {
            w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        crate::manifest::sync_dir(dir)
    }

    #[inline]
    fn entry(&self, local: u32) -> Option<(u64, u64, u64)> {
        let start = local as usize * IDX_ENTRY_BYTES;
        if start + IDX_ENTRY_BYTES > self.idx.len() {
            return None;
        }
        let b = &self.idx[start..start + IDX_ENTRY_BYTES];
        let raw = u64::from_le_bytes(b[0..8].try_into().unwrap());
        let off = u64::from_le_bytes(b[8..16].try_into().unwrap());
        let comp = u64::from_le_bytes(b[16..24].try_into().unwrap());
        Some((raw, off, comp))
    }

    /// Uncompressed size and compressed bytes of a block that must exist.
    fn compressed_block(&self, local: u32) -> std::io::Result<(u64, &[u8])> {
        let invalid = |m: String| Error::new(ErrorKind::InvalidData, m);
        let (raw, off, comp) = self
            .entry(local)
            .ok_or_else(|| invalid(format!("payload block {local} out of range")))?;
        if comp == 0 {
            return Err(invalid(format!("payload block {local} was reclaimed")));
        }
        let off = off as usize;
        let block = off
            .checked_add(comp as usize)
            .and_then(|end| self.dat.get(off..end))
            .ok_or_else(|| invalid("payload block range out of bounds".into()))?;
        Ok((raw, block))
    }

    fn decompress_block(&self, local: u32) -> std::io::Result<Vec<u8>> {
        let (raw, block) = self.compressed_block(local)?;
        decompress_with(self.codec, block, raw)
    }
}

/// Block ids referenced by at least one live record.
#[derive(Debug, Default)]
pub(crate) struct LiveBlocks {
    ids: HashSet<u64>,
}

impl LiveBlocks {
    /// Scan the payload-block column of every segment, skipping deleted documents.
    pub(crate) fn scan(searcher: &tantivy::Searcher) -> tantivy::Result<LiveBlocks> {
        let mut ids = HashSet::new();
        for sr in searcher.segment_readers() {
            let pb = sr.fast_fields().u64(crate::fields::SYS_PB)?;
            // Neighbouring documents usually share a block.
            let mut last = None;
            for doc in sr.doc_ids_alive() {
                let block = pb.first(doc);
                if block != last {
                    ids.extend(block);
                    last = block;
                }
            }
        }
        Ok(LiveBlocks { ids })
    }

    pub(crate) fn contains(&self, update_id: u64, local: u32) -> bool {
        self.ids.contains(&make_block_id(update_id, local))
    }

    /// Updates that own at least one live block, sorted.
    pub(crate) fn update_ids(&self) -> Vec<u64> {
        let ids: std::collections::BTreeSet<u64> =
            self.ids.iter().map(|b| split_block_id(*b).0).collect();
        ids.into_iter().collect()
    }
}

/// Simple bounded LRU of decompressed blocks.
pub struct BlockCache {
    map: HashMap<u64, Arc<Vec<u8>>>,
    order: VecDeque<u64>,
    bytes: usize,
    limit: usize,
    hits: u64,
    misses: u64,
}

impl BlockCache {
    pub fn new(limit: usize) -> BlockCache {
        BlockCache {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            limit,
            hits: 0,
            misses: 0,
        }
    }

    fn get(&mut self, id: u64) -> Option<Arc<Vec<u8>>> {
        if let Some(v) = self.map.get(&id) {
            self.hits += 1;
            return Some(v.clone());
        }
        self.misses += 1;
        None
    }

    fn put(&mut self, id: u64, block: Arc<Vec<u8>>) {
        let len = block.len();
        if len > self.limit {
            return;
        }
        self.map.insert(id, block);
        self.order.push_back(id);
        self.bytes += len;
        while self.bytes > self.limit {
            if let Some(evict) = self.order.pop_front() {
                if let Some(b) = self.map.remove(&evict) {
                    self.bytes -= b.len();
                }
            } else {
                break;
            }
        }
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }
}

/// Read side: maps payload files lazily and caches decompressed blocks.
pub struct PayloadStore {
    dir: PathBuf,
    /// Codec per payload update id (from the manifest). Files written before the manifest
    /// recorded codecs, or by collections using the default, are LZ4.
    codecs: Arc<BTreeMap<u64, PayloadCodec>>,
    files: Mutex<HashMap<u64, Arc<PayloadFile>>>,
    pub cache: Mutex<BlockCache>,
}

impl PayloadStore {
    /// Open assuming every payload file is LZ4 (the default codec).
    pub fn open(dir: impl Into<PathBuf>) -> PayloadStore {
        PayloadStore::with_codecs(dir, Arc::new(BTreeMap::new()))
    }

    /// Open with the manifest's codec map.
    pub fn with_codecs(
        dir: impl Into<PathBuf>,
        codecs: Arc<BTreeMap<u64, PayloadCodec>>,
    ) -> PayloadStore {
        PayloadStore {
            dir: dir.into(),
            codecs,
            files: Mutex::new(HashMap::new()),
            cache: Mutex::new(BlockCache::new(BLOCK_CACHE_BYTES)),
        }
    }

    fn codec_for(&self, update_id: u64) -> PayloadCodec {
        self.codecs
            .get(&update_id)
            .copied()
            .unwrap_or(PayloadCodec::Lz4)
    }

    /// Map the files of `update_ids` now, so that they outlive later updates and
    /// compactions. A file that cannot be opened is reported by the fetch that needs it.
    pub(crate) fn pin(&self, update_ids: &[u64]) {
        for id in update_ids {
            let _ = self.file(*id);
        }
    }

    pub(crate) fn file(&self, update_id: u64) -> std::io::Result<Arc<PayloadFile>> {
        let mut files = self.files.lock().unwrap();
        if let Some(f) = files.get(&update_id) {
            return Ok(f.clone());
        }
        let f = Arc::new(PayloadFile::open(
            &self.dir,
            update_id,
            self.codec_for(update_id),
        )?);
        files.insert(update_id, f.clone());
        Ok(f)
    }

    /// Fetch the raw bytes of one record. Touches exactly one payload block.
    pub fn fetch(&self, block_id: u64, off: u32, len: u32) -> std::io::Result<Vec<u8>> {
        let (update_id, local) = split_block_id(block_id);
        let block = {
            let mut cache = self.cache.lock().unwrap();
            match cache.get(block_id) {
                Some(b) => b,
                None => {
                    let f = self.file(update_id)?;
                    let b = Arc::new(f.decompress_block(local)?);
                    cache.put(block_id, b.clone());
                    b
                }
            }
        };
        let start = off as usize;
        let end = start + len as usize;
        if end > block.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "record range outside payload block",
            ));
        }
        Ok(block[start..end].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let pair = |update_id, generation| {
            Some(PayloadName::Pair {
                update_id,
                generation,
            })
        };
        assert_eq!(parse_name("p-000000000001.dat"), pair(1, 0));
        assert_eq!(parse_name("p-000000000012.7.idx"), pair(12, 7));
        assert_eq!(
            parse_name("p-000000000003.current"),
            Some(PayloadName::Pointer { update_id: 3 })
        );
        for tmp in ["p-000000000001.dat.tmp", "p-000000000001.current.tmp"] {
            assert_eq!(parse_name(tmp), Some(PayloadName::Temporary));
        }
        for other in ["notes.txt", "p-x.dat", "p-000000000001.x.dat"] {
            assert_eq!(parse_name(other), None);
        }
    }

    #[test]
    fn dropping_an_update_drops_its_generations_and_pointer() {
        let dir = tempfile::tempdir().unwrap();
        for id in [1, 2] {
            for g in [0, 1] {
                let (dat, idx) = pair_paths(dir.path(), id, g);
                std::fs::write(dat, b"").unwrap();
                std::fs::write(idx, b"").unwrap();
            }
            switch_generation(dir.path(), id, 1).unwrap();
        }
        let names = || {
            let mut v: Vec<String> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        };
        retain_payload_files(dir.path(), &[2]).unwrap();
        assert_eq!(names().len(), 5);
        remove_unpublished_generations(dir.path()).unwrap();
        assert_eq!(
            names(),
            [
                "p-000000000002.1.dat",
                "p-000000000002.1.idx",
                "p-000000000002.current"
            ]
        );
    }
}
