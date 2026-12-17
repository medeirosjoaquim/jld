//! Short, copyable context IDs scoped to one approved project and snapshot.
//!
//! A full reference (`jldref1.…`) is self-contained and stays valid across snapshots, but
//! too long to scan or type. Recall therefore also issues `@a13fc8`-style IDs: the shortest
//! unique prefix (at least six hex characters) of the BLAKE3 digest of the full reference
//! at that snapshot. The project's cache keeps a small ledger of issued IDs so a fresh
//! process can resolve them.
//!
//! Resolution is deliberately strict:
//! * the project comes from `--project` or the current directory and must still be
//!   approved (a forgotten project revokes every short ID with an actionable message);
//! * the ID must match exactly one event issued for the **current** snapshot — an ID from
//!   an older snapshot is reported as stale, never rebound to a different event;
//! * a prefix matching more than one event is rejected as ambiguous with longer prefixes;
//! * the resolved event is opened through the same strict full-reference verifier as
//!   `jld context`, so a changed line is never silently opened as another turn.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::store::Project;
use crate::{Locations, RecallError, Result, canonical_root, write_atomic};

/// Ledger format version.
pub const LEDGER_VERSION: u32 = 1;
/// Minimum number of hex characters displayed for a short ID.
pub const DISPLAY_PREFIX: usize = 6;
/// Minimum number of hex characters accepted when typing a short ID.
pub const MIN_PREFIX: usize = 4;
/// Maximum entries retained in the ledger (current snapshot entries are always kept).
pub const MAX_LEDGER_ENTRIES: usize = 10_000;

/// Full lowercase hex digest of a full reference string.
pub fn digest(reference: &str) -> String {
    blake3::hash(reference.as_bytes()).to_hex().to_string()
}

/// One issued short ID: a reference that existed at a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Full digest (64 hex characters).
    pub digest: String,
    /// Full encoded reference (`jldref1.…`).
    pub reference: String,
    /// Snapshot the reference was issued at.
    pub snapshot: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Ledger {
    version: u32,
    entries: Vec<Entry>,
}

impl Default for Ledger {
    fn default() -> Self {
        Ledger {
            version: LEDGER_VERSION,
            entries: Vec::new(),
        }
    }
}

fn ledger_path(project: &Project) -> PathBuf {
    project.dir.join("short-ids.json")
}

fn load_ledger(project: &Project) -> Result<Ledger> {
    let path = ledger_path(project);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let ledger: Ledger = serde_json::from_slice(&bytes).map_err(|e| {
                RecallError::io(format!(
                    "{}: cannot read short-ID ledger ({e}); run `jld recall` again to rebuild it",
                    path.display()
                ))
            })?;
            if ledger.version != LEDGER_VERSION {
                return Ok(Ledger::default());
            }
            Ok(ledger)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::default()),
        Err(e) => Err(RecallError::io(format!("{}: {e}", path.display()))),
    }
}

fn save_ledger(project: &Project, ledger: &Ledger) -> Result<()> {
    if let Some(dir) = ledger_path(project).parent() {
        crate::create_private_dir_all(dir)?;
    }
    let bytes = serde_json::to_vec_pretty(ledger)?;
    write_atomic(&ledger_path(project), &bytes)?;
    Ok(())
}

/// Exclusive per-project ledger lock so concurrent recall/context writers cannot lose each
/// other's issued short IDs. The lock file is removed with the project's cache directory.
struct LedgerLock {
    file: std::fs::File,
}

impl Drop for LedgerLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            use std::os::unix::io::AsRawFd;
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
        let _ = &self.file;
    }
}

fn lock_ledger(project: &Project) -> Result<LedgerLock> {
    crate::create_private_dir_all(&project.dir)?;
    let path = project.dir.join("short-ids.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| RecallError::io(format!("{}: {e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(RecallError::io(format!(
                "cannot lock {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            )));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = &file;
    }
    Ok(LedgerLock { file })
}

fn valid_ref_text(reference: &str) -> bool {
    reference.starts_with(crate::reference::PREFIX)
}

fn normalize_short(short: &str) -> Result<String> {
    let text = short.trim();
    let body = text.strip_prefix('@').ok_or_else(|| {
        RecallError::usage(format!(
            "{text:?} is not a short ID (expected @ followed by hex characters); use the command printed by `jld recall`"
        ))
    })?;
    if body.len() < MIN_PREFIX || body.len() > 64 || !body.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(RecallError::usage(format!(
            "@{body} is not a valid short ID: use at least {MIN_PREFIX} hex characters from `jld recall` (or the full jldref1.… reference)"
        )));
    }
    Ok(body.to_ascii_lowercase())
}

/// Register references at `snapshot` and return the shortest unique display ID for each.
/// Existing entries for the same snapshot are kept so short IDs from earlier recalls at
/// the same snapshot keep working; entries for older snapshots are retained only long
/// enough to explain that an old ID is stale.
pub fn register(
    project: &Project,
    snapshot: u64,
    references: &[String],
) -> Result<BTreeMap<String, String>> {
    // Unique references to register, preserving deterministic order.
    let mut wanted: BTreeMap<String, String> = BTreeMap::new();
    for reference in references {
        let reference = reference.trim();
        if !valid_ref_text(reference) {
            continue;
        }
        let digest = digest(reference);
        wanted.insert(reference.to_owned(), digest);
    }
    if wanted.is_empty() {
        return Ok(BTreeMap::new());
    }
    let _lock = lock_ledger(project)?;
    let mut ledger = load_ledger(project)?;

    // Deduplicate existing entries.
    let mut seen: BTreeSet<(u64, String, String)> = BTreeSet::new();
    let mut entries: Vec<Entry> = Vec::new();
    for e in ledger.entries.drain(..) {
        if !valid_ref_text(&e.reference) {
            continue;
        }
        let key = (e.snapshot, e.digest.clone(), e.reference.clone());
        if seen.insert(key) {
            entries.push(e);
        }
    }
    for (reference, digest) in &wanted {
        let key = (snapshot, digest.clone(), reference.clone());
        if seen.insert(key) {
            entries.push(Entry {
                digest: digest.clone(),
                reference: reference.clone(),
                snapshot,
            });
        }
    }

    // Display IDs must be unique among the current snapshot's entries.
    let current_digests: Vec<String> = entries
        .iter()
        .filter(|e| e.snapshot == snapshot)
        .map(|e| e.digest.clone())
        .collect();
    let mut out = BTreeMap::new();
    for (reference, digest) in &wanted {
        let mut len = DISPLAY_PREFIX.min(digest.len()).max(1);
        while len < digest.len()
            && current_digests
                .iter()
                .any(|other| other != digest && other.starts_with(&digest[..len]))
        {
            len += 1;
        }
        out.insert(reference.clone(), format!("@{}", &digest[..len]));
    }

    // Keep the newest snapshots; never drop entries of the current snapshot.
    let mut snapshots: Vec<u64> = entries.iter().map(|e| e.snapshot).collect();
    snapshots.sort_unstable();
    snapshots.dedup();
    snapshots.reverse();
    let keep: BTreeSet<u64> = snapshots.into_iter().take(4).collect();
    // 4 snapshots is a small window to explain stale IDs; cap total size too.
    if entries.len() > MAX_LEDGER_ENTRIES {
        entries.sort_by(|a, b| b.snapshot.cmp(&a.snapshot).then(a.digest.cmp(&b.digest)));
        let mut kept = Vec::with_capacity(MAX_LEDGER_ENTRIES);
        for e in entries {
            if e.snapshot == snapshot || kept.len() < MAX_LEDGER_ENTRIES {
                kept.push(e);
            }
        }
        entries = kept;
    } else {
        entries.retain(|e| keep.contains(&e.snapshot));
        entries.sort_by(|a, b| b.snapshot.cmp(&a.snapshot).then(a.digest.cmp(&b.digest)));
    }
    save_ledger(
        project,
        &Ledger {
            version: LEDGER_VERSION,
            entries,
        },
    )?;
    Ok(out)
}

/// Register one reference and return its display ID (convenience for context).
pub fn register_one(project: &Project, snapshot: u64, reference: &str) -> Result<String> {
    let map = register(project, snapshot, &[reference.to_owned()])?;
    map.get(reference)
        .cloned()
        .ok_or_else(|| RecallError::io("cannot assign a short ID to an invalid reference"))
}

/// Resolve a short ID against the approved project and its current snapshot.
pub fn resolve_in_project(project: &Project, snapshot: u64, short: &str) -> Result<String> {
    let prefix = normalize_short(short)?;
    let ledger = load_ledger(project)?;
    if ledger.entries.is_empty() {
        return Err(RecallError::unavailable(format!(
            "no short IDs have been issued for project {} yet; run `jld recall` first (or use the full jldref1.… reference)",
            project.name()
        )));
    }
    let matching: Vec<&Entry> = ledger
        .entries
        .iter()
        .filter(|e| e.digest.starts_with(&prefix))
        .collect();
    let current: Vec<&Entry> = matching
        .iter()
        .copied()
        .filter(|e| e.snapshot == snapshot)
        .collect();
    let stale: Vec<&Entry> = matching
        .iter()
        .copied()
        .filter(|e| e.snapshot != snapshot)
        .collect();

    if !stale.is_empty() && !current.is_empty() {
        let mut snapshots: Vec<u64> = stale.iter().map(|e| e.snapshot).collect();
        snapshots.sort_unstable();
        snapshots.dedup();
        return Err(RecallError::unavailable(format!(
            "short ID @{prefix} collides with an entry from an older snapshot ({}), while the current snapshot {snapshot} has a different event with the same prefix; it is stale and was NOT rebound. Run `jld recall` again to get current commands, or use the full jldref1.… reference from the snapshot that issued it",
            snapshots
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
                .join(" / ")
        )));
    }
    if current.len() == 1 {
        return Ok(current[0].reference.clone());
    }
    if current.len() > 1 {
        // Deduplicate identical references (same event registered twice).
        let mut distinct: Vec<&Entry> = Vec::new();
        for e in &current {
            if !distinct.iter().any(|d| d.reference == e.reference) {
                distinct.push(e);
            }
        }
        if distinct.len() == 1 {
            return Ok(distinct[0].reference.clone());
        }
        let mut parts = Vec::new();
        for e in distinct.iter().take(4) {
            let longer = next_unique_prefix(&prefix, &e.digest, &current);
            let who = crate::reference::Reference::decode(&e.reference)
                .map(|r| format!("{}:{} ({})", r.src, r.line, r.sess))
                .unwrap_or_else(|| "unknown location".to_owned());
            parts.push(format!("@{longer} {who}"));
        }
        return Err(RecallError::usage(format!(
            "short ID @{prefix} is ambiguous: it matches {} events in project {} at snapshot {snapshot} ({}){}; use a longer prefix or the full jldref1.… reference from `jld recall --json`",
            distinct.len(),
            project.name(),
            parts.join(", "),
            if distinct.len() > 4 { ", …" } else { "" }
        )));
    }
    if let Some(_e) = stale.iter().max_by_key(|e| e.snapshot) {
        let mut snapshots: Vec<u64> = stale.iter().map(|e| e.snapshot).collect();
        snapshots.sort_unstable();
        snapshots.dedup();
        return Err(RecallError::unavailable(format!(
            "short ID @{prefix} is stale: it was issued at snapshot {}, but the current snapshot is {snapshot}; sources may have changed since `jld recall` printed it. Run `jld recall` again to get current commands, or use the full jldref1.… reference (still valid for the same event)",
            snapshots
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
                .join(" / ")
        )));
    }
    Err(RecallError::unavailable(format!(
        "no event with short ID @{prefix} exists in project {} at snapshot {snapshot}; short IDs are scoped to one snapshot — run `jld recall` again to list current results (or use the full jldref1.… reference)",
        project.name()
    )))
}

/// Resolve a short ID from the CLI: the project comes from `--project` or the cwd and
/// must be approved.
pub fn resolve(locs: &Locations, project_root: &Path, short: &str) -> Result<String> {
    let root = canonical_root(project_root)?;
    let project = Project::open_root(locs, &root)?.ok_or_else(|| {
        RecallError::unavailable(format!(
            "project {} is not approved (revoked or forgotten); short IDs only resolve inside an approved project — re-approve it with `jld project add --project {}` and run `jld recall` again",
            root.display(),
            root.display()
        ))
    })?;
    let state = project.load_state()?;
    let collection = project.open_collection(&state)?.ok_or_else(|| {
        RecallError::unavailable(
            "no snapshot yet; run `jld recall` first to get a short context command",
        )
    })?;
    let snapshot = collection.snapshot().map_err(RecallError::from)?;
    let current = snapshot.manifest().update_id;
    let reference = resolve_in_project(&project, current, short)?;
    // Never resolve an ID belonging to a different project key.
    if let Some(parsed) = crate::reference::Reference::decode(&reference)
        && parsed.p != project.key
    {
        return Err(RecallError::unavailable(format!(
            "short ID {short} belongs to another project; run `jld context` from that project or use its full reference"
        )));
    }
    Ok(reference)
}

fn next_unique_prefix(prefix: &str, digest: &str, entries: &[&Entry]) -> String {
    let mut len = prefix.len();
    while len < digest.len() {
        let p = &digest[..len];
        let count = entries
            .iter()
            .filter(|e| e.digest.starts_with(p))
            .map(|e| e.reference.as_str())
            .collect::<BTreeSet<_>>()
            .len();
        if count <= 1 {
            break;
        }
        len += 1;
    }
    digest[..len.min(digest.len())].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProjectConfig, SourceConfig};

    fn setup() -> (tempfile::TempDir, Locations, Project) {
        let td = tempfile::tempdir().unwrap();
        let locs = Locations::with_dirs(td.path().join("config"), td.path().join("cache"));
        let root = td.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let project = Project::create(
            &locs,
            ProjectConfig {
                root,
                created: 0,
                budget_bytes: 0,
                cutoff_ms: 0,
                sources: vec![SourceConfig::new("pi", td.path().join("src"), "pi")],
                excluded_sources: Vec::new(),
            },
        )
        .unwrap();
        (td, locs, project)
    }

    fn fake_ref(key: &str, line: u64) -> String {
        crate::reference::Reference {
            v: 1,
            p: key.to_owned(),
            i: format!("i-{line}"),
            s: 1,
            src: "pi".to_owned(),
            line,
            sess: "s".to_owned(),
            e: format!("e-{line}"),
        }
        .encode()
    }

    #[test]
    fn prefixes_are_unique_and_ambiguous_prefixes_are_rejected() {
        let (_td, _locs, project) = setup();
        // Build references until two share a 6-char prefix, then register both.
        let mut by_prefix: BTreeMap<String, String> = BTreeMap::new();
        let mut a: Option<String> = None;
        let mut b: Option<String> = None;
        for i in 0..200_000u64 {
            let r = fake_ref(&project.key, i);
            let d = digest(&r);
            let p = d[..DISPLAY_PREFIX].to_owned();
            if let Some(prev) = by_prefix.get(&p) {
                a = Some(prev.clone());
                b = Some(r);
                break;
            }
            by_prefix.insert(p, r);
        }
        let (a, b) = (a.expect("collision"), b.expect("collision"));
        let ids = register(&project, 7, &[a.clone(), b.clone()]).unwrap();
        let ida = ids.get(&a).unwrap();
        let idb = ids.get(&b).unwrap();
        assert_ne!(ida, idb);
        assert!(ida.len() > DISPLAY_PREFIX + 1, "{ida}");
        assert_eq!(resolve_in_project(&project, 7, ida).unwrap(), a);
        assert_eq!(resolve_in_project(&project, 7, idb).unwrap(), b);
        // The shared six-char prefix is ambiguous and names longer candidates.
        let prefix = format!("@{}", digest(&a)[..DISPLAY_PREFIX].to_owned());
        let err = resolve_in_project(&project, 7, &prefix).unwrap_err();
        assert!(err.message.contains("ambiguous"), "{}", err.message);
        assert!(err.message.contains("longer"), "{}", err.message);
        // A stale snapshot rejects the ID instead of another turn.
        let err = resolve_in_project(&project, 8, ida).unwrap_err();
        assert!(err.message.contains("stale"), "{}", err.message);
    }

    #[test]
    fn cross_snapshot_prefix_collision_never_opens_current_event() {
        let (_td, _locs, project) = setup();
        let mut by_prefix: BTreeMap<String, String> = BTreeMap::new();
        let mut pair: Option<(String, String)> = None;
        for i in 0..200_000u64 {
            let r = fake_ref(&project.key, 500_000 + i);
            let d = digest(&r);
            let p = d[..DISPLAY_PREFIX].to_owned();
            if let Some(prev) = by_prefix.get(&p) {
                pair = Some((prev.clone(), r));
                break;
            }
            by_prefix.insert(p, r);
        }
        let (old_ref, new_ref) = pair.expect("deterministic six-hex collision");
        let old_id =
            register(&project, 1, std::slice::from_ref(&old_ref)).unwrap()[&old_ref].clone();
        let new_id =
            register(&project, 2, std::slice::from_ref(&new_ref)).unwrap()[&new_ref].clone();
        assert_eq!(
            old_id, new_id,
            "the collision fixture must share the printed prefix"
        );
        let err = resolve_in_project(&project, 2, &old_id).unwrap_err();
        assert!(
            err.message.contains("stale") || err.message.contains("ambiguous"),
            "a copied ID colliding with a later snapshot must not open the wrong turn: {}",
            err.message
        );
    }

    #[test]
    fn ledger_eviction_and_project_removal_reject_old_ids_without_wrong_turns() {
        let (_td, _locs, project) = setup();
        let mut ids = Vec::new();
        for snapshot in 1..=6u64 {
            let r = fake_ref(&project.key, 700_000 + snapshot);
            let id = register(&project, snapshot, std::slice::from_ref(&r)).unwrap()[&r].clone();
            ids.push((snapshot, id));
        }
        let (_, old_id) = &ids[0];
        let (current_snapshot, current_id) = &ids[5];
        assert_eq!(
            resolve_in_project(&project, *current_snapshot, current_id).unwrap(),
            fake_ref(&project.key, 700_000 + *current_snapshot)
        );
        let err = resolve_in_project(&project, *current_snapshot, old_id).unwrap_err();
        assert!(
            err.message.contains("stale") || err.message.contains("exists in project"),
            "evicted ID: {}",
            err.message
        );
        // Also clear old entries by touching an evicted snapshot's prefix after removal.
        project.forget().unwrap();
        let err = resolve_in_project(&project, *current_snapshot, current_id).unwrap_err();
        assert!(
            err.message.contains("no short IDs"),
            "after project removal: {}",
            err.message
        );
    }

    #[test]
    fn concurrent_writers_keep_every_short_id_and_lock_contention_is_serialized() {
        let (_td, _locs, project) = setup();
        let threads = 6usize;
        let rounds = 25usize;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(threads));
        let mut handles = Vec::new();
        for t in 0..threads {
            let project = project.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                for round in 0..rounds {
                    barrier.wait();
                    let reference = fake_ref(&project.key, 900_000 + (t * rounds + round) as u64);
                    register(&project, 1, &[reference]).unwrap();
                    barrier.wait();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        for t in 0..threads {
            for round in 0..rounds {
                let i = (t * rounds + round) as u64;
                let reference = fake_ref(&project.key, 900_000 + i);
                let digest = digest(&reference);
                let id = format!("@{}", &digest[..12]);
                assert_eq!(
                    resolve_in_project(&project, 1, &id)
                        .unwrap_or_else(|e| panic!("lost short ID for {i}: {}", e.message)),
                    reference
                );
            }
        }
    }

    #[test]
    fn bad_short_ids_are_usage_errors() {
        let (_td, _locs, project) = setup();
        for bad in ["@", "@ab", "@xyz123", "abc"] {
            let err = resolve_in_project(&project, 1, bad).unwrap_err();
            assert_eq!(
                err.kind,
                jld_core::error::ErrorKind::Usage,
                "{bad}: {err:?}"
            );
        }
    }
}
