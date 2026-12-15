# §6 benchmarks

> **Everything below was re-run on the final v0.1.0 engine** (parallel ingestion,
> merges strictly after the commit in bounded groups, 64 KiB LZ4 payload blocks) with
> `scripts/final-bench.sh`; the run log is `final-run.log`. Build 35.5 s = **269 MiB/s**
> at 867 MiB peak RSS on the 100-file layout (A/B on the same corpus; the single sample
> inside the matrix run was 43.4 s); keyword lookup p95 0.006 ms, 0.1 % term p95 0.20 ms,
> mixed query p95 4.1 ms, fresh-process mixed `--jsonl` p95 16.2 ms. Scale check at 30M
> records (28.6 GiB): 173 MiB/s, 967 MiB peak (`scale-30m.txt`).

The layout matrix, comparison, cold, concurrent and block-size runs are from one
unattended session on a shared desktop (other processes may add noise); warm and
fresh-process numbers come from 1,000 and 60 measured runs respectively.

Host: a shared Linux 7.0.0-48-generic host with an Intel Core Ultra 9 275HX
(24 cores, 24 threads), 60 GiB RAM and ext4 on local NVMe. Rust 1.100.1,
release profile, opt-level 3, thin LTO, four codegen units. The writer uses
eight threads. Generation and the reference scanner use Rayon defaults
(24 available CPUs), ripgrep 16.0.0 uses its default parallelism.
Host contention can affect these timings.

## Reproduce from the workspace root

Use an empty scratch directory on local disk. The matrix and block-size modes
manage their own temporary corpora and indexes. The CLI and reader tests use
the persistent `bench` collection below. The concurrent test temporarily adds
a file and removes it with a second update. The final comparison ran after
that cleanup, with 10M live records and 30 segments.

```bash
export PATH="$HOME/.cargo/bin:$PWD/target/release:$PWD/target/release/examples:$PATH"
export S=/home/joaquim/dojo/JLD-work/scratch/f
mkdir -p "$S"
df -h "$S"
export TMPDIR="$S" XDG_CONFIG_HOME="$S/config" XDG_CACHE_HOME="$S/cache"
cargo build --release -p jld-cli --bins --examples
cargo build --release -p jld-corpus --bins
cargo build --release -p jld-engine --example dropcache
cat > "$S/schema.toml" <<'TOML'
include = ["**/*.jsonl"]
mode = "mutable"
text = [{ path = "/message", boost = 1.0 }]
keyword = ["/service", "/trace", "/level"]
integer = ["/ts", "/status"]
boolean = []
TOML
jld-gen --out "$S/data" --records 10000000 --files 100 --seed 42
jld collection add bench "$S/data" --schema "$S/schema.toml"
jld update -c bench
```

## Results and commands

The matrix command writes all five of its files in one invocation. For other
commands capture stdout to the linked file. Scripts require Python 3.

| File | Samples | Command |
|---|---|---|
| [matrix-10m.md](matrix-10m.md) | Build, no-change update and warm library p95 | `bench matrix --scratch "$S"` |
| [matrix-10m-100.txt](matrix-10m-100.txt) | 100 files, warm, 300 per class | `bench matrix --scratch "$S"` |
| [matrix-10m-1.txt](matrix-10m-1.txt) | Single file, warm, 300 per class | `bench matrix --scratch "$S"` |
| [matrix-10m-10000.txt](matrix-10m-10000.txt) | 100 directories × 100 files, warm, 300 per class | `bench matrix --scratch "$S"` |
| [large-payload-1m.txt](large-payload-1m.txt) | 1M × 8 KiB, warm, 1,000 K=10 record fetches | `bench matrix --scratch "$S"` |
| [blocksize-1m.txt](blocksize-1m.txt) | Four independent builds, 1,000 warm gets each | `bench blocksize --scratch "$S"` |
| [comparison-10m.md](comparison-10m.md) | Warm OS cache, five processes per case after one warmup | `scripts/compare.sh "$S/data" "$S/schema.toml"` |
| [cold-cli-10m.txt](cold-cli-10m.txt) | 30 cold approximations per case and separate paired warm controls | `scripts/cold-cli.sh "$S"/cache/jld/*/g-*` |
| [concurrent-readers-10m.txt](concurrent-readers-10m.txt) | Eight readers during a live update, no cache reset between queries | `bench concurrent --name bench --seconds 20` |
| [warm-extra-10m.txt](warm-extra-10m.txt) | Warm library, 1,000 per additional class | `bench query --name bench --classes mixed,get,broad --warmup 50 --runs 1000` |

### Previously published runs

These four files are unchanged. Use the original harness at `c58ec90` for the
old library classes. The original CLI timing wrapper and environment capture
script were not archived. The corresponding commands below reproduce the
workloads and metadata, with a new random trace sequence for the CLI.

| File | Samples | Reproduction command |
|---|---|---|
| [environment.txt](environment.txt) | Host metadata | `date -u; git rev-parse --short HEAD; lscpu; free -h; uname -srmo; findmnt -T .; rustc -V; cargo -V; cat Cargo.toml` |
| [build-10m.txt](build-10m.txt) | Initial build, no explicit eviction | Replace the first update above with `/usr/bin/time -f 'wall=%es maxrss=%MKB' jld update -c bench`, then `jld status -c bench` |
| [warm-queries-10m.txt](warm-queries-10m.txt) | Warm library | `bench query --name bench --runs 1000 --warmup 50` |
| [cli-process-10m.txt](cli-process-10m.txt) | Warm OS cache, 60 fresh processes per case | `scripts/cold-cli.sh --warm` |

## Reading the numbers

* The generator uses seed 42. Each raw layout report includes its `expected.json`.
  `--record-bytes` includes the line ending. Records larger than the requested
  size retain their full content, and malformed fixtures have their own sizes.
  The harness waits 2.1 seconds after generation, outside the build timer,
  so the writer can trust the newest timestamps at ingestion.
  Single-client library rows follow 50 warmups per class. Throughput is the
  reciprocal of mean latency. Library JSONL classes fetch full records via
  `PayloadMode::Record`. Only CLI measurements include serialization, stdout
  consumption and process exit.
* The original billing filter selects about 3% of records. Its original 100-second
  window starting at 1735692600 returned **zero** hits here. The second cold CLI
  window starts at 1735788600 and lasts 1,000 seconds (267 candidates, ten winners).
  The new library runs vary the window near the midpoint, adjusting the width
  for overlapping file timelines. The 8 KiB case combines `zzthousandth` with
  one of four template terms. These repeated winners fit the snapshot payload
  cache. Single-frequency planted terms stay fixed.
* Each random get uses one of 1,000 distinct IDs harvested before timing with
  filter-only K=1,000 searches on uniformly sampled trace literals. All block
  sizes use the same sequence. Compression is source bytes divided by payload
  bytes including block metadata.
* Linux `rchar` is the total delta across measured queries, including the small
  cost of reading the counter itself. Memory-mapped page faults are excluded.
  `VmHWM` is the cumulative process peak through each row, including the build
  for in-process build-and-query runs. These are process-wide counters, so
  concurrent classes have no individually attributable values. Update reads
  come from the engine's source byte counter.
* Cold measurements use unprivileged `POSIX_FADV_DONTNEED` on all regular files
  in the active generation before each process. The byte total is the amount
  advised for eviction. Actual eviction is kernel-dependent. The executable
  and filesystem metadata can stay warm.
