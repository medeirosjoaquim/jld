#!/bin/bash
# Re-runs the complete §6 matrix on the current engine and rewrites bench-results/.
# Usage: scripts/final-bench.sh [scratch-dir-on-NVMe]   (run from the repository root)
set -eu
export PATH="$HOME/.cargo/bin:$PWD/target/release:$PWD/target/release/examples:$PATH"
S=${1:-$PWD/corpus/scratch}
mkdir -p "$S" "$S/xdg/config" "$S/xdg/cache"
export TMPDIR="$S" XDG_CONFIG_HOME="$S/xdg/config" XDG_CACHE_HOME="$S/xdg/cache"
OUT=$PWD/bench-results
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
echo "== corpus ==" | tee "$OUT/final-run.log"
rm -rf "$S/data" "$S/xdg"
mkdir -p "$S/xdg/config" "$S/xdg/cache"
jld-gen --out "$S/data" --records 10000000 --files 100 --seed 42 2>&1 | tail -1 | tee -a "$OUT/final-run.log"
jld collection add bench "$S/data" --schema "$S/schema.toml"
echo "== build ==" | tee -a "$OUT/final-run.log"
{ echo "# Final build — 10M records, 100 files, 9.5 GiB source (engine $(git rev-parse --short HEAD)): parallel ingestion, merges after the commit in bounded groups"; echo "command: jld collection add bench <corpus> --schema logs.toml && /usr/bin/time jld update -c bench"; echo; /usr/bin/time -f "wall=%es maxrss=%MKB" jld update -c bench 2>&1; jld status -c bench | grep -E "segments|index bytes|payload bytes|live records"; } | tee "$OUT/build-10m.txt" | tee -a "$OUT/final-run.log"
echo "== warm ==" | tee -a "$OUT/final-run.log"
bench query --name bench --runs 1000 --warmup 50 2>&1 | tee "$OUT/warm-queries-10m.txt" | tail -3 | tee -a "$OUT/final-run.log"
echo "== cli ==" | tee -a "$OUT/final-run.log"
python3 - <<'PY' | tee "$OUT/cli-process-10m.txt" | tail -4
import subprocess, time, os
env = dict(os.environ)
id_ = subprocess.run(["jld","search","-c","bench","zzrare","--ids"], capture_output=True, env=env).stdout.decode().split()[0]
def bench(label, args, n=60, warm=5):
    full = ["jld"] + args
    for _ in range(warm): subprocess.run(full, capture_output=True, env=env)
    ts = []
    for _ in range(n):
        t = time.perf_counter(); r = subprocess.run(full, capture_output=True, env=env); ts.append((time.perf_counter() - t) * 1000)
        assert r.returncode == 0, r.stderr
    ts.sort(); p = lambda q: ts[min(len(ts)-1, int(round((len(ts)-1)*q)))]
    print(f"{label:<58} p50={p(0.5):7.2f} ms  p95={p(0.95):7.2f} ms  p99={p(0.99):7.2f} ms  (n={n})")
print("# fresh CLI process, warm OS cache, wall clock through last output byte")
bench("unique keyword lookup --ids", ["search", "-c", "bench", "--where", "/trace=\"tr-000000000003\"", "--ids"])
bench("0.1% term K=10 --ids", ["search", "-c", "bench", "zzthousandth", "-k", "10", "--ids"])
bench("mixed (10% term AND svc AND window) --jsonl", ["search", "-c", "bench", "zztenth", "--where", "/service=\"billing\"", "--where", "/ts>=1735692600", "--where", "/ts<1735692700", "--jsonl"])
bench("count /status>=500", ["count", "-c", "bench", "--where", "/status>=500"])
bench("get by id (raw record)", ["get", "-c", "bench", id_])
bench("status", ["status", "-c", "bench"])
bench("no-change update (100 trusted files)", ["update", "-c", "bench"])
PY
echo "== concurrent ==" | tee -a "$OUT/final-run.log"
bench concurrent --seconds 20 2>&1 | tee "$OUT/concurrent-readers-10m.txt" | grep -E "errors|readers observing" | tee -a "$OUT/final-run.log"
echo "== cold ==" | tee -a "$OUT/final-run.log"
GEN=$(ls -d "$S"/xdg/cache/jld/*/g-* | head -1)
scripts/cold-cli.sh "$GEN" 2>&1 | tee "$OUT/cold-cli-10m.txt" | grep -c "^COLD" | tee -a "$OUT/final-run.log"
echo "== compare ==" | tee -a "$OUT/final-run.log"
scripts/compare.sh "$S/data" "$S/schema.toml" 2>&1 | tee "$OUT/comparison-10m.md" | grep -c "^| " | tee -a "$OUT/final-run.log"
echo "== matrix (1 / 100 / 10000 files + 8 KiB payloads) ==" | tee -a "$OUT/final-run.log"
rm -rf "$S/data" "$S/xdg"
bench matrix --scratch "$S/matrix" --out "$OUT" 2>&1 | tail -5 | tee -a "$OUT/final-run.log"
echo "== blocksize ==" | tee -a "$OUT/final-run.log"
bench blocksize --scratch "$S/bs" --out "$OUT" 2>&1 | tail -3 | tee -a "$OUT/final-run.log"
rm -rf "$S"
echo "== done ==" | tee -a "$OUT/final-run.log"
