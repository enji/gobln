# Gobln Coding Standard (AI Reference)

> **Scope:** This document applies strictly to writing **Gobln (`.gob`)** application and library code. Do NOT apply Rust, TypeScript, or Python conventions here.

Gobln follows **Canonical Form**—one canonical representation per concept. Follow every rule below strictly so generated code is uniform and ready for the formatter.

---

## 1. Hard Syntax Invariants (Never Violate)

| Forbidden (Do NOT write)                                                  | Canonical Gobln                                                                                                                                                                                                                                                                                                                                                                                                  |
| ------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `pub mod`, `pub impl`, `trait Foo`, `impl MyType { ... }`                 | `pub` is forbidden inside `stdlib/*.gob` and on `mod`/`impl` (accepted on user `fn`/`type`/`enum`/`const`/`effect`; omit unless needed and use `_` prefix for private helpers). No user `trait` or inherent `impl`; custom `impl Trait for Type` is allowed **only** for the closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath` — excluding built-in-only `AsPath`) |
| `struct Foo { x: i64 }`, `Foo { x: 1 }`, `(x: 1)`                         | `type Foo = (x: i64);` constructed via `Foo(1)`, `Foo(x: 1)`, or `let f: Foo = (1,);`                                                                                                                                                                                                                                                                                                                            |
| `Vec<i64>`, `Result<T, E>`                                                | `Vec[i64]`, `Result[T, E]`                                                                                                                                                                                                                                                                                                                                                                                       |
| `Fs.read_to_string`, `Option.Some`                                        | `Fs::read_to_string`, `Some` (unqualified in prelude)                                                                                                                                                                                                                                                                                                                                                            |
| `Vec::push(xs, x)`, `Math::gcd(a, b)`, `x.math::gcd(b)`, `xs \|> push(x)` | Lowercase module qualifiers (`vec::push`, `math::gcd`) or dot-call sugar (`xs.push(x)`, `x.(math::gcd)(b)`)                                                                                                                                                                                                                                                                                                      |
| `let mut x = 0;`                                                          | Immutable `let` only (transform via `fold` / `foldb`)                                                                                                                                                                                                                                                                                                                                                            |
| `for`, `while`, `loop`                                                    | `fold`, `foldb`, `each`, `eachb`, `find`, `find_map` (local `return` is supported for early exits; prefer tail expressions)                                                                                                                                                                                                                                                                                      |
| `async` / `await`                                                         | Synchronous code only (concurrency lives in the host)                                                                                                                                                                                                                                                                                                                                                            |
| `enumerate()`                                                             | `zip_with_index()` — yields `(item, index: usize)`                                                                                                                                                                                                                                                                                                                                                               |
| `sliding(xs, n)`                                                          | `windows(xs, n)`                                                                                                                                                                                                                                                                                                                                                                                                 |
| `'9' - '0'` (`char` arithmetic)                                           | `string::bytes()` with `b'0'` (`u8` arithmetic)                                                                                                                                                                                                                                                                                                                                                                  |
| `let x: u64 = 1i64;` / non-numeric `x as T`                               | Prefer `widen[T](x)`, `narrow[T](x)`, `bitcast[T](x)`, `retag[T](x)` (primitive numeric `x as T` is allowed; non-numeric `as` fails)                                                                                                                                                                                                                                                                             |
| `__helper` (double underscore prefix)                                     | Reserved for compiler internals; forbidden in user code                                                                                                                                                                                                                                                                                                                                                          |

---

## 2. Formatting Rules (Canonical Style)

### 2.1 General Layout

- **Indentation:** 2 spaces (no tabs).
- **Maximum line width:** 120 characters.
- **Trailing commas:** Required on all multi-line delimited lists (`[...]`, `(...)`, `{...}`). Never use leading-comma style.
- **Blank lines:** At most 1 consecutive blank line inside function bodies to separate logical groups of `let` bindings.

### 2.2 Type Definitions & Construction (Named Tuples)

- Define structured records using named tuple `type` aliases (Gobln has no `struct` keyword). Always terminate `type` declarations with `;`:
  ```gob
  type Sieve = (bits: Vec[u64], sieve_size: usize, upperbound: usize);
  ```
- Construct nominal `type` records with positional `Sieve(bits, sz, ub)`, declaration-order named `Sieve(bits: bits, sieve_size: sz, upperbound: ub)`, or expected-type tuple literals `let s: Sieve = (bits, sz, ub);`. Never reorder named fields, mix positional+named arguments, or use brace syntax `Sieve { ... }`.
- If a named tuple `type` definition exceeds 120 characters, expand its fields to one per line (2-space indent) with a trailing comma, and place `);` on the closing line:
  ```gob
  type BuildConfig = (
    root_dir: String,
    target: String,
    checked_arithmetic: bool,
    cache_dir: Option[String],
  );
  ```

### 2.3 Dot-Call Chains (`.`) — Receiver-First Chaining

- Keep short, single-step dot calls inline:
  ```gob
  let next = xs.push(x);
  let total = win.product();
  ```
- For multi-line dot-call chains at statement level (including `let` bindings and block return expressions), indent each continuation `.` by 2 spaces and wrap range/binary/unary receivers in parentheses (`(0..10)`, `(a + b)`):
  ```gob
  let digits = input
    .bytes()
    .filter(|b| b'0' <= b && b <= b'9')
    .map(|b| widen[u64](b - b'0'))
    .collect();
  ```
- Inside a multi-line lambda passed to a chain step, indent only the lambda body by 2 spaces and return the following `.` to the chain's continuation column:
  ```gob
  let result = (0..limit)
    .fold(init_bits, |b, i| {
      if _has_bit(b, i) {
        b
      } else {
        _mark_prime(b, i)
      }
    })
    .len();
  ```
- Inside a braceless `match` arm, indent `.` by 2 spaces relative to the arm pattern:
  ```gob
  match maybe_input {
    Some(text) -> text
      .bytes()
      .collect(),
    None -> [],
  }
  ```

### 2.4 Function Signatures — Clause-First Progressive Wrapping

A function signature has up to four clauses after `fn <name>`: type parameters `[...]`, parameters `(...)`, return type `-> ReturnType`, and effect clause `with(...)`.

- **Stage 0 (Single line):** Keep the entire signature and opening `{` on one line if it fits within 120 characters:
  ```gob
  fn read_text(path: String) -> Result[String, IoError] with(Fs) {
    Fs::read_to_string(path)
  }
  ```
- **Multi-line brace rule:** Whenever a function signature spans multiple lines, place the opening `{` on its own line at the declaration's column (0 extra indent). For bodyless declarations (`effect` operations or `stdlib/` `builtin fn` stubs), terminate the final clause line with `;`.
- **Stage 1 (`with` clause first):** If moving only `with(...)` onto a 2-space indented line allows the rest of the signature to fit within 120 characters, break only before `with(...)`:
  ```gob
  fn load_config(path: String, fallback_path: String) -> Result[Config, ParseError]
    with(Fs, Console, Failed[IoError])
  {
    ...
  }
  ```
  ```gob
  // Bodyless declaration
  fn read_to_string(path: String) -> Result[String, IoError]
    with(Fs);
  ```
- **Stage 2 (Clause-per-line):** If the signature still exceeds 120 characters, keep `fn <name>` on the first line and place each present clause on its own 2-space indented line:
  ```gob
  fn transform
    [T: Eq + Show, U: Ord, E: Show]
    (xs: Vec[T], f: fn(T) -> Result[U, E])
    -> Result[Vec[U], E]
    with(Failed[E])
  {
    ...
  }
  ```
- **Stage 3 (Expand overflowing clauses only):** If any individual clause in Stage 2 still exceeds 120 characters, expand **only** that clause's items to one per line (+2 spaces, total 4 spaces) with a trailing comma, placing its closing delimiter at the 2-space clause column:
  ```gob
  fn transform
    [T: Eq + Show, U: Ord, E: Show]
    (
      xs: Vec[T],
      f: fn(T) -> Result[U, E],
      options: TransformOptions,
      fallback: Vec[U],
    )
    -> Result[Vec[U], E]
    with(Failed[E])
  {
    ...
  }
  ```

---

## 3. Naming & Visibility Conventions

- **Types, Built-in Traits, Enums, Variants, Effects:** `PascalCase` (`BigInt`, `Sieve`, `IoError`, `Eq`, `Show`, `Fs`, `Io`, `Console`, `Sys`).
- **Modules, Functions, Local Variables, Parameters, Tuple Fields:** `snake_case` (`math`, `vec`, `string`, `max_adjacent_product`, `sieve_size`).
- **Visibility (Convention Only):** `pub` is forbidden in `stdlib/*.gob` and on `mod`/`impl` (accepted on user `fn`/`type`/`enum`/`const`/`effect`; omit unless needed). Prefix file-private helper functions with a single underscore (`_get_prime`, `_set_bit`). Note that `_` suppresses unused warnings for **local variables and parameters only**—it does not suppress dead-code warnings on top-level functions.
- **Double underscore (`__`):** Strictly forbidden in user code (reserved for compiler/runtime symbols).
- **Prelude variants:** Always write `Some`, `None`, `Ok`, `Err`, `Continue`, `Stop` unqualified in expressions and `match` patterns. Never write lowercase `none`, `some`, `ok`, `err`, `continue`, or `stop` as bare `match` patterns (compile error).

---

## 4. Canonical Idioms

### 4.1 Empty `Vec` Initialization

Default to the empty literal `[]` instead of `vec::new[T]()`.

- Annotate the `let` binding when the element type cannot be inferred:
  ```gob
  let init: Vec[i64] = [];
  ```
- Omit the annotation when inferred from context (return value, function argument, `fold` accumulator):
  ```gob
  let collected = xs.fold([], |acc, x| acc.push(x));
  ```
- Use `vec::new[T]()` only when an inline expression cannot infer `[]` without an awkward temporary `let`.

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
