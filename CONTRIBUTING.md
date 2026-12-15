# Contributing to JLD

## Licensing of contributions

JLD is licensed under the PolyForm Noncommercial License 1.0.0 (see `LICENSE`). By
opening a pull request you agree that your contribution is made under that same
license, and that the project owner may relicense it (for example to grant
commercial licenses). Do not contribute code you are not entitled to license this way.

Use stable Rust with rustfmt and Clippy, plus a C compiler for bundled zstd.
From the workspace root, run the same checks as CI.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
```

Every planner or analyzer change must extend
[`tools/corpus/tests/differential.rs`](tools/corpus/tests/differential.rs)
and keep it green. Run `cargo test -p jld-corpus --test differential` to check
the engine against the independent reference scanner.

For performance changes, follow the [benchmark setup](bench-results/README.md)
to build the harness and set the scratch directory. Run `bench matrix --scratch "$S"`
and report the hardware, revision and workload alongside the results.

Fuzz targets live under `fuzz/`. With nightly Rust and cargo-fuzz installed,
run `cargo +nightly fuzz list`, then `cargo +nightly fuzz run <target>`.
Add a regression test for each minimized failure.

Keep commits focused. Use a short, descriptive subject such as
`Fix top-K heap ordering` or `Compaction: reclaim dead payload blocks`.
Explain the failure or measured effect in the body when useful.
