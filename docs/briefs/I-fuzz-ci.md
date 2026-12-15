# Brief I — Fuzzing, randomized crash harness, CI (macOS + nightly jobs)

Work in the git worktree **`/home/joaquim/dojo/JLD-work/agent-i`** (branch `agent-i`).
`export PATH="$HOME/.cargo/bin:$PATH"` before any cargo command. Do not touch any other
worktree. When done, commit on the branch:
`git -c user.name=agent-i -c user.email=agent@local commit -am "cargo-fuzz targets, randomized crash stress, macOS and nightly CI"`.

Read first: `README.md` §"Correctness gates" and §"Reproducing the benchmarks";
`crates/jld-core/src/{record.rs,id.rs,filter.rs,query.rs,schema.rs}` (the parsers — their
doc comments define the grammar); `crates/jld-engine/src/writer.rs` (`failpoint`, the
commit protocol) and `crates/jld-cli/tests/crash.rs` (deterministic crash tests you will
complement); `.github/workflows/ci.yml` (existing CI).

## 1. `cargo fuzz` targets — `fuzz/` (new crate, excluded from the workspace)

Follow the standard layout: `fuzz/Cargo.toml` with `[package] name = "jld-fuzz"`,
`[workspace]` (empty table, so it is not a workspace member), `[dependencies] jld-core =
{ path = "../crates/jld-core" }`, `libfuzzer-sys = "0.4"`, `arbitrary = "1"` if useful;
`[[bin]]` per target; `fuzz/rust-toolchain.toml`? — no, use the installed stable
(cargo-fuzz recommends nightly for coverage but runs on stable with
`--sanitizer none` — read what `cargo fuzz run` says and use whatever works; document the
exact invocation). Install the tool: `cargo install cargo-fuzz --locked` (user-level, into
`~/.cargo/bin`).

Targets (each must be a **no-panic** oracle plus any cheap invariant you can assert):

| target | input → property |
| --- | --- |
| `record_parse` | arbitrary bytes → `Record::parse` returns `Ok` or a `RecordError`; never panics, never hangs; for `Ok`, `string_leaves()` pointers re-parse with `parse_pointer` and `values(ptr)` is `Ok` for every leaf pointer; `extract(&rec, &schema)` for a few fixed schemas never panics |
| `pointer` | arbitrary string → `parse_pointer` `Ok` ⇒ `build_pointer(tokens) == input` (or document the one normalisation you find); `escape_token` never panics and round-trips |
| `id_roundtrip` | random uuid bytes + path + gen + offset → `encode` then `decode` returns the same parts; arbitrary string → `decode` never panics |
| `filter_parse` | arbitrary string → `parse_filter` never panics; for `Ok(f)`, `f.to_string()` parses again to an equal filter; `validate_filters` with fixed schemas never panics; `matches_scalar` never panics |
| `query_parse` | arbitrary string → `parse_query` never panics; for `Ok(q)`, `token_count() ≤ MAX_QUERY_TOKENS`, every clause token is non-empty and `analyze_terms(token) == [token]` (lowercased alphanumeric), and the query re-parses from its own `Display` if one exists (add `Display` for `TextQuery` only if you can do it without editing `query.rs` — you cannot this round; skip) |
| `schema_toml` | arbitrary string → `Schema::from_toml` never panics; for `Ok(s)`, `s.to_toml()` re-parses to an equal schema and `fingerprint()` is 64 hex chars |

Also add a small seed corpus per target (`fuzz/corpus/<target>/` with a handful of files:
valid/invalid JSON lines, pointers with `~0/~1/~2`, filters of every operator, quoted
phrases, unmatched quotes, oversized terms, CJK/emoji, invalid UTF-8) and a
`fuzz/README.md` explaining how to run. Run each target for **3–5 minutes**
(`-max_total_time=180`) and fix any crash/hang you find in `crates/jld-core/src/`
**except `query.rs` and `schema.rs`** — another agent owns those two files this round;
report findings for them instead. Commit any minimized reproducing inputs you found as
regression seeds.

## 2. Randomized crash harness — `crates/jld-cli/tests/crash_stress.rs` (new)

`#[ignore]`d by default (opt-in with `cargo test -p jld-cli --test crash_stress -- --ignored`),
driven by env vars: `JLD_STRESS_SECS` (default 600) for the total budget and
`JLD_STRESS_SEED` (default: time-based). Loop until the budget is spent:

1. Fresh XDG temp dirs; generate a corpus with `env!("CARGO_BIN_EXE_jld-gen")` is not
   available from the CLI crate — so write the fixture yourself: 20 files × 20,000 lines
   of varied JSON (some invalid lines, CRLF, a blank line), ~1 KiB each, plus a schema.
2. `jld collection add` + a first `jld update` (must succeed).
3. Mutate: append to / rewrite / rotate (rename + new file) / delete a couple of files.
4. Spawn `jld update` (child, `Command::new(env!("CARGO_BIN_EXE_jld"))`) and `SIGKILL`
   it after a **uniformly random** delay in `[50 ms, update_duration_estimate]` (estimate
   the duration from a first un-kill run; random via a seeded `StdRng`-like generator
   from the `rand` crate — add `rand` as a dev-dependency of `jld-cli`, `workspace = true`).
5. After the kill: `jld status` must exit 0; `jld search` for a known term must exit 0
   and return a count that is **either the pre-update count or the post-update count**
   (compute the post-update count by letting a final clean `jld update` finish and
   re-counting); `jld get` of a pre-update ID still returns the same bytes (when that
   record's file was untouched); a following `jld update --verify` exits 0 (or 5 when
   invalid lines were skipped) and leaves no `*.tmp` or unreferenced `m-*.json` /
   `p-*.dat/.idx` staging files in the collection's generation directory.
6. Record a per-iteration line (seed, kill delay, which phase it landed in if you can
   tell, outcome) to stderr; fail the test on any violated invariant, printing the seed
   and the iteration.

Keep each iteration short (≤ 10 s) so the default budget covers ~50 kills. Verify it
catches a *real* corruption at least once by temporarily (locally, not committed)
breaking something — e.g. skip the manifest fsync — and confirm the test fails; report
what you observed.

## 3. CI — `.github/workflows/ci.yml` (edit) + `.github/workflows/nightly.yml` (new)

* `ci.yml`: add a **`macos`** job (`macos-latest`, stable toolchain, `rust-cache`,
  `cargo build --release`, `cargo test --workspace`). Audit the Unix-specific code paths
  for macOS first (`std::os::unix::fs::MetadataExt` `dev/ino/mtime/mtime_nsec` exist on
  macOS; `fs2` `flock` does; `PermissionsExt::from_mode` does; `/proc` reads in
  `examples/bench.rs` have a fallback?). Try `rustup target add aarch64-apple-darwin &&
  cargo check --target aarch64-apple-darwin -p jld-core -p jld-engine` — if a C
  dependency's build script blocks the cross-check, say so. If you find code that cannot
  compile on macOS, fix it **only in files no other agent owns** (not `reader.rs`,
  `payload.rs`, `writer.rs`, `query.rs`, `schema.rs`, CLI `src/`); otherwise report it.
* `nightly.yml`: `schedule` (cron nightly) + `workflow_dispatch`: (a) fuzz job — install
  `cargo-fuzz`, run every target with `-max_total_time=300` using the committed seed
  corpus, upload crashes/timeout artifacts with `actions/upload-artifact`;
  (b) crash-stress job — `cargo test -p jld-cli --test crash_stress -- --ignored
  --nocapture` with `JLD_STRESS_SECS=900`; (c) a differential job running
  `cargo test -p jld-corpus --test differential` 10 times in a loop (different seeds if
  the test honors one — check `tools/corpus/tests/differential.rs`; if it hardcodes seed
  42, leave it).

## Files you may create / change

`fuzz/**`, `crates/jld-cli/tests/crash_stress.rs`, `crates/jld-cli/Cargo.toml` (dev-dep
`rand` only), `crates/jld-core/src/{record.rs,id.rs,filter.rs}` (only to fix fuzz
findings), `.github/workflows/{ci.yml,nightly.yml}`, `README.md` — only add a short
"Fuzzing" paragraph under "Correctness gates". Nothing else.

## When done

Reply with: per-target fuzz run results (execs/sec, crashes found + fixes), the crash
stress summary (kills performed, phases hit, any invariant violation), the macOS
cross-check outcome, and the nightly workflow's job list.
