# Brief F — Complete the §6 benchmark matrix and baseline comparison

Work in the git worktree **`/home/joaquim/dojo/JLD-work/agent-f`** (branch `agent-f`).
`export PATH="$HOME/.cargo/bin:$PATH"` before any cargo command. Do not touch any other
worktree. When done, commit on the branch:
`git -c user.name=agent-f -c user.email=agent@local commit -am "Benchmark matrix, cold-cache runs, rg/jld-ref comparison"`.

Read first: `/home/joaquim/dojo/qmd/JLD.SPEC.MD` **§6** in full, `README.md` in this repo
(results table, how benchmarks are run), `crates/jld-cli/examples/bench.rs` (the existing
harness: `build`, `query`, `all` modes), `crates/jld-engine/examples/probe.rs`,
`tools/corpus/src/generate.rs` (`jld-gen`) and `tools/corpus/src/scan.rs` (`jld-ref`, the
independent streaming reference scanner), and `bench-results/` (what is already published).

## What is already measured (don't redo)

Warm in-process classes and fresh-process CLI on the 10M-record / 100-file / 9.5 GiB corpus
(`bench-results/warm-queries-10m.txt`, `cli-process-10m.txt`, `build-10m.txt`,
`environment.txt`). Build 192 MiB/s, keyword lookup p95 0.017 ms, 0.1 % term p95 0.22 ms,
mixed query p95 6.2 ms, fresh CLI mixed p95 16.4 ms, append 100 MiB 0.6 s / 98 MiB read.

## Deliverables

### 1. `jld-gen --record-bytes N` (default 1024)

Pad records (a `padding` string field of random hex is fine) so the average record size is
N bytes; `expected.json` keeps working. Needed for the **large payload** class (8 KiB).
Keep every existing test green (`cargo test -p jld-corpus`).

### 2. `crates/jld-engine/examples/dropcache.rs` — cold-cache approximation without root

Walk a directory tree and call `posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED)` on every
regular file (add `libc` as a dev-dependency of `jld-engine`; examples see dev-deps). On
Linux this evicts clean page-cache pages without privileges. Print bytes dropped. Use it
on the collection's `g-*/` directory (index + payload + manifests) before each cold run.
Verify it works: a cold `get`/search in a fresh process must be measurably slower than warm.

### 3. Extend `crates/jld-cli/examples/bench.rs`

* Per class also report **bytes read** (delta of `/proc/self/io` `rchar` across the measured
  runs, Linux only — read the file, fall back to `n/a`) and **peak RSS** (`VmHWM` from
  `/proc/self/status`). Keep the p50/p95/p99/throughput columns.
* Add classes: **large payloads** (8 KiB records, `--jsonl`, K=10), **broad term** (10 %
  term, ids only, K=10 — already there as jsonl K=100; add the ids variant), **range-only
  count** (there), **missing term** (there), **phrase** (there), plus **random `get` by id**
  over uniformly random ids (not the same id every time: harvest 1,000 ids with a
  filter-only search `k=1000` on different `/trace` literals first).
* Add a **`matrix`** mode: generate and index three 10M-record corpora — **100 files**
  (the default layout), **1 file** (one 9.5 GiB file), **10,000 small files** (1,000
  records each, nested 100 per directory) — and for each report: build time and MiB/s,
  peak RSS, no-change update time and bytes read, index bytes / source bytes, and the warm
  classes (runs=300 is enough for the matrix). Write a Markdown table to
  `bench-results/matrix-10m.md` plus raw `.txt` per layout. Delete each corpus/index after
  measuring (disk: keep ≥ 100 GiB free; `df -h` first; the 1-file corpus is 9.5 GiB, its
  index ≈ 5.5 GiB). Use a scratch dir on the NVMe disk, **not `/tmp`** (it is tmpfs), e.g.
  `/home/joaquim/dojo/JLD-work/scratch/`.
* Add a **`concurrent`** mode: open a collection, spawn 8 reader threads that run the warm
  classes (with varying literals) in a loop for `--seconds N` (default 20) against the
  snapshot they each pinned **at start** (re-pinning every 100 queries), while the main
  thread performs an update that changes data (e.g. touch+rewrite one file, or append to an
  append-only collection). Report per-class p50/p95/p99 across readers, total errors
  (must be 0), and a consistency check: every reader also does `get` on an id captured
  before the update and must always get the same bytes. Save to
  `bench-results/concurrent-readers-10m.txt`.
* Add a **`blocksize`** mode: build the 1M-record corpus as separate collections with
  `JLD_PAYLOAD_BLOCK_BYTES` = 65536, 262144 (default), 1048576, 4194304 (the env var is
  read by the engine at `PayloadWriter::create`), and report random-`get` p50/p95 (1,000
  warm runs), payload bytes on disk, and compression ratio. Save to
  `bench-results/blocksize-1m.txt`.
* **Cold-cache CLI**: a script `scripts/cold-cli.sh` that, for each CLI class, runs
  `dropcache` and then a fresh `jld` process (n=30), reporting p50/p95/p99 — to
  `bench-results/cold-cli-10m.txt`. Clearly label these as cold samples (never mixed
  with warm ones). Note in the file that `dropcache` is a `POSIX_FADV_DONTNEED`
  approximation of a dedicated cold host.

### 4. Baseline comparison and break-even: `scripts/compare.sh` → `bench-results/comparison-10m.md`

On the 100-file 10M corpus, for each case below time **5 warm runs, take the median**,
wall clock through process exit, and **check result equality where semantics match**:

| Case | `jld` | streaming parser baseline | `rg -F` baseline |
| --- | --- | --- | --- |
| count of 0.1 % single-token term `zzthousandth` | `jld count` + query? (use `jld search zzthousandth --ids -k 1000000 \| wc -l` and `jld search … --explain` candidates; or add nothing) | `jld-ref scan --query zzthousandth --format count` | `rg -c -F zzthousandth` (sum) |
| count of 10 % term `zztenth` | same | same | same |
| **first hit** (early exit) of `zzthousandth` | `jld search zzthousandth --ids -k 1` | `jld-ref scan --query zzthousandth --format ids \| head -1` (note: the reference scans fully; say so) | `rg -F -m1 zzthousandth` (stops after first match per file) |
| typed filter count `/status>=500` | `jld count --where '/status>=500'` | `jld-ref scan --where '/status>=500' --format count` | `rg -c '"status":5[0-9][0-9]'` (substring approximation — label it as not semantically equal) |
| ranked top-10 for `zzthousandth` | `jld search zzthousandth -k 10 --ids` | `jld-ref scan --query zzthousandth --format scores --k 10` (compare the 10 `path:line` sets) | n/a |

Compute and print **break-even**: `build_time / (baseline_time − jld_time)` for each case
where the saving is positive, as "repeated queries to pay back the index build", using
the build time from `bench-results/build-10m.txt` (51 s). Include index disk cost
(5.5 GiB) next to the savings.

### 5. `bench-results/README.md`

Index of every results file with one line each on how it was produced (exact command) and
whether samples are warm or cold.

## Files you may change / create

`crates/jld-cli/examples/bench.rs`, `crates/jld-engine/examples/dropcache.rs`,
`crates/jld-engine/Cargo.toml` (only to add `libc` under `[dev-dependencies]`),
`tools/corpus/src/generate.rs` + its tests if needed, `scripts/*.sh`,
`bench-results/*` (new files only; do not overwrite the existing four result files), and
`bench-results/README.md`. Do **not** edit engine/CLI source files (`src/`) — other agents
own them on other branches. Do not run `cargo fmt --all`.

## Practical notes

* Release builds: `cargo build --release -p jld-cli --bins --examples` and
  `cargo build --release -p jld-corpus --bins`. Each worktree has its own `target/`, so
  the first build takes a couple of minutes.
* XDG dirs: run the CLI with `XDG_CONFIG_HOME=…/config XDG_CACHE_HOME=…/cache` on the
  NVMe scratch dir. Schema for the corpus: `text=/message (boost 1)`,
  `keyword=/service,/trace,/level`, `integer=/ts,/status`, `include=["**/*.jsonl"]`.
* Keep total runtime under ~60 minutes; prefer `runs=300` where the spec allows the
  matrix to be smaller, and say so in the results.
* Do not commit corpora or indexes (they live outside the repo anyway).

## When done

Reply with: the list of result files produced, the three or four most interesting numbers,
and anything you could not measure (and why).
