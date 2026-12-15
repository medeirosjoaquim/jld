# Brief E — Compaction outside the query path (engine `compact.rs`, `jld compact`)

Work in the git worktree **`/home/joaquim/dojo/JLD-work/agent-e`** (branch `agent-e`).
`export PATH="$HOME/.cargo/bin:$PATH"` before any cargo command. Do not touch any other
worktree. When done, commit on the branch:
`git -c user.name=agent-e -c user.email=agent@local commit -am "Compaction: jld compact, dead-block reclamation, status counters"`.

## Why

JLD.SPEC.MD §4: *"Compact segments outside the query path. Track deleted fraction, segment
count and disk usage. Compaction must preserve live IDs and filter results. Test
interrupted merges and disk exhaustion."* And §2: *"Deletion from the live view does not
guarantee immediate erasure from old segments."* — compaction is where that erasure and
space reclamation happen.

Read first: `/home/joaquim/dojo/qmd/JLD.SPEC.MD` §4, then
`crates/jld-engine/src/{lib.rs,payload.rs,manifest.rs,reader.rs,writer.rs}` and
`crates/jld-engine/tests/workflow.rs` (how collections are driven), then
`crates/jld-cli/src/{main.rs,cmds.rs,output.rs}` (clap structure, status output).

## What exists

* Tantivy deletes are term deletes (`__filegen`); its `LogMergePolicy` merges in the
  background **only while a writer exists** (during `update`). Between updates nothing
  merges, so a collection that has seen many replacements keeps many small segments with
  deleted documents.
* Payload files (`payload/p-<update_id>.dat` + `.idx`, see `payload.rs` module docs) are
  immutable; a replaced file's blocks stay forever because *other* files' records from the
  same update still live in the same file (`FileEntry.payload_updates` / `Manifest.payload_updates`
  only drop whole files).
* `Collection::status()` reports `segments` and disk bytes, but not deleted docs or dead payload.

## Deliverables

### 1. Engine: `crates/jld-engine/src/compact.rs` (new) + `Collection::compact(&self) -> Result<CompactReport>`

Takes the collection writer lock (`self.take_writer_lock()`, already a private helper in
`lib.rs`; make it `pub(crate)` if needed). Two independent steps, each crash-safe:

**(a) Segment merge.** Open the index (`Index::open_in_dir`), register the tokenizer
(`fields::register_tokenizer`), create a writer, merge **all** searchable segments into
one (`index.searchable_segment_ids()` → `IndexWriter::merge(&ids)?.wait()`), then
**publish with the manifest pointer preserved**: a plain `commit()` would drop the commit
payload (`"<update_id>:<digest>"`) that `Snapshot::open` uses to find the manifest — use
`prepare_commit()` → `set_payload(<the exact payload string currently in `meta.json`>)`
→ `commit()`, then `writer.garbage_collect_files().wait()`. Skip entirely when there is
one segment with no deletes.

**(b) Payload dead-block reclamation.** Compute the set of live block ids by scanning the
`__pb` column of every segment for **alive** documents only (`SegmentReader::alive_bitset()`
/ `is_alive(doc)`; deleted docs' blocks are dead). For each payload file that contains at
least one dead block, rewrite it keeping only live blocks **verbatim** (copy the
compressed byte ranges, no re-compression) and rewrite the `.idx` accordingly — same
number of index entries (dead entries become `raw=0, off=<end>, comp=0`) so every block id
keeps resolving, live records keep their `(block, off, len)` columns, and **no document is
re-indexed: IDs are preserved by construction**.

Crash safety for (b) is the subtle part. Renaming `.dat` and `.idx` separately is not
atomic; a reader opening between the two renames would see mismatched files. Use a
pointer scheme (or an equally safe one of your design, but document why it is safe):
write the compacted pair under a new generation suffix `p-<id>.<gen>.dat/.idx`, fsync
both, then atomically switch a small pointer file `p-<id>.current` (write `.tmp`, fsync,
rename, fsync dir) from `<gen-1>` to `<gen>`; delete the old generation files afterwards
(pinned readers keep their mmaps on Linux). `PayloadStore::file(update_id)` reads the
pointer (falling back to the unsuffixed legacy names when it is absent). An interrupted
compaction leaves stray `.tmp`/newer-gen files that are ignored by readers and removed by
the next compaction. Add a `failpoint("payload_switch")?`-style hook (see
`writer::failpoint`, reuse it) just before each pointer switch so the crash tests can
interrupt it.

Track in `Manifest` (optional fields with `#[serde(default)]` so old manifests load):
`compacted_payload: BTreeMap<u64, u64>` (update_id → live bytes after reclamation) or
whatever you need so `status` can report dead bytes without re-scanning. If you store
nothing, compute dead bytes in `status` by scanning (10M docs ≈ 10 ms, acceptable).

### 2. `Status` additions (in `lib.rs`)

`deleted_docs: u64`, `deleted_fraction: f32` (0.0–1.0, `num_deleted_docs / max_doc` summed
over segments), `payload_dead_bytes: u64`, `payload_live_bytes: u64`, `payload_files: u64`.
Keep `Status` serializable (`--json`).

### 3. CLI: `jld compact -c NAME [--json]`

Human summary on stderr like
`compact: segments 9 → 1 (123,456 deleted docs purged), payload 2 files rewritten, 1.2 GiB reclaimed, 0.8 s`;
`--json` → `CompactReport` on stdout. Add the new status fields to `jld status` output
(`deleted docs`, `deleted fraction`, `payload dead bytes`, `payload files`).

### 4. Tests: `crates/jld-engine/tests/compaction.rs` (new)

1. **Forced merge with tied scores preserves order and IDs (§5).** Index three files in
   three separate updates (→ several segments) whose records all contain the same term with
   identical field lengths (ties everywhere), plus a keyword and an integer field. Record
   the ordered `(id, path, line)` of a text search with `k = 50` and of a filter-only
   search, and `count` for several filters. Run `compact`. Assert identical ordering, the
   same IDs resolve via `get` to the same raw bytes, the same counts, `status.segments`
   decreased (or equals 1), and `num_docs` unchanged.
2. **Replaced files leave dead blocks; compaction reclaims them.** Replace a file three
   times (different content each time, backdate mtimes with an `age()` helper like in
   `tests/workflow.rs`). After the updates assert `status().payload_dead_bytes > 0` and
   `deleted_docs > 0`; `compact` → `payload_dead_bytes == 0`, deleted docs 0, disk
   `payload_bytes` dropped, every live ID from before still resolves byte-identically,
   every old-generation ID is `None`, and a `jld-ref`-free full-text + filter sweep returns
   the same results as before compaction.
3. **Interrupted compaction.** Create strays in `payload/`: `p-000000000001.dat.tmp`,
   `p-000000000001.7.dat`/`.idx` without a pointer, and a pointer-less orphan manifest in
   `manifests/` (e.g. `m-000000000999.json`). Open a snapshot → search and `get` still
   work. Run `compact` → strays are gone (orphan manifests too), results unchanged. Also
   set `JLD_FAILPOINT=error@payload_switch` in a child-safe way (the failpoint helper
   reads the env var on each call; the test can set it with `unsafe { std::env::set_var }`
   since the test is single-threaded, or use `error@…` which returns `Err` instead of
   exiting): compaction returns `Err`, the snapshot is still complete and queryable, and a
   retry without the failpoint succeeds.
4. **Disk exhaustion.** `chmod 0o500` the collection's `payload/` directory (we own it,
   no root needed) → `compact` returns `EngineError::Io`; the snapshot is still complete;
   restore `0o700` → `compact` succeeds. Same for the index directory with a merge
   pending: the merge fails, the old segments are still searchable (Tantivy keeps
   uncommitted merges out of `meta.json`).
5. **Pinned readers survive compaction.** Open a `Snapshot`, run `compact` (which rewrites
   payload files and deletes old generations), then fetch records through the *old*
   snapshot — still correct (Linux keeps the inode alive for the mapping).

### Files you may change

`crates/jld-engine/src/compact.rs` (new), `lib.rs` (Status fields, `compact()`,
`pub mod compact;`), `payload.rs` (pointer-aware `PayloadStore::file`, rewrite helpers),
`manifest.rs` (optional tracking fields), `reader.rs` only if the payload store API
changes, `crates/jld-cli/src/{main.rs,cmds.rs,output.rs}` (compact command, status lines),
`crates/jld-cli/tests/cli.rs` only to add a compact lifecycle test, and the new test file.

Do **not** edit `writer.rs` (another agent owns it on branch `agent-d`) except for the
single `pub(crate)` visibility tweak if you need `failpoint`. Do not run `cargo fmt --all`.

## When done

Reply with: test summary lines for `cargo test -p jld-engine` and `cargo test -p jld-cli`,
the `jld compact` help text, and the crash-safety argument for your payload rewrite in two
or three sentences.
