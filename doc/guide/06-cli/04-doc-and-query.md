# Doc and Query

## Doc comments (`///` and `//!`)

- `//!` at the top of a file documents the module.
- `///` immediately above a top-level declaration documents it; a blank line breaks the association (`E0112_MISPLACED_DOC_COMMENT`).
- The first non-empty line is a concise summary (at most 80 characters) reused by `gob doc` and `gob query`.
- Only these headings are allowed inside `///` blocks: `# Complexity`, `# Traps`, `# FBIP`, `# Examples`, `# Notes`.

```gobln
/// Returns the number of elements in `xs`.
///
/// # Complexity
/// `O(1)`.
fn stub_len[C](xs: C) -> usize {
  len(xs)
}
```

`builtin fn` declarations are reserved for `stdlib/*.gob`; user code cannot declare them (`E0109_FORBIDDEN_CONSTRUCT`).

## `gob doc`

```sh
gob doc                                    # offline HTML into target/doc/ (requires gob.toml)
gob doc --open                             # open index.html in the browser
gob doc --format ai-md -o doc/ai/stdlib.md # compact AI reference for the stdlib
gob doc --format md -o docs-md             # one Markdown page per stdlib module
gob doc --check                            # validate compiler-repo stdlib docs + doctests
gob doc --check --skip-doctests            # fast drift/sync check
gob doc --test [--stdlib]                  # compile and run `# Examples` doctests
```

- HTML output is offline and `file://`-safe. `--stdlib` includes stdlib docs outside a project; `--no-stdlib` produces project-only HTML.
- `--check` validates the compiler repository's `stdlib` documentation, builtin-stub synchronization, and doctests without modifying files. For a user project created with `gob new`, run `gob doc` to build HTML docs.
- `--test` compiles and runs `# Examples` blocks (project `src/` in a `gob.toml` project, or stdlib with `--stdlib`).

At v0.1.2, `gob doc --check --skip-doctests` reports:

```text
OK: 31 stdlib modules, 243 builtin stubs verified (doctests skipped)
```

and `gob doc --check` also runs the 161 standard-library doctests.

## `gob query`

`gob query` is a read-only lookup over the standard library and built-in types/traits.

```sh
gob query Shell::open              # one symbol: signature, location, summary
gob query Shell::poll Fs::append   # several symbols
gob query --full String            # notes, sections, examples, file:line:col
gob query --search "temp file"     # deterministic weighted keyword search
gob query --list                   # 7-column TSV of every row
gob query --list --json            # JSON array
gob query --stdlib-only PI         # ignore project gob.toml auto-detection
gob query --stdlib-dir ./stdlib fs # override the stdlib source directory
```

`--list` prints **498 rows** at v0.1.2: 243 `builtin` rows + 255 `stdlib` rows; by kind: 419 `fn`, 39 `effect_op`, 22 `type`, 8 `effect`, 7 `enum`, and 3 `const`. Columns: origin (`builtin` or `stdlib`), kind, module, name, signature, source location, and summary.

`effect_op` rows expose effect operations such as:

```text
std::shell  effect_op  Shell::open   open(program: String, args: Vec[String], opts: CmdOptions) -> Result[ShellStream, IoError]
std::io     effect_op  Fs::metadata  metadata(path: Path) -> Result[Metadata, IoError]
std::io     effect_op  Console::println  println(msg: String)
```

`--search` accepts `--limit` (default 8 results). `--full` shows the complete doc comment and full method signatures. `--json` uses schema version 1.

## Diagnostics and error formats

```sh
gob check src/main.gob --error-format=json
```

JSON diagnostics emit `error_code`, `message`, `span` (`file`, `start`, `end`, `line`, `col`), `ast_path`, `expected`, `actual`, and `hint`. Typed holes (`E0501_TYPED_HOLE`) additionally include `suggestions`.

Diagnostic code families:

- `E01xx` — lexing and syntax: `E0101_UNEXPECTED_TOKEN`, `E0102_UNTERMINATED_STRING`, `E0103_INVALID_LITERAL`, `E0106_INVALID_GUARD_CONTEXT`, `E0109_FORBIDDEN_CONSTRUCT`, `E0110_EMPTY_EFFECT_CLAUSE`, `E0111_NON_CANONICAL_UNIT_PARAM`, `E0112_MISPLACED_DOC_COMMENT`, `E0113_MISPLACED_USE`, `E0114_NON_CANONICAL_UNIT_RETURN`, `E0115_REFUTABLE_PARAM_PATTERN`.
- `E02xx` — name resolution, types, conversions, effects: `E0201_EFFECT_MISMATCH`, `E0202_TYPE_MISMATCH`, `E0203_UNDEFINED_SYMBOL`, `E0204_DUPLICATE_DEFINITION`, `E0205_NON_EXHAUSTIVE_MATCH`, `E0206_ARITY_MISMATCH`, `E0207_INVALID_FIELD`, `E0208_INVALID_OPERATION`, `E0209_INVALID_CONVERSION`, `E0210_UNHANDLED_EFFECT`, `E0211_INVALID_CONTINUATION`, `E0212_NON_STRUCTURAL_RECURSION`.
- `E03xx` — built-in trait bounds and custom `impl`: `E0303_UNSATISFIED_TRAIT_BOUND`, `E0304_ORPHAN_IMPL`, `E0305_NON_DERIVABLE_TRAIT`, `E0306_BUILTIN_IMPL_TARGET`.
- `E04xx` — totality and contracts: `E0401_NON_TERMINATING_RECURSION`, `E0402_IMPURE_CONTRACT`.
- `E05xx` — typed holes: `E0501_TYPED_HOLE`.
