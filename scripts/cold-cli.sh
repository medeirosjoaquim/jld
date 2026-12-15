#!/bin/bash
set -eu
export PATH="$PWD/target/release:$PWD/target/release/examples:$PATH"
python3 - "${1:?path to bench generation directory or --warm}" <<'PY'
import random, statistics, subprocess, sys, time
from pathlib import Path

generation = Path(sys.argv[1])
legacy = sys.argv[1] == '--warm'
assert legacy or all((generation/d).is_dir() for d in ['index','manifests','payload'])
runs = 60 if legacy else 30
rng = random.Random(42)
def trace(n):
    s = ''
    for _ in range(12):
        n,d = divmod(n,36)
        s = '0123456789abcdefghijklmnopqrstuvwxyz'[d]+s
    return '/trace="tr-'+s+'"'

def search(*args):
    return ['jld','search','-c','bench',*args]
lookups = [search('--where',trace(n),'--ids','-k','1') for n in rng.sample(range(10_000_000),runs)]
ids = [subprocess.check_output(cmd).strip().decode() for cmd in lookups]
cases = {
    'unique keyword --ids': lambda i: lookups[i],
    '0.1% term K=10 --ids': lambda i: search('zzthousandth','--ids','-k','10'),
    'original mixed (0 hits)': lambda i: search('zztenth','--where','/service="billing"',
        '--where','/ts>=1735692600','--where','/ts<1735692700','--jsonl','-k','10'),
    'mixed K=10 --jsonl': lambda i: search('zztenth','--where','/service="billing"',
        '--where','/ts>=1735788600','--where','/ts<1735789600','--jsonl','-k','10'),
    'count /status>=500': lambda i: ['jld','count','-c','bench','--where','/status>=500'],
    'random get': lambda i: ['jld','get','-c','bench',ids[i]],
    'status': lambda i: ['jld','status','-c','bench'],
    'no-change update': lambda i: ['jld','update','-c','bench'],
}
def timed(cmd):
    start = time.perf_counter()
    p = subprocess.run(cmd,capture_output=True,check=True)
    elapsed = (time.perf_counter()-start)*1000
    if "--jsonl" in cmd:
        assert len(p.stdout.splitlines()) == (0 if "/ts>=1735692600" in cmd else 10)
    else:
        assert p.stdout or p.stderr
    return elapsed

if legacy:
    print('# Warm OS cache, 60 fresh processes per class through stdout drain and exit.')
    del cases['mixed K=10 --jsonl']
    for name,command in cases.items():
        times = sorted(timed(command(i)) for i in range(runs))
        print(f'WARM {name:24} p50={statistics.median(times):8.2f} ms  p95={times[56]:8.2f} ms  p99={times[58]:8.2f} ms')
    sys.exit()

print('# COLD approximation, 30 fresh processes per class through stdout drain and exit.')
print('# dropcache uses POSIX_FADV_DONTNEED on the generation before each sample.')
print('# Advisory eviction of clean pages approximates a dedicated cold host. Executables stay warm.')
print('# Paired warm controls run immediately afterwards and are reported separately.')
for name,command in cases.items():
    cold, warm = [], []
    for i in range(runs):
        cmd = command(i)
        advice = subprocess.check_output(['dropcache',generation]).decode().strip()
        cold.append(timed(cmd))
        warm.append(timed(cmd))
    cold.sort()
    print(f'COLD {name:24} p50={statistics.median(cold):8.2f} ms  p95={cold[28]:8.2f} ms  p99={cold[29]:8.2f} ms',flush=True)
    print(f'WARM control {name:16} p50={statistics.median(warm):8.2f} ms')
print('# Last eviction:',advice)
PY
