# Fuzzing JLD

Run from the repository root with stable Rust and a C++ compiler. These commands
use cargo-fuzz 0.13.2 with libFuzzer coverage and no sanitizer.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo install cargo-fuzz --locked
cargo fuzz list
for t in $(cargo fuzz list); do
    mkdir -p "target/corpus/$t"
    cargo fuzz run --sanitizer none "$t" "target/corpus/$t" "fuzz/corpus/$t" -- \
        -max_total_time=180 -timeout=10 -print_final_stats=1 || break
done
```

The first corpus directory receives new inputs. The second holds the checked-in
seeds. To replay a failure, substitute the artifact path printed by libFuzzer.

```sh
cargo fuzz run --sanitizer none record_parse fuzz/artifacts/record_parse/crash-…
```

All targets check for panics. `record_parse` uses raw bytes and resolves every
string leaf back to its value. String inputs use lossy UTF-8 conversion.
`pointer`, `filter_parse` and `schema_toml` check canonical round trips.
`id_roundtrip` attempts to decode the entire input and also uses its first 28
bytes as UUID, generation and offset, with the remaining bytes as the path.

`query_parse` checks the token limit and repeats analysis of each token.
The seed `dotted_i` captures a Unicode exception. Capital İ becomes i followed
by U+0307 during lowercasing. The second pass treats the combining dot as a
separator, so the oracle checks the resulting pieces for that case.
