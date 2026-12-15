# Brief: implement `jld-core` (crate `crates/jld-core`)

You are implementing the **pure logic foundation** of JLD, a fast local JSONL search
tool in Rust (a clone of qmd specialized for JSON Lines). Read these first, in order:

1. `/home/joaquim/dojo/JLD/crates/jld-core/src/lib.rs` — module overview and constants.
2. Every file in `/home/joaquim/dojo/JLD/crates/jld-core/src/` — `schema.rs`, `analyzer.rs`,
   `record.rs`, `id.rs`, `filter.rs`, `query.rs`, `error.rs`. Each public function body is
   `todo!()`; the doc comments and the `#[cfg(test)] mod tests` blocks at the bottom of
   each file are the **exact specification** of required behaviour.
3. `/home/joaquim/dojo/qmd/JLD.SPEC.MD` sections §2 and §3 — the product spec the tests
   were derived from.

## Your task

Replace every `todo!()` with a correct, fast implementation so that
`cargo test -p jld-core` passes **all** existing tests. Keep going until the whole
crate compiles without warnings (except none) and all tests are green.

Hard rules:

- **Work only inside `/home/joaquim/dojo/JLD/crates/jld-core/`** (source and its
  `Cargo.toml`). Do not touch other crates, the workspace `Cargo.toml`, or `Cargo.lock`
  semantics beyond what `cargo` does automatically when adding a dependency to this crate.
- **Do not change public type definitions, field names, enum variants, or function
  signatures.** Other crates are being written against this exact contract right now.
  If a signature is genuinely impossible to implement, make the *smallest* change and
  report it explicitly in your final message.
- You MAY add extra private helpers, extra unit tests (encouraged), and extra
  dev-dependencies. You MAY add small runtime dependencies to `crates/jld-core/Cargo.toml`
  only if truly needed (`base64`, `blake3`, `toml`, `serde`, `serde_json`, `thiserror`,
  `unicode-normalization` are already available as workspace deps — use
  `something.workspace = true`).
- Use `cargo` from `~/.cargo/bin` — run `export PATH="$HOME/.cargo/bin:$PATH"` before
  any cargo command. Toolchain is stable Rust 1.100, edition 2024 (resolver 3).
- Do not run `cargo fmt` across the whole workspace; `cargo fmt -p jld-core` is fine.
  Do not commit to git.

## Implementation notes (read carefully)

### analyzer.rs
- Tokens = maximal runs of `char::is_alphanumeric()`. Everything else is a separator.
  Lowercase each token with `char::to_lowercase()` per character (equivalent to
  `str::to_lowercase`). Byte offsets `start`/`end` index into the ORIGINAL string.
- `MAX_TERM_BYTES` applies to the **lowercased** term's UTF-8 length. On violation return
  `Err(AnalysisError::OversizedTerm(len))` immediately (fail fast is fine).
- Make `analyze` fast: iterate `char_indices()`, push `start` when a token begins, emit
  when it ends. Avoid allocating per character.
- `count_tokens` must not allocate.

### record.rs
- Use `serde_json`'s `Deserializer::from_slice(line)` with a **custom recursive
  `Visitor`** that builds `Node<'a>`. Enforce: root must be an object (`NotAnObject`),
  duplicate keys (`DuplicateKey`), depth ≤ `crate::MAX_DEPTH` (`TooDeep`) counting the
  root object as depth 1, and trailing non-whitespace after the value (`InvalidJson`).
  Invalid UTF-8: `serde_json` reports a `Category::Io`/syntax error for invalid UTF-8
  inside strings; the easiest robust approach is to validate `std::str::from_utf8(line)`
  first and map failure to `NotUtf8`.
- Strings: accept both `visit_borrowed_str` (no escapes → borrow) and `visit_str`
  (allocate). The `Deserialize` impl for `Text<'a>` is already written for you.
- Integers: serde_json calls `visit_u64` for values > `i64::MAX`; map those to `Node::UInt`.
  `visit_i64` → `Node::Int`. `visit_f64` → `Node::Float`. Do not accept `visit_u128`/`i128`.
- Map serde errors to `RecordError { kind, message }` with the serde error text as the
  message; duplicate-key errors must be produced by you (serde_json does not detect them
  when deserializing into a custom visitor — use an equality check against keys already
  seen in the same object; objects are small, O(n²) is fine).
- Error message for duplicates must name the key, e.g. `duplicate key "a"`.
- `values(pointer)`: walk the parsed pointer tokens through the tree. A final `Array`
  node yields its scalar elements in order (skip `Array`/`Object` elements). A final
  scalar yields itself unless `Null`. Any intermediate `Array` requires a numeric token.
- `string_leaves()`: depth-first, document order, arrays addressed as `/idx`. Build the
  pointer with `escape_token`.
- `extract(rec, schema)`: see the doc comment. Pointer order = declaration order.
  Field errors are pushed in pointer order as they're found. For the default schema
  (`schema.is_default()`), fill `leaves` and leave everything else empty (no errors).

### schema.rs
- `from_toml`: parse with the `toml` crate (`deny_unknown_fields` is already on the
  struct, so unknown keys are errors → `SchemaError::Toml`). Then `validate()`.
- `validate`: every pointer must parse (`record::parse_pointer`), boosts must be finite
  and `> 0`, no duplicate pointer within one list, include patterns must be non-empty
  strings. Produce `SchemaError::Invalid` with a helpful message.
- `is_default()`: `text`, `keyword`, `integer`, `boolean` all empty.
- `default_schema()`: empty lists, `Mode::Mutable`, `include` empty (meaning defaults).
- `include_patterns()`: returns `self.include` if non-empty else a `static` default slice
  `["**/*.jsonl", "**/*.ndjson"]` (use `OnceLock` or a `const` array).
- `to_toml()`: emit `include` only when non-empty, `mode` always, then `text` as an
  array-of-inline-tables, then `keyword`, `integer`, `boolean`. Must round-trip through
  `from_toml` to an equal `Schema`. Use the `toml::ser` API (`toml::to_string` on a
  helper struct or `toml::Value`). Keep output stable (fixed key order).
- `kinds_of(pointer)`: validate pointer syntax (error otherwise), then collect
  `FieldKind`s in the order Text(boost), Keyword, Integer, Boolean.
- `fingerprint()`: 64 hex chars = BLAKE3 of a canonical string containing
  `INDEX_FORMAT_VERSION`, `ANALYZER_VERSION`, the schema mode, and each declared
  pointer/boost in declaration order (and whether it's the default schema). Equal
  schemas must give equal fingerprints; any semantic change must change it.

### id.rs
- Format: `"1." <b64url(uuid 16 bytes)> "." <b64url(path bytes)> "." <b64url(12 bytes: gen BE u32 ‖ offset BE u64)>`,
  URL-safe alphabet, **no padding** (`base64::engine::general_purpose::URL_SAFE_NO_PAD`).
- `decode` strips one leading `#`, requires exactly 4 dot-separated parts with the first
  equal to `"1"`, decodes strictly (reject wrong lengths or bad chars).

### filter.rs
- Implement the grammar in the module doc. The pointer is either a JSON-quoted string
  (parse it with `serde_json::from_str::<String>`; escapes handled by JSON) or the
  longest run of characters up to the first of `=`, `<`, `>` (trim trailing whitespace).
  Whitespace is allowed around the operator. The operator is the longest match
  (`<=`, `>=` before `<`, `>`). The scalar: JSON-quoted string, or an optionally
  `-`-prefixed ASCII digit run parsed with `i64::from_str` (overflow → `BadLiteral`),
  or `true`/`false`. Anything else (floats, `null`, bare words, trailing junk) → error.
- `validate_filters`: determine the wanted kind from the literal type
  (Str → Keyword, Int → Integer, Bool → Boolean). Look up `schema.kinds_of(pointer)`:
  if the wanted kind is absent → `Undeclared { pointer, wanted, found }` where `found`
  is a human list of the declared kinds (or `nothing`). If present but the operator is
  not `=` and the kind is not Integer → `IncompatibleOperator`.
- `Display for Filter` must round-trip (`escape_token` for the pointer, JSON string
  quoting for strings) — the tests assert `f(s).to_string() == s` for samples.
- `matches_scalar`: typed comparison; `Int` only vs `FilterLiteral::Int`, `Str` only
  vs `Str`, `Bool` only vs `Bool`; a `UInt` scalar never matches an integer filter.

### query.rs
- Scan the query: outside quotes, whitespace separates terms; a `"` starts a phrase that
  must be closed by another `"` on the same (only) line; a `"` inside an unquoted term is
  an error (`UnmatchedQuote`), as is an unterminated phrase.
- Analyze each term/phrase with `analyzer::analyze_terms`. Discard tokens that are empty.
  An unquoted term with ≥2 tokens becomes `Clause::Phrase`; 1 token → `Clause::Term`.
  A quoted phrase with 1 token → `Clause::Term`, ≥2 → `Clause::Phrase`.
- Empty after analysis → `QueryError::Empty`. Total tokens > `MAX_QUERY_TOKENS` →
  `TooLong(total)`. Propagate `AnalysisError` as `QueryError::Analysis`.
- `parse_optional_query`: `None` or all-whitespace → `Ok(None)`; otherwise parse.

## When you are done

Run `cargo test -p jld-core` and `cargo build -p jld-core` one final time, then reply with:
1. The exact test summary line (`test result: ok. N passed; …`).
2. Any contract deviations you had to make (ideally "none").
3. Anything you noticed in the spec that the tests do not cover.
