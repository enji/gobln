# Stdlib Documentation & Sync Specification (`gob doc`)

This specification defines the single-source-of-truth rules for documenting the Gobln standard library (`stdlib/**/*.gob`), defining the Prelude via `stdlib/prelude.gob`, keeping `builtin fn` stubs synchronized with `gobln-typeck`, and generating AI-facing and human-facing Markdown references.

## 1. Source of Truth & Module Layout (`stdlib/**/*.gob`)

### 1.1 Builtin Stubs (`builtin fn`)

- Functions implemented in the compiler or Rust runtime are declared as bodyless stubs inside `stdlib/**/*.gob` (type-directed prelude operations use unconstrained generic receiver parameters such as `C`, while closed built-in trait bounds use `Eq`, `Ord`, `Hash`, `Show`, `Numeric`):
  ```gobln
  builtin fn fold[T, A, C](xs: C, init: A, f: fn(A, T) -> A) -> A;
  ```
- **Restriction:** `builtin fn` is valid **only** when parsing files under `stdlib/`. Using `builtin fn` in user code is a compile error (`E0109_FORBIDDEN_CONSTRUCT`). `builtin` is contextual (only special when immediately followed by `fn` at item level), so it remains valid as a local identifier.
- **Namespace mapping:** File paths under `stdlib/` (or `stdlib/std/`) determine canonical module paths (`stdlib/iter.gob` → `std::iter`, `stdlib/collections/bitset.gob` → `std::collections::bitset`).
- **Visibility:** Every top-level declaration (`fn`, `builtin fn`, `type`, `enum`, `effect`, effect alias) whose name does **not** start with `_` is public API and documented. (User `trait` and inherent `impl` declarations do not exist; `gob doc` documents the closed built-in traits `Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath` and derive-only markers `Discriminant`, `CRepr` in a dedicated `## Built-in Traits` section.)

### 1.2 Prelude via `stdlib/prelude.gob`

- `stdlib/prelude.gob` (or `stdlib/std/prelude.gob`) declares the exact set of symbols automatically brought into scope for every Gobln module via explicit `use std::...;` re-exports (no wildcard `use`).
- `gob doc` reads `stdlib/prelude.gob` to mark **Prelude** items and generate the `## Prelude` index (no `@prelude` tag is needed in doc comments).

### 1.3 Rustdoc-Style Comments

- `//!` as a contiguous block at the top of a file documents the module (`Program.doc: Option[String]`).
- `///` as contiguous lines immediately preceding a declaration (no blank lines in between) documents that item (`doc: Option[String]`).
- Detached or misplaced `///` / `//!` comments (separated by a blank line, before `use`/`test`, at EOF, inside function blocks, or dangling inside `effect`) are syntax errors (`E0112_MISPLACED_DOC_COMMENT`).
- **First-line summary rule:** The first non-empty line of every `///` block must be a single concise sentence (at most 80 characters). It is reused directly as the inline summary in `doc/ai/stdlib.md`.
- **Allowed Markdown headings:** Within `///` blocks (outside fenced code blocks), only the following level-1 headings are permitted (enforced by `gob doc --check`):
  - `# Complexity`
  - `# Traps`
  - `# FBIP`
  - `# Examples`
  - `# Notes`

### 1.4 Example Stub (`stdlib/iter.gob`)

````gobln
//! Bounded collection traversals, fusible pipeline transformers, and loop primitives.

/// Returns the number of elements in `xs`.
///
/// # Complexity
/// `O(1)`.
builtin fn len[C](xs: C) -> usize;

/// Folds `xs` from left to right starting from `init`.
///
/// # Examples
/// ```gobln
/// let total = fold([1, 2, 3, 4], 0, |acc, x| acc + x);
/// assert_eq(total, 10);
/// ```
builtin fn fold[T, A, C](xs: C, init: A, f: fn(A, T) -> A) -> A;
````

## 2. Typechecker Synchronization Check (Strategy B)

Drift between `stdlib/**/*.gob` and `gobln-typeck` (`gobln_typeck::builtins::BUILTIN_FNS` and `PRELUDE_SYMBOLS`) is prevented by both `gob doc --check` and a bidirectional sync test in `cargo test` (`tests/e2e_docgen.rs`).

### Verification Rules

The checker parses all `stdlib/**/*.gob` files, collects every `builtin fn` signature, and compares them against `gobln-typeck`:

1. **No undocumented builtins:** Every public free-function builtin registered in `gobln-typeck` must have a matching `builtin fn` declaration in its canonical `stdlib/` module.
2. **No ghost stubs:** Every `builtin fn` in `stdlib/` must exist in `gobln-typeck` (unless listed in `gobln_doc::PLANNED_BUILTINS` during incremental rollout).
3. **Exact signature match (alpha-equivalent on generic names):**
   - Generic parameter count and trait bounds match.
   - Parameter count and parameter types match.
   - Return type and `with(...)` effect set match.
4. **Prelude consistency:** Every symbol listed in `stdlib/prelude.gob` must resolve to an existing public declaration under `stdlib/` and match `gobln_typeck::prelude_symbols()`.

> Note: Lowercase collection/string modules (`vec::*`, `slice::*`, `array::*`, `string::*`, `map::*`, `set::*`, `deque::*`, etc.) already have `builtin fn` stubs in `stdlib/`. Only `Async::*`, `Ffi::*`, `Failed::*`, and block forms (`context`, `catch`) remain without top-level `builtin fn` stubs.

## 3. Generated Outputs & CLI

| Command                                                     | Output / Behavior                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `gob doc` / `gob doc --format html [-o <dir>] [--open]`     | Builds offline `file://`-safe HTML docs (`project + stdlib`, including `index.html`, `style.css`, `search.js`, `search-index.js`, `traits.html`, and `std/*.html`) under `<project_root>/target/doc/` (or `<dir>`). Requires a `gob.toml` project (exits `2` with a usage hint outside a project unless `--stdlib` is passed; exits `1` if `gob.toml` cannot be read/parsed). `--open` launches `<dir>/index.html` using `BROWSER` or the OS default opener. |
| `gob doc --stdlib [-o <dir>]`                               | Includes stdlib docs in HTML mode; allows generating stdlib-only HTML outside a `gob.toml` project (default `<dir>`: `target/doc/`).                                                                                                                                                                                                                                                                                                                         |
| `gob doc --no-stdlib [-o <dir>]`                            | Project-only HTML mode (requires `gob.toml`; omits `std/`, `traits.html`, and links to them).                                                                                                                                                                                                                                                                                                                                                                |
| `gob doc --format ai-md [-o doc/ai/stdlib.md]`              | Generates the compact AI reference (Prelude overview, `## Built-in Traits` summary, canonical signatures + 1st-line summaries; marks Prelude items from `stdlib/prelude.gob`; default output: `doc/ai/stdlib.md`). Synced to `templates/project/doc/ai/gobln-stdlib.md` via `rake docs:sync_templates` and sourced by `rake docs:generate_llms_full`.                                                                                                        |
| `gob doc --format md -o docs/api/stdlib`                    | Generates full human-readable Markdown per module (`std.<mod>.md` + `index.md`, with full `///` Markdown bodies).                                                                                                                                                                                                                                                                                                                                            |
| `gob doc --test [--stdlib]`                                 | Extracts all ` ```gobln ` blocks from `# Examples` `///` comments, hoists `use` statements to top-level, wraps the body in `fn main() with(Io)`, and compiles + runs them on the WASI target (with `.cwasm` caching). Inside a `gob.toml` project, runs public project `src/` doctests unless `--stdlib` is passed (which runs stdlib doctests); `--test --no-stdlib` exits `2`.                                                                             |
| `gob doc --check [--skip-doctests]`                         | Runs all quality, sync, doctest, and drift gates without modifying any files (stdlib-only; defaults to checking `doc/ai/stdlib.md`, plus `docs/api/stdlib/` when present; exits `0` on success, non-zero on failure; supports `--error-format=json`, `--stdlib-dir <dir>`, and `--skip-doctests` for fast sync/drift-only checks). Gate 4 (doctests) short-circuits automatically when Gates 1–3 (`E0601`–`E0605`) already failed.                           |
| `gob query [--full] [--json] [--stdlib-dir <dir>] <SYM>...` | Read-only symbol, built-in trait/type, ADL method, and module lookup (concise `5..=12`-line default; `--full` shows full notes, extra sections, all examples, `file:line:col`, and full method signatures; `--json` schema v1 splits `"dot_call"` and `"receiver"`, both `null` when absent; exits `0` all ok, `1` not found/ambiguous, `2` invalid args).                                                                                                   |
| `gob query --search <TERMS> [--limit <N>] [--json]`         | Deterministic weighted keyword search across stdlib docs, `# Notes`, traits, modules, and built-in types (AND-priority with OR fallback; default limit `8`).                                                                                                                                                                                                                                                                                                 |
| `gob query --list [--json]`                                 | Emits the deterministic, headerless 7-column TSV (`origin`, `kind`, `module`, `name`, `signature`, `location`, `summary`) to stdout (or JSON schema v1 array with `--json`). Replaces removed `gob doc --format list`.                                                                                                                                                                                                                                       |

Generated signatures follow canonical Gobln form: `[]` generics, `::` static paths, `.` value operations, unit return `-> ()` omitted on declarations, and `with(...)` omitted when pure.

## 4. CI Quality Gates & Diagnostics (`gob doc --check`)

`gob doc --check` fails with structured diagnostics (human or `--error-format=json`) if any of the following occur:

| Code                          | Gate                                                                                                                                           |
| ----------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| `E0112_MISPLACED_DOC_COMMENT` | Detached or misplaced `///` or `//!` doc comment.                                                                                              |
| `E0601_MISSING_DOC_COMMENT`   | Any public declaration in `stdlib/` lacks a `///` doc comment.                                                                                 |
| `E0602_INVALID_DOC_SUMMARY`   | Any `///` first-line summary is empty or exceeds 80 characters.                                                                                |
| `E0603_UNKNOWN_DOC_HEADING`   | Any `///` block uses a heading outside the 5 allowed level-1 headings.                                                                         |
| `E0604_BUILTIN_STUB_MISMATCH` | Bidirectional sync check against `gobln_typeck::BUILTIN_FNS` fails (missing/ghost/duplicate stub, wrong module, or signature/effect mismatch). |
| `E0605_PRELUDE_MISMATCH`      | `stdlib/prelude.gob` is missing, has unresolved/duplicate symbols, or differs from `gobln_typeck::prelude_symbols()`.                          |
| `E0606_STALE_GENERATED_DOC`   | `doc/ai/stdlib.md` (or `docs/api/stdlib/*.md` when present or requested via `--format md`) differs from freshly generated output.              |
| `E0607_DOCTEST_FAILED`        | Any ` ```gobln ` doctest fails to typecheck or fails at runtime.                                                                               |
