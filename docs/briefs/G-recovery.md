# Brief G — Recovery / crash-consistency tests (§5) and CI

Work in the git worktree **`/home/joaquim/dojo/JLD-work/agent-g`** (branch `agent-g`).
`export PATH="$HOME/.cargo/bin:$PATH"` before any cargo command. Do not touch any other
worktree. When done, commit on the branch:
`git -c user.name=agent-g -c user.email=agent@local commit -am "Recovery tests: crash points, failed traversal, rotation, shrink, concurrent readers; CI workflow"`.

Read first: `/home/joaquim/dojo/qmd/JLD.SPEC.MD` §4 "Update and recovery" and the §5 table;
`crates/jld-engine/src/writer.rs` (the commit protocol at the end of `Updater::run` and the
`failpoint` helper with its doc comment), `crates/jld-engine/src/lib.rs` (generations,
`CURRENT`, `take_writer_lock`), `crates/jld-engine/src/payload.rs` + `manifest.rs` (staging
files: `*.tmp`, `m-<id>.json`), and the existing tests
`crates/jld-engine/tests/workflow.rs` and `crates/jld-cli/tests/cli.rs` for helpers and style.

## The crash-injection hook

`JLD_FAILPOINT="abort@<point>"` makes the process `exit(99)` **without running destructors**
at that point (a faithful kill — no cleanup, staging files left behind);
`"error@<point>"` returns an `Err` instead. Points: `after_payload` (payload files durable,
no manifest yet), `after_manifest` (manifest durable, engine not committed), `after_commit`
(engine committed, GC not run). The variable is read on every call.

## Deliverable 1 — `crates/jld-cli/tests/crash.rs` (new): writer killed before/after commit

Drive the real binary (`env!("CARGO_BIN_EXE_jld")`, isolated `XDG_CONFIG_HOME`/`XDG_CACHE_HOME`
temp dirs). Fixture: two files, a schema with a keyword field; one update. Then for each
point, in its own test: modify one file (add lines) and run `jld update -c x` with the env
var set, asserting the child **exits 99**. Then, in the parent:

* `after_payload` and `after_manifest`: the old snapshot is complete and unchanged —
  `jld search` for the old content returns exactly the old hits, `count` unchanged,
  `jld get` on an old id still returns the raw bytes; a **new** manifest file or payload
  files may exist in the collection's `g-*/` dir (find it by walking the cache dir), but
  nothing references them. A subsequent plain `jld update` exits 0, indexes the new lines
  (records live increased), and the stray staging files are gone (`*.tmp`, unreferenced
  `m-*.json`, unreferenced `p-*.dat/.idx`).
* `after_commit`: the **new** snapshot is visible and complete — search returns the new
  hits, `get` works for a new id; the process was killed before GC so stray files may
  exist; a subsequent `jld update` is a no-op (`+0` records, exit 0) and removes them.
* Also one `error@after_manifest` run: child exits 4 (I/O/ingestion class), old snapshot
  intact, next update succeeds.
* Repeat `after_payload` with `--strict` content (an invalid line in the modified file)
  to make sure the two failure paths compose (exit 5 for skipped lines once the strict
  flag is removed — document whatever you find about ordering).

## Deliverable 2 — `crates/jld-engine/tests/recovery.rs` (new, in-process, §5 fixtures)

1. **Failed traversal** (unreadable root / incomplete traversal must abort *before*
   inferring deletions): create a subdirectory with a JSONL file that was indexed, then
   `chmod 000` the subdirectory → `Collection::update` returns
   `Err(EngineError::Traversal(_))`; the snapshot still contains that file's records
   (nothing was deleted); the error is not silently a success. Restore `0o755` → the next
   update succeeds. Also: root replaced by a plain file → `Traversal`.
2. **Rotation**: `mv app.jsonl app.jsonl.1` and write a new `app.jsonl` → after update both
   paths are live, `records_live` equals the sum, no duplicates (a term present in both
   files returns hits under both paths), old ids (under `app.jsonl`, old generation) are
   `None`, and ids under `app.jsonl.1` resolve.
3. **Shrink**: truncate a mutable file to its first line → after update only that line is
   live, removed ids are `None`, `count` matches.
4. **Concurrent searches during update** (in-process): pin a snapshot, spawn 4 threads
   running `search` + `get` against it in a loop while the main thread performs an update
   that replaces a large file (e.g. 20,000 lines) and then opens the new snapshot. Assert:
   zero errors, the pinned snapshot keeps returning its original results for the whole
   time, the new snapshot has the new count, and a snapshot opened *during* the update
   (open one every iteration in a 5th thread) is always either the complete old or the
   complete new one (its `count` is one of the two expected values and `get` of a
   pre-captured id either returns the old bytes or `None` consistently with the count).
5. **In-process `error@after_commit`**: with the env var set (`unsafe { std::env::set_var }`
   is fine in a single-threaded test), update returns `Err` *after* the commit: the new
   snapshot is visible; a second update without the env var is a no-op and exits 0.

## Deliverable 3 — `.github/workflows/ci.yml`

`on: [push, pull_request]`, `ubuntu-latest`, stable toolchain with `rustfmt` + `clippy`
components, cache via `Swatinem/rust-cache@v2`; jobs (or steps): `cargo fmt --all --check`,
`cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`
(includes the differential test, which builds `jld-gen`/`jld-ref` as package bins),
`cargo build --release`. Name the workflow `ci`.

## Files you may create / change

Only `crates/jld-cli/tests/crash.rs`, `crates/jld-engine/tests/recovery.rs`,
`.github/workflows/ci.yml`. You may add tiny helpers inside those test files. Do not edit
engine/CLI sources or existing tests (other agents own them on other branches). Do not run
`cargo fmt --all`. Run your tests with `cargo test -p jld-cli --test crash` and
`cargo test -p jld-engine --test recovery`, then once `cargo test --workspace` to be sure
nothing else broke.

## When done

Reply with: the test summary lines, the exact list of stray files you observed after each
crash point, and any behaviour you consider a bug (with the test that demonstrates it) —
do not fix engine bugs yourself; report them.
