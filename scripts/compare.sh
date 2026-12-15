#!/bin/bash
set -eu
# Run from the repository root with XDG dirs pointing to collection bench.
export PATH="$PWD/target/release:$PATH"
python3 - "${1:?corpus directory}" "${2:?schema file}" <<'PY'
import json, math, statistics, subprocess, sys, time
from pathlib import Path

root, schema = sys.argv[1:]
expected = json.loads((Path(root)/'expected.json').read_text())
ref = ['jld-ref','scan','--root',root,'--schema',schema]
search = ['jld','search','-c','bench']
def measure(cmd, extract):
    times = []
    for i in range(6):
        start = time.perf_counter()
        p = subprocess.run(cmd, capture_output=True, check=True)
        elapsed = time.perf_counter() - start
        result = extract(p)
        if i:
            assert result == first, cmd
            times.append(elapsed)
        else:
            first = result
    return statistics.median(times), first

def rg_count(p):
    return sum(map(int,p.stdout.splitlines()))

def savings(t, j):
    delta = t-j
    return f'{delta*1000:.2f} / {math.ceil(51/delta) if delta>0 else "—"}'

print("""# Warm CLI comparison · 10M lines in 100 files

Median milliseconds through exit with stdout drained, one warmup then five runs per command.
Each savings column gives **ms saved / repeated queries to pay back the index build**,
rounded up from 51 s ÷ (baseline seconds − JLD seconds) for positive savings.
The [published build](build-10m.txt) costs 5.5 GiB of index and payload storage.

| Case | JLD ms | jld-ref ms | vs ref | rg ms | vs rg | Result check |
|---|---:|---:|---:|---:|---:|---|""")
def row(label,j,r,g,check):
    rg = f'{g*1000:.2f} | {savings(g,j)}' if g else '— | —'
    print(f'| {label} | {j*1000:.2f} | {r*1000:.2f} | {savings(r,j)} | {rg} | {check} |',flush=True)

for term in ['zzthousandth','zztenth']:
    j,a = measure(search+[term,'--ids','-k','1','--explain'],lambda p:json.loads(p.stderr)['candidates'])
    r,b = measure(ref+['--query',term,'--format','count'],lambda p:int(p.stdout))
    g,c = measure(['rg','--no-config','-g','*.jsonl','-c','-F','-I',term,root],rg_count)
    assert a == b == c == expected['planted'][term]
    row('Count '+term,j,r,g,f'all {a:,}')

term = 'zzthousandth'
j,a = measure(search+[term,'--ids','-k','1'],lambda p:p.stdout.splitlines())
r,b = measure(ref+['--query',term,'--format','ids'],lambda p:p.stdout.splitlines())
g,c = measure(['rg','--no-config','-g','*.jsonl','-F','-m1','-I',term,root],
              lambda p:sorted(p.stdout.splitlines()))
assert len(a)==1 and len(b)==10000 and len(c)==100
assert term.encode() in subprocess.check_output(['jld','get','-c','bench',a[0]])
row('First hit*',j,r,g,'1 ranked / first of 10,000 / 100 per-file hits')

predicate = '/status>=500'
j,a = measure(['jld','count','-c','bench','--where',predicate],lambda p:int(p.stdout))
r,b = measure(ref+['--where',predicate,'--format','count'],lambda p:int(p.stdout))
g,c = measure(['rg','--no-config','-g','*.jsonl','-c','-I','"status":5[0-9][0-9]',root],rg_count)
assert a == b == expected['filters'][predicate]
row('Count '+predicate,j,r,g,f'typed {a:,}, regex {c:,}*')

j,ids = measure(search+[term,'--ids','-k','10'],lambda p:p.stdout.decode().splitlines())
r,rank = measure(ref+['--query',term,'--format','scores','--k','10'],
                 lambda p:{s.split('\t')[0] for s in p.stdout.decode().splitlines()})
hits = list(map(json.loads,subprocess.check_output(search+[term,'--jsonl','-k','10']).splitlines()))
assert ids == [h['id'] for h in hits]
assert len(rank)==10 and rank == {f"{h['path']}:{h['line']}" for h in hits}
row('Ranked top 10 '+term,j,r,None,'10/10 path:line set')
print("""
Term counts use all matching candidates from `search --ids -k 1 --explain`
(the CLI caps K at 1,000). Literal rg counts sum matching lines across JSONL files.
The ranked check maps the timed IDs to paths and lines via an untimed JSONL search.

\\* First-hit semantics differ. JLD selects the best hit, jld-ref streams all IDs
and we take the first after draining stdout to avoid a broken pipe, and
`rg -F -m1` stops once per file. Only rg exits early within files.
The rg status regex matches a substring in compact JSON and has no type guarantees.
Savings for these differing operations are illustrative only.""")
PY
