# Gobln Coding Standard (AI Reference)

> **Scope:** This document applies strictly to writing **Gobln (`.gob`)** application and library code. Do NOT apply Rust, TypeScript, or Python conventions here.

Gobln follows **Canonical Form**—one canonical representation per concept. Follow every rule below strictly so generated code is uniform and ready for the formatter.

---

## 1. Hard Syntax Invariants (Never Violate)

| Forbidden (Do NOT write)                                                  | Canonical Gobln                                                                                                                                                                                                                                                                                                                  |
| ------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `pub fn`, `pub mod`, `pub impl`, `trait Foo`, `impl MyType { ... }`       | No `pub` visibility keyword exists; omit it and prefix internal helpers with `_` by convention. No user `trait` or inherent `impl`; custom `impl Trait for Type` is allowed **only** for the closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath` — excluding built-in-only `AsPath`) |
| `struct Foo { x: i64 }`, `Foo { x: 1 }`, `(x: 1)`                         | `type Foo = (x: i64);` constructed via `Foo(1)`, `Foo(x: 1)`, or `let f: Foo = (1,);`                                                                                                                                                                                                                                            |
| `Vec<i64>`, `Result<T, E>`                                                | `Vec[i64]`, `Result[T, E]`                                                                                                                                                                                                                                                                                                       |
| `Fs.read_to_string`, `Option.Some`                                        | `Fs::read_to_string`, `Some` (unqualified in prelude)                                                                                                                                                                                                                                                                            |
| `Vec::push(xs, x)`, `Math::gcd(a, b)`, `x.math::gcd(b)`, `xs \|> push(x)` | Lowercase module qualifiers (`vec::push`, `math::gcd`) or dot-call sugar (`xs.push(x)`, `x.(math::gcd)(b)`)                                                                                                                                                                                                                      |
| `let mut x = 0;`                                                          | Immutable `let` only (transform via `fold` / `foldb`)                                                                                                                                                                                                                                                                            |
| `for`, `while`, `loop`                                                    | `fold`, `foldb`, `each`, `eachb`, `find`, `find_map` (local `return` is supported for early exits; prefer tail expressions)                                                                                                                                                                                                      |
| `async` / `await`                                                         | Synchronous code only (concurrency lives in the host)                                                                                                                                                                                                                                                                            |
| `enumerate()`                                                             | `zip_with_index()` — yields `(item, index: usize)`                                                                                                                                                                                                                                                                               |
| `sliding(xs, n)`                                                          | `windows(xs, n)`                                                                                                                                                                                                                                                                                                                 |
| `'9' - '0'` (`char` arithmetic)                                           | `string::bytes()` with `b'0'` (`u8` arithmetic)                                                                                                                                                                                                                                                                                  |
| `let x: u64 = 1i64;` / non-numeric `x as T`                               | Prefer `widen[T](x)`, `narrow[T](x)`, `bitcast[T](x)`, `retag[T](x)` (primitive numeric `x as T` is allowed; non-numeric `as` fails)                                                                                                                                                                                             |
| `__helper` (double underscore prefix)                                     | Reserved for compiler internals; forbidden in user code                                                                                                                                                                                                                                                                          |

---

## 2. Formatting & Interactive Tooling

### 2.1 Formatting (`gob fmt`) — Single Source of Truth

Do **not** hand-maintain spacing, indentation, line-wrapping, brace-placement, or trailing-comma rules — run **`gob fmt`** and gate CI with **`gob fmt --check`**:

- `gob fmt [PATHS...]` — format `.gob` files in place (no paths: formats `src/` and `tests/` inside a `gob.toml` project, or `.` skipping `target/`, `.git/`, `.gob-cache/`, `library/`, `stdlib/`).
- `gob fmt --check [PATHS...]` — check without modifying files (exit `1` when diffs exist).
- `gob fmt --stdin` — read source from stdin and write formatted output to stdout (cannot be combined with `PATHS`).
- **Guarantees & exit codes:** lossless and idempotent (`fmt(fmt(src)) == fmt(src)`); preserves comments, `///` / `//!` doc-comment adjacency, and multiline string interiors (`"""..."""` / `r"""..."""`); exits `0` (clean/formatted), `1` (diff on `--check`), or `2` (usage/I/O/parse/config error).
- **Default layout summary:** progressive `fn` signature wrapping (single line → break `with(...)` / `-> Ret` before params → wrap params; `{` on a new line when 2+ lines); dot-call chains ending in multi-line closures collapse their header onto one line when within width, or keep `receiver.first_call()` on line 1 before wrapping subsequent calls.

Configure optional overrides in `gob.toml` under `[fmt]` (partial tables allowed; unknown keys or invalid types/enum values exit `2`):

```toml
[fmt]
max_line_width = 120            # usize (default: 120)
colon_space_after = true        # bool (default: true; `::` is always tight)
chain_max_calls_per_line = 2    # usize (0 preserves existing breaks unless > max_line_width)
chain_first_line_max_width = 60 # usize (0 always breaks before the first `.`)
lambda_body_indent = "block"    # "block" | "param_align"
lambda_closing = "same_line"    # "same_line" | "split"
lambda_delim_indent = "grouped" # "grouped" | "per_delim"
fn_param_layout = "tall"        # "tall" | "compact"
trailing_comma = "multiline"    # "multiline" | "always" | "never"
```

### 2.2 Type Definitions & Construction (Named Tuples)

- Define structured records using named tuple `type` aliases (Gobln has no `struct` keyword). Always terminate `type` declarations with `;`:
  ```gob
  type Sieve = (bits: Vec[u64], sieve_size: usize, upperbound: usize);
  ```
- Construct nominal `type` records with positional `Sieve(bits, sz, ub)`, declaration-order named `Sieve(bits: bits, sieve_size: sz, upperbound: ub)`, or expected-type tuple literals `let s: Sieve = (bits, sz, ub);`. Never reorder named fields, mix positional+named arguments, or use brace syntax `Sieve { ... }`.

### 2.3 Interactive REPL (`gob repl`)

- Backed by a 3-layer virtual source buffer (`preamble` / `items` / `bindings`) compiled and executed in-process via the WASI/Wasmtime pipeline.
- **Line editing & history:** Interactive TTY sessions use `rustyline` (MIT, in-memory only) for arrow-key editing and `↑`/`↓` history; non-TTY / piped stdin falls back to `BufRead`. `Ctrl-C` clears any pending multiline buffer and returns to `gob> ` without exiting; `Ctrl-D` exits `0`. Completed multiline blocks are stored as single history entries once delimiter balance returns to `0`.
- **Atomic rollback:** syntax, type, effect, and runtime errors never mutate session state or `:history`.
- **Meta-commands:**
  - `:help` / `:h` — show command summary.
  - `:history` — print accepted entries with line numbers.
  - `:type <expr>` — infer and display the type of `<expr>` via `gobln-typeck`.
  - `:query <args...>` (alias `:?`) — run `gob query` in-process (same flags: `--full`, `--json`, `--search`, `--limit`, `--list`, `--stdlib-dir`, `--stdlib-only`, `-h`/`--help`, `--`, positional symbols). Read-only: does not modify `preamble`, `items`, `bindings`, or `:history` (still recorded in `rustyline` history). Invalid flags, unterminated quotes, or bad values print an error and return to `gob> `.
  - `:reset [all|imports|items|bindings]` (default: `all`) — `:reset` / `:reset all` clears all 3 layers and `:history`; `:reset bindings` clears `bindings` only (no warning); `:reset items` clears `items` only (warns `warning: cleared items; existing bindings may fail to compile` if `bindings` is non-empty); `:reset imports` clears `preamble` only (warns `warning: cleared imports; existing items/bindings may fail to compile` if `items` or `bindings` is non-empty). Partial resets leave `:history` untouched; neither full nor partial resets clear `rustyline` history. Invalid usage prints `usage: :reset [all|imports|items|bindings]` without mutating state.
  - `:quit` / `:q` — exit with code `0` (also EOF / `Ctrl-D`).
- **Multiline input:** continues with `... ` while `()`, `[]`, `{}` delimiters or multiline strings (`"""`) remain open. Wrap temporary multi-line expressions or dot-call chains in `{ ... }` to avoid premature evaluation.
- **Type-aware expression output:** `Unit` (`()`) evaluates silently; `Show` types print once via `println(to_string(__repl_val))`; unshowable types (e.g., closures or records without `Show`) evaluate once and print `<val: T>` (e.g., `<val: Foo>`, `<val: fn(i64) -> i64>`).
- **Persistence:** expressions and trailing-`;` statements are not persisted into `bindings`. Previously accepted `let` bindings are re-evaluated on subsequent turns, and redefining existing `fn`/`type`/`enum` names requires `:reset` first.

---

## 3. Naming & Visibility Conventions

- **Types, Built-in Traits, Enums, Variants, Effects:** `PascalCase` (`BigInt`, `Sieve`, `IoError`, `Eq`, `Show`, `Fs`, `Io`, `Console`, `Sys`).
- **Modules, Functions, Local Variables, Parameters, Tuple Fields:** `snake_case` (`math`, `vec`, `string`, `max_adjacent_product`, `sieve_size`).
- **Visibility (Convention Only):** `pub` is forbidden in `library/std/*.gob` and on `mod`/`impl` (accepted on user `fn`/`type`/`enum`/`const`/`effect`; omit unless needed). Prefix file-private helper functions with a single underscore (`_get_prime`, `_set_bit`). Note that `_` suppresses unused warnings for **local variables and parameters only**—it does not suppress dead-code warnings on top-level functions.
- **Double underscore (`__`):** Strictly forbidden in user code (reserved for compiler/runtime symbols).
- **Prelude variants:** Always write `Some`, `None`, `Ok`, `Err`, `Continue`, `Stop` unqualified in expressions and `match` patterns. Never write lowercase `none`, `some`, `ok`, `err`, `continue`, or `stop` as bare `match` patterns (compile error).

---

## 4. Canonical Idioms

### 4.1 Empty `Vec` Initialization

Both `vec::new()` and `[]` are idiomatic and lower to the same empty-`Vec` operation:

- Use `vec::new()` / `vec::new[T]()` when creating an empty `Vec`, clarifying intent, or staying consistent with other module constructors (`map::new()`, `set::new()`).
- Use `[]` / `[a, b]` when elements are present or when contextual type inference makes it concise (`let init: Vec[i64] = [];`, `xs.fold([], |acc, x| acc.push(x))`).

### 4.2 Function Calls vs. Dot-Call Chains

- Use normal function calls for single-argument queries and predicates: `len(xs)`, `is_empty(xs)`.
- Use dot-call chaining (`.`) for collection traversals, transformations, aggregations, and updates (the pipeline operator `|>` is removed / `E0109`):
  ```gob
  let total = xs
    .filter(|x| x > 0)
    .sum();
  ```

### 4.3 Choosing the Right Traversal Consumer

| Intent                                           | Canonical Function  | Return Type                                                                                                  |
| ------------------------------------------------ | ------------------- | ------------------------------------------------------------------------------------------------------------ |
| Side effects only (e.g., logging)                | `each` / `eachb`    | `()`                                                                                                         |
| Accumulate state across elements                 | `fold` / `foldb`    | `Acc` (`Continue(acc)` / `Stop(acc)`)                                                                        |
| Find first matching element or transformed value | `find` / `find_map` | `Option[T]`                                                                                                  |
| Iterate with 0-based index                       | `zip_with_index`    | yields `(item, index: usize)`                                                                                |
| Aggregate numeric sum / product                  | `sum` / `product`   | `T`                                                                                                          |
| Aggregate collection maximum / minimum           | `max` / `min`       | `Option[T]` (2-arg: `a.max(b)` / `Ord::max(a, b)`; 3-arg clamp: `x.clamp(lo, hi)` / `Ord::clamp(x, lo, hi)`) |

Prefer `find_map` over nested `foldb` / `eachb` for multi-level early-exit searches with dependent bounds so inner `Option[T]` values propagate without intermediate `match` wrappers (for independent bounded product ranges, prefer `cartesian(xs, ys)`):

```gob
fn p9() -> Option[u64] {
  (1u64..333u64)
    .find_map(|a| {
      ((a + 1u64)..((1000u64 - a) / 2u64))
        .find_map(|b| {
          let c = 1000u64 - a - b;
          if a * a + b * b == c * c { Some(a * b * c) } else { None }
        })
    })
}
```

### 4.4 Error Handling & Minimal Effects

- Declare only the effects actually required. Do not write `with(Console, Io)` (redundant because `Io = Console + Fs`) or `with(Io)` when only `Fs` is used.
- `Fs::*` functions return `Result[T, IoError] with(Fs)`. Use postfix `?` to propagate errors as `Failed[IoError]`:
  ```gob
  fn load_digits(path: String) -> Vec[u64] with(Fs, Failed[IoError]) {
    Fs::read_to_string(path)?
      .bytes()
      .filter(|b| b'0' <= b && b <= b'9')
      .map(|b| widen[u64](b - b'0'))
      .collect()
  }
  ```
- Never apply `?` directly to `Option[T]`. Convert explicitly via `Option::ok_or(opt, err)?`.

### 4.5 FBIP (Functional But In-Place) & Memory Hygiene

- When updating a `Vec` in place inside a `fold`, bind any value read from the `Vec` to a local `let` **before** passing the `Vec` to `.set(...)`, so the reference count stays `1` and avoids copy-on-write. Use `.get(idx)` for non-trapping `Option[T]` lookup (`bits[idx]` returns `u64` directly and traps on out-of-bounds):
  ```gob
  fn _set_bit(bits: Vec[u64], idx: usize) -> Vec[u64] {
    let word_idx = idx / 64;
    let word = bits.get(word_idx).get_or(0);
    let mask = 1u64 << widen[u64](idx % 64);
    bits.set(word_idx, word | mask)
  }
  ```
- When keeping a small `Slice[T]` extracted from a large `Vec[T]` beyond a short scope, detach it with `s.to_vec()` so the large backing buffer can be freed.

### 4.6 Literals & Multi-Line Strings

- Unsuffixed integer literals infer contextually from expected types (e.g., `xs[0]`, `0..len(xs)`, `idx % 64`, `format_fixed(x, 9)`) and default to `i64` only when unconstrained; add suffixes (`0u64`, `13usize`) when unconstrained or disambiguating (concrete `i64 -> usize` is still `E0202`; negative literal on unsigned is `E0103`).
- Use `b'...'` for ASCII byte constants (`u8`), never `char` subtraction.
- Use `""" ... """` (interpolated) or `r""" ... """` (raw) for multi-line strings. Align the closing `"""` to the desired base indentation; never place non-whitespace characters before the closing `"""` or outdent non-empty lines to the left of it.
