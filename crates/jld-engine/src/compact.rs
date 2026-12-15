//! Compaction outside the query path (JLD.SPEC.MD §4 "Update and recovery").
//!
//! Updates only ever add: a replaced or removed file leaves deleted documents in old
//! segments and its blocks in old payload files. [`run`] takes both back in two steps. Each
//! one publishes through a single atomic rename, so a crash at any point leaves a complete
//! snapshot, and running it again finishes the job:
//!
//! 1. **Segment merge.** All segments are merged into one. Tantivy switches `meta.json`
//!    only once the merged segment is durable. The commit payload naming the manifest is
//!    carried over verbatim: the snapshot stays the same one, in fewer segments.
//! 2. **Payload reclamation.** Payload files holding a block that no live record refers to
//!    are rewritten as a new generation and published by switching a pointer file (see
//!    [`crate::payload`]). Block ids, and with them all document columns, stay valid.
//!
//! No record is re-indexed, so IDs and filter results are preserved by construction. BM25
//! scores can change when documents are purged, because deleted documents count towards
//! Tantivy's collection statistics until then.
//!
//! The caller holds the collection's writer lock. Concurrent readers are unaffected: an open
//! [`crate::Snapshot`] has every file it needs mapped.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use tantivy::index::{SegmentId, SegmentMeta};
use tantivy::merge_policy::NoMergePolicy;
use tantivy::{Index, IndexWriter, TantivyDocument};

use crate::manifest::{Manifest, ManifestStore, sync_dir};
use crate::payload::{self, LiveBlocks, PayloadStore};
use crate::writer::failpoint;
use crate::{Collection, EngineError, Result, dir_size, fields};

/// The writer indexes nothing here, so give it the smallest budget Tantivy accepts.
const WRITER_BUDGET_BYTES: usize = 16 * 1024 * 1024;

/// Summary of one compaction.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct CompactReport {
    pub segments_before: usize,
    pub segments_after: usize,
    /// Deleted documents physically removed from the index.
    pub deleted_docs_purged: u64,
    pub payload_files_rewritten: u64,
    /// Reduction of the index directory (0 if it grew).
    pub index_bytes_reclaimed: u64,
    /// Reduction of the payload directory (0 if it grew).
    pub payload_bytes_reclaimed: u64,
    pub elapsed: Duration,
}

pub(crate) fn run(coll: &Collection) -> Result<CompactReport> {
    let start = Instant::now();
    let index_dir = coll.gen_dir().join("index");
    let payload_dir = coll.gen_dir().join("payload");
    let index_bytes = dir_size(&index_dir);
    let payload_bytes = dir_size(&payload_dir);

    let index = Index::open_in_dir(&index_dir)?;
    fields::register_tokenizer(&index);
    let commit = index.load_metas()?.payload.ok_or_else(|| {
        EngineError::Unavailable("no committed snapshot; run `jld update`".into())
    })?;
    let manifests = ManifestStore::new(coll.gen_dir().join("manifests"));
    let manifest = crate::load_manifest_for_payload(&commit, &manifests)?;

    let mut report = CompactReport::default();
    merge_segments(&index, &index_dir, &commit, &mut report)?;

    // The previous manifest stays, as after an update: a reader may be about to load it.
    manifests.retain(&[manifest.update_id, manifest.update_id.saturating_sub(1)])?;
    reclaim_payload(&index, &payload_dir, &manifest, &mut report)?;

    report.index_bytes_reclaimed = index_bytes.saturating_sub(dir_size(&index_dir));
    report.payload_bytes_reclaimed = payload_bytes.saturating_sub(dir_size(&payload_dir));
    report.elapsed = start.elapsed();
    Ok(report)
}

// ---------------------------------------------------------------------------
// Segments
// ---------------------------------------------------------------------------

fn merge_segments(
    index: &Index,
    index_dir: &Path,
    commit: &str,
    report: &mut CompactReport,
) -> Result<()> {
    let segments = index.searchable_segment_metas()?;
    let deleted: u64 = segments
        .iter()
        .map(|s| u64::from(s.num_deleted_docs()))
        .sum();
    remove_stray_temporaries(index_dir)?;
    report.segments_before = segments.len();
    report.segments_after = segments.len();

    if segments.len() > 1 || deleted > 0 {
        let ids: Vec<_> = segments.iter().map(|s| s.id()).collect();
        // Tantivy deletes a segment's files only when its metadata is dropped everywhere.
        drop(segments);
        let mut writer = open_writer(index)?;
        writer.merge(&ids).wait()?;
        // A commit without a payload would cut the snapshot off from its manifest.
        let mut prepared = writer.prepare_commit()?;
        prepared.set_payload(commit);
        prepared.commit()?;
        writer.garbage_collect_files().wait()?;
        writer.wait_merging_threads()?;
        report.segments_after = index.searchable_segment_ids()?.len();
        report.deleted_docs_purged = deleted;
    } else if has_stray_segment_files(index, index_dir)? {
        // An earlier compaction was interrupted between publishing and cleaning up.
        drop(segments);
        let writer = open_writer(index)?;
        writer.garbage_collect_files().wait()?;
        writer.wait_merging_threads()?;
    }
    // Reclaiming payload relies on the deletions recorded in this commit, so it must not be
    // undone by a power loss afterwards.
    sync_dir(index_dir)?;
    Ok(())
}

/// Segments holding less than this fraction of the live documents are merged together
/// after every update.
pub const SMALL_SEGMENT_FRACTION: f64 = 0.10;
/// Upper bound on the documents one merge may rewrite, as a fraction of the live documents.
/// Bounds merge memory and time on behalf of future updates.
pub const MERGE_GROUP_FRACTION: f64 = 0.125;
/// Maximum number of segments merged in one operation.
pub const MERGE_MAX_WAY: usize = 16;
/// Upper bound on the input bytes one merge may take, so merge memory stays bounded
/// however large the collection grows (the document fraction alone would scale with it).
pub const MERGE_GROUP_BYTES: u64 = 96 << 20;
/// Merges scheduled concurrently per round (each runs on its own thread).
pub const MERGE_PARALLELISM: usize = 4;
/// Safety bound on rounds per update.
pub const MERGE_MAX_ROUNDS: usize = 4;

/// Post-update merge. All "small" segments — those below [`SMALL_SEGMENT_FRACTION`] of the
/// live documents, plus any segment carrying deletes — are merged in bounded groups (at
/// most [`MERGE_MAX_WAY`] segments and [`MERGE_GROUP_FRACTION`] of the documents per merge,
/// up to [`MERGE_PARALLELISM`] at a time), then published with one commit carrying the
/// update's payload. Runs after the update's commit so every publication is consistent
/// with the commit payload; Tantivy's own background policy stays disabled for that
/// reason. Returns seconds spent.
pub(crate) fn merge_small(index: &Index, index_dir: &Path, commit: &str) -> Result<f64> {
    let start = Instant::now();
    for _round in 0..MERGE_MAX_ROUNDS {
        let segments = index.searchable_segment_metas()?;
        let total: u64 = segments.iter().map(|s| u64::from(s.num_docs())).sum();
        let threshold = (total as f64 * SMALL_SEGMENT_FRACTION) as u64;
        let cap = (total as f64 * MERGE_GROUP_FRACTION) as u64;
        let mut candidates: Vec<(SegmentId, u64)> = segments
            .iter()
            .filter(|s| u64::from(s.num_docs()) < threshold || s.has_deletes())
            .map(|s| (s.id(), u64::from(s.num_docs())))
            .collect();
        candidates.sort_by_key(|c| c.1);
        let sizes = segment_byte_sizes(index_dir, &segments)?;
        let candidates: Vec<(SegmentId, u64, u64)> = candidates
            .into_iter()
            .map(|(id, docs)| (id, docs, sizes.get(&id).copied().unwrap_or(0)))
            .collect();
        let mut groups = plan_groups(&candidates, cap);
        // A single-segment merge only makes sense to purge its deletes.
        groups.retain(|g| {
            g.len() >= 2
                || segments
                    .iter()
                    .any(|s| g.contains(&s.id()) && s.has_deletes())
        });
        if groups.is_empty() {
            break;
        }
        drop(segments);
        let mut writer = index.writer_with_num_threads::<TantivyDocument>(
            MERGE_PARALLELISM,
            MERGE_PARALLELISM * 16 * 1024 * 1024 + 1,
        )?;
        writer.set_merge_policy(Box::new(NoMergePolicy));
        let mut pending = Vec::new();
        for g in &groups {
            let fut = writer.merge(g);
            pending.push(fut);
            if pending.len() >= MERGE_PARALLELISM {
                pending.remove(0).wait()?;
            }
        }
        for f in pending {
            f.wait()?;
        }
        let mut prepared = writer.prepare_commit()?;
        prepared.set_payload(commit);
        prepared.commit()?;
        writer.garbage_collect_files().wait()?;
        writer.wait_merging_threads()?;
        sync_dir(index_dir)?;
    }
    Ok(start.elapsed().as_secs_f64())
}

/// Group merge candidates (smallest first) so that no merge takes more than
/// [`MERGE_MAX_WAY`] segments, `cap` documents or [`MERGE_GROUP_BYTES`] of input.
fn plan_groups(candidates: &[(SegmentId, u64, u64)], cap: u64) -> Vec<Vec<SegmentId>> {
    let mut groups: Vec<Vec<SegmentId>> = Vec::new();
    let mut current: Vec<SegmentId> = Vec::new();
    let mut current_docs = 0u64;
    let mut current_bytes = 0u64;
    for (id, docs, bytes) in candidates {
        if !current.is_empty()
            && (current.len() == MERGE_MAX_WAY
                || current_docs + docs > cap
                || current_bytes + bytes > MERGE_GROUP_BYTES)
        {
            groups.push(std::mem::take(&mut current));
            current_docs = 0;
            current_bytes = 0;
        }
        current.push(*id);
        current_docs += docs;
        current_bytes += bytes;
    }
    if !current.is_empty() {
        groups.push(current);
    }
    groups
}

/// On-disk bytes of each segment (all of its files in `index_dir`), by id.
fn segment_byte_sizes(
    index_dir: &Path,
    segments: &[SegmentMeta],
) -> Result<HashMap<SegmentId, u64>> {
    let mut sizes: HashMap<SegmentId, u64> = segments.iter().map(|s| (s.id(), 0)).collect();
    for entry in std::fs::read_dir(index_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".tmp") {
            continue;
        }
        for s in segments {
            if name.starts_with(&s.id().uuid_string()) {
                *sizes.entry(s.id()).or_default() += entry.metadata().map(|m| m.len()).unwrap_or(0);
                break;
            }
        }
    }
    Ok(sizes)
}

fn open_writer(index: &Index) -> Result<IndexWriter> {
    let writer = index.writer_with_num_threads::<TantivyDocument>(1, WRITER_BUDGET_BYTES)?;
    // A background merge would compete with ours for the same segments.
    writer.set_merge_policy(Box::new(NoMergePolicy));
    Ok(writer)
}

/// Tantivy replaces `meta.json` and `.managed.json` through `.tmpXXXXXX` files. A process
/// that exits during such a write leaves one behind, and Tantivy's garbage collection does
/// not know about it. Nobody else writes here while we hold the collection's writer lock.
fn remove_stray_temporaries(index_dir: &Path) -> Result<()> {
    for e in std::fs::read_dir(index_dir)? {
        let e = e?;
        if e.file_name().to_string_lossy().starts_with(".tmp") {
            std::fs::remove_file(e.path())?;
        }
    }
    Ok(())
}

/// Whether the index directory holds files (`<segment uuid>.<ext>`) of unpublished segments.
fn has_stray_segment_files(index: &Index, index_dir: &Path) -> Result<bool> {
    let live: HashSet<String> = index
        .searchable_segment_ids()?
        .iter()
        .map(|id| id.uuid_string())
        .collect();
    for e in std::fs::read_dir(index_dir)? {
        let name = e?.file_name();
        let stem = name.to_str().and_then(|n| n.split('.').next());
        if let Some(stem) = stem
            && stem.len() == 32
            && stem.bytes().all(|b| b.is_ascii_hexdigit())
            && !live.contains(stem)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

// ---------------------------------------------------------------------------
// Payload
// ---------------------------------------------------------------------------

fn reclaim_payload(
    index: &Index,
    dir: &Path,
    manifest: &Manifest,
    report: &mut CompactReport,
) -> Result<()> {
    let reader = index
        .reader_builder()
        .reload_policy(tantivy::ReloadPolicy::Manual)
        .try_into()?;
    let live = LiveBlocks::scan(&reader.searcher())?;
    if let Some(id) = live
        .update_ids()
        .iter()
        .find(|id| !manifest.payload_updates.contains(id))
    {
        return Err(EngineError::Corruption(format!(
            "live records refer to payload file {id}, which the manifest does not list"
        )));
    }

    // Garbage first: it may be what is filling the disk.
    payload::retain_payload_files(dir, &manifest.payload_updates)?;
    payload::remove_unpublished_generations(dir)?;

    // Compaction copies compressed byte ranges verbatim, so the codec only matters for
    // opening the files; pass the manifest's map so it is still recorded correctly.
    let store =
        PayloadStore::with_codecs(dir, std::sync::Arc::new(manifest.payload_codecs.clone()));
    for &id in &manifest.payload_updates {
        let file = store.file(id)?;
        let is_live = |local| live.contains(id, local);
        if file.live_dead_bytes(is_live).1 == 0 {
            continue;
        }
        let old = file.generation();
        let new = old + 1;
        let staged = file
            .write_compacted(dir, id, new, is_live)
            .map_err(EngineError::from)
            .and_then(|()| failpoint("payload_switch"));
        if let Err(e) = staged {
            // Not published, so safe to delete. Do not sit on the space after ENOSPC.
            let _ = payload::remove_generation(dir, id, new);
            return Err(e);
        }
        payload::switch_generation(dir, id, new)?;
        payload::remove_generation(dir, id, old)?;
        report.payload_files_rewritten += 1;
    }
    Ok(())
}

#[cfg(test)]
mod merge_plan_tests {
    use super::*;

    fn sid(i: usize) -> SegmentId {
        SegmentId::from_uuid_string(&uuid::Uuid::from_u128(i as u128).to_string()).unwrap()
    }

    fn ids(n: usize) -> Vec<(SegmentId, u64, u64)> {
        (0..n).map(|i| (sid(i), 60_000, 6 << 20)).collect()
    }

    #[test]
    fn byte_cap_binds_when_the_fraction_does_not() {
        // 1,650 flush segments of a 100M-record build: 6 MiB each, 0.06 % of the documents.
        let c = ids(1_650);
        let cap = (100_000_000_f64 * MERGE_GROUP_FRACTION) as u64;
        let groups = plan_groups(&c, cap);
        // 16-way merges stop at the byte cap first (16 × 6 MiB = 96 MiB): 16 per group.
        assert!(groups.iter().all(|g| g.len() <= 16));
        assert_eq!(groups.len(), 104); // ceil(1650 / 16)
        // Ten 9.6 MiB-doc / 96 MiB segments: each alone exceeds nothing, but any pair does,
        // so no merge is planned (the single-segment merge without deletes is dropped later).
        let big: Vec<_> = (0..10)
            .map(|i| (sid(10_000 + i), 9_600_000, MERGE_GROUP_BYTES))
            .collect();
        assert!(
            plan_groups(&big, cap).iter().all(|g| g.len() == 1),
            "each big segment is its own group"
        );
        let groups = plan_groups(&big[..1], cap);
        assert_eq!(groups.len(), 1);
    }

    #[test]
    fn way_and_doc_caps_still_apply() {
        let c = ids(40);
        let groups = plan_groups(&c, u64::MAX);
        assert_eq!(
            groups.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![16, 16, 8]
        );
        let groups = plan_groups(&c, 100_000); // cap below two segments → one per group
        assert_eq!(groups.len(), 40);
    }
}
