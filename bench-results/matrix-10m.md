# 10M records by file layout

Seed 42, 1,024 bytes per line. Each link includes raw warm timings (50 warmups + 300 measurements per class), build and expected counts. Index includes payload and manifests. RSS is the process high-water mark through commit. Update bytes count source content only.

| Files | Build s | MiB/s | RSS MiB | Update ms | Update B | Index B | Source B | Index/source |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| [100](matrix-10m-100.txt) | 43.40 | 225.0 | 934.4 | 9.06 | 0 | 5803825231 | 10240000000 | 0.5668 |
| [1](matrix-10m-1.txt) | 39.74 | 245.8 | 857.6 | 9.39 | 0 | 5950936129 | 10240000000 | 0.5811 |
| [10000](matrix-10m-10000.txt) | 60.26 | 162.1 | 923.4 | 67.62 | 0 | 5894056241 | 10240000000 | 0.5756 |

The 10,000 files are grouped 100 per directory. The mixed query uses billing (~3% of records) and a moving window near the midpoint covering about 1% of records. Its window differs from the original fixed 100 seconds.

## Warm library p95 in milliseconds

| Class | 100 files | 1 file | 10,000 files |
|---|---:|---:|---:|
| unique keyword K=1 ids | 0.004 | 0.003 | 0.014 |
| 0.1% term K=10 ids | 0.209 | 0.168 | 0.188 |
| 10% term + billing + ~1% window K=10 jsonl | 3.693 | 7.340 | 6.972 |
| range count /status>=500 | 3.935 | 4.057 | 3.693 |
| service count | 0.001 | 0.001 | 0.001 |
| missing term K=10 ids | 0.002 | 0.002 | 0.002 |
| 1% term K=10 ids | 1.464 | 1.328 | 1.495 |
| rare term K=10 ids | 0.007 | 0.006 | 0.058 |
| 1% phrase K=10 ids | 9.134 | 8.625 | 8.443 |
| random get | 0.068 | 0.066 | 0.047 |
| 10% term K=10 ids | 12.202 | 11.079 | 10.395 |
| 10% term K=100 jsonl | 12.094 | 11.261 | 10.878 |
| 1% term + status K=10 jsonl | 1.924 | 1.843 | 1.754 |
