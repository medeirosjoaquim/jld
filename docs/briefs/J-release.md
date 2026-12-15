# Brief J — Release engineering: changelog, release workflow, crates.io metadata, Nix flake

Work in the git worktree **`/home/joaquim/dojo/JLD-work/agent-j`** (branch `agent-j`).
`export PATH="$HOME/.cargo/bin:$PATH"` before any cargo command. Do not touch any other
worktree. When done, commit on the branch:
`git -c user.name=agent-j -c user.email=agent@local commit -am "Release engineering: CHANGELOG, release workflow, crates.io metadata, Nix flake, cargo-deny"`.

Read first: `README.md` (the whole thing — it is the source of truth for the changelog),
`git log --oneline | head -40`, `Cargo.toml` (workspace), `crates/*/Cargo.toml`,
`tools/corpus/Cargo.toml`, `.github/workflows/ci.yml`, `bench-results/README.md`.

No `nix` is installed on this machine and there is no git remote yet — write the flake
carefully and unvalidated (say so in its header comment), and use
`https://github.com/OWNER/jld` as the repository placeholder everywhere it is needed
(one `sed` away from the real URL — list every place you used it in your final report).

## 1. `CHANGELOG.md`

Keep a Changelog format, newest first. Entry `[Unreleased]` with subsections Added /
Changed / Fixed populated from `README.md` and the git history — cover at least:
collection registry + schema, search/count/get/status/update/rebuild/compact, output
modes and exit codes, the parallel ingestion pipeline, append-only checkpoints and
`--verify`, manifests + commit payload, LZ4 payload blocks with pointer-file compaction,
bounded post-commit merges, snapshot consistency verification, the three fixed bugs
(torn snapshots from background merges, duplicate documents after an unstable read,
mutable digest ignoring oversized lines), differential + crash + recovery tests,
benchmark matrix and comparison results, CI. Also note the features that are landing in
this same release and will be merged from other branches, phrased generally so no
number is wrong: `collection metadata`, `get PATH:LINE` and `multi-get`, query negation
(`-term`), a zstd payload codec option, configurable payload block size, fuzz targets,
randomized crash harness, macOS CI. Leave a `## [0.1.0] - 2026-12-15` heading above
`[Unreleased]` only if you are confident the tag will be cut today; otherwise keep
everything under `[Unreleased]` and say so.

## 2. `.github/workflows/release.yml` (new)

* Trigger: `on: push: tags: ['v*']` and `workflow_dispatch`.
* Job `build` (matrix): `x86_64-unknown-linux-musl` (runner `ubuntu-latest`, `apt-get
  install -y musl-tools`, `rustup target add`, `cargo build --release --target … -p jld-cli`;
  the workspace enables the `zstd` crate's C build, so make sure `musl-gcc` is used — set
  `CC_x86_64_unknown_linux_musl=musl-gcc` and `RUSTFLAGS="-C target-feature=+crt-static"`);
  `x86_64-apple-darwin` and `aarch64-apple-darwin` (`macos-latest`, `rustup target add`).
  Strip the binary (`strip` on Linux, `strip -x` on macOS), package
  `jld-<tag>-<target>.tar.gz` with the binary, `README.md`, `CHANGELOG.md` and a `LICENSE`
  file — check whether the repo has one (it should: MIT per `Cargo.toml`); if there is no
  `LICENSE` file, add the standard MIT text with `Copyright (c) 2026 JLD contributors`.
  Produce `SHA256SUMS`. Upload artifacts.
* Job `release`: needs `build`; downloads artifacts; creates the GitHub release with
  `softprops/action-gh-release@v2` (or equivalent), `generate_release_notes: true`, body
  containing the matching CHANGELOG section, files attached. Use `${{ secrets.GITHUB_TOKEN }}`.
* Job `publish-dry-run` (manual only): `cargo publish --dry-run -p jld-core`, then
  `-p jld-engine`, then `-p jld-cli` (that order — they depend on each other). A
  commented-out real `publish` job gated on `secrets.CARGO_REGISTRY_TOKEN`.
* Job `cargo-deny` (`workflow_dispatch` + schedule): `EmbarkStudios/cargo-deny-action@v2`
  with a `deny.toml` you write: deny unknown licenses, allow the common permissive set
  (MIT, Apache-2.0, BSD-2/3, ISC, Unicode-3.0, CC0-1.0, Zlib, MIT-0, BSL-1.0, OpenSSL if
  it appears via `ring`/`zstd-sys`… run `cargo deny check licenses` locally to see the real
  list and allow exactly what is used), advisories = warn (so a new advisory does not break
  the build but is visible), duplicates/vulnerabilities = deny.

Install `cargo-deny` locally (`cargo install cargo-deny --locked`) to validate the
config; validate the workflow YAML with `actionlint` if you can get it
(`go install`? homebrew? — skip if not quick) or at least with a YAML parser.

## 3. crates.io metadata

Each crate's `[package]`: add `repository.workspace`, `homepage.workspace`,
`documentation.workspace`, `readme.workspace` (only `jld-cli` and `jld-core` get a
`readme`; `jld-engine` can point at the root README too), `keywords`, `categories`
(e.g. `database`, `command-line-utilities`, `text-processing`), and `exclude`/`include`
so the published crate does not ship tests fixtures or benchmarks (`exclude =
["tests/", "examples/bench.rs", …]`). Define the shared keys in `[workspace.package]`
and inherit them. Run `cargo publish --dry-run -p jld-core` (then engine, then cli) and
fix whatever it complains about (missing description/license, unexpected files). Do
**not** bump versions (0.1.0 everywhere).

## 4. `flake.nix` (+ `flake.lock` only if you can generate it)

`inputs.nixpkgs` (`nixos-unstable`) + `flake-utils`; `packages.<system>.jld` =
`pkgs.rustPlatform.buildRustPackage` with `src = ./.;`, `cargoLock.lockFile =
./Cargo.lock;`, `cargoHash` omitted (lockfile mode), native build inputs for the zstd C
build (`pkgs.zstd`? the crate vendors its C source via `zstd-sys`, so only a C compiler
is needed), `doCheck = false` (tests need `/proc`-free environments? keep them off in the
build for speed, or run `cargo test --workspace` and see), plus `devShells.<system>.default`
with `rustup`, `cargo-fuzz`, `rust-analyzer`, `clippy`, `cargo-deny`. Also
`packages.<system>.default = packages.<system>.jld`. No lock file — say in the header
comment that `nix build` generates one on first use and that the flake is unvalidated.

## 5. `CONTRIBUTING.md`

Short: build/test commands, the differential-test rule (every planner or analyzer change
must keep `tools/corpus/tests/differential.rs` green and extend it), commit style (see
history), how to run the benchmark matrix (link `bench-results/README.md`), fuzzing
(cargo-fuzz targets under `fuzz/`), and that `cargo fmt --check` + `clippy -D warnings`
are enforced in CI.

## Files you may create / change

`CHANGELOG.md`, `LICENSE` (if missing), `.github/workflows/release.yml`, `deny.toml`,
`flake.nix`, `CONTRIBUTING.md`, `Cargo.toml` (workspace package metadata **only** — do
not touch `[workspace.dependencies]`), `crates/*/Cargo.toml` (`[package]` metadata
only), `README.md` — only add a "Installing" / "Releasing" section and a one-line
`CHANGELOG.md` link. Nothing else.

## When done

Reply with: the list of files created, the `cargo publish --dry-run` output tail for
each crate, the `cargo deny check` summary, every `OWNER/jld` placeholder location, and
anything about the release flow that needs the maintainer's decision.
