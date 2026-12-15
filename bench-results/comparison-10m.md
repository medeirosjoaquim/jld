# Warm CLI comparison · 10M lines in 100 files

Median milliseconds through exit with stdout drained, one warmup then five runs per command.
Each savings column gives **ms saved / repeated queries to pay back the index build**,
rounded up from 51 s ÷ (baseline seconds − JLD seconds) for positive savings.
The [published build](build-10m.txt) costs 5.5 GiB of index and payload storage.

| Case | JLD ms | jld-ref ms | vs ref | rg ms | vs rg | Result check |
|---|---:|---:|---:|---:|---:|---|
| Count zzthousandth | 4.94 | 3045.74 | 3040.80 / 17 | 139.87 | 134.93 / 378 | all 10,000 |
| Count zztenth | 17.71 | 2636.68 | 2618.97 / 20 | 145.01 | 127.31 / 401 | all 1,000,000 |
| First hit* | 5.17 | 2289.77 | 2284.60 / 23 | 3.96 | -1.21 / — | 1 ranked / first of 10,000 / 100 per-file hits |
| Count /status>=500 | 9.79 | 2117.27 | 2107.48 / 25 | 148.76 | 138.96 / 368 | typed 2,002,022, regex 2,002,022* |
| Ranked top 10 zzthousandth | 4.97 | 4860.76 | 4855.79 / 11 | — | — | 10/10 path:line set |

Term counts use all matching candidates from `search --ids -k 1 --explain`
(the CLI caps K at 1,000). Literal rg counts sum matching lines across JSONL files.
The ranked check maps the timed IDs to paths and lines via an untimed JSONL search.

\* First-hit semantics differ. JLD selects the best hit, jld-ref streams all IDs
and we take the first after draining stdout to avoid a broken pipe, and
`rg -F -m1` stops once per file. Only rg exits early within files.
The rg status regex matches a substring in compact JSON and has no type guarantees.
Savings for these differing operations are illustrative only.
