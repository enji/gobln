# Prelude and Overview

The standard library has **31 documented modules** (plus `stdlib/prelude.gob` and `stdlib/traits.gob`). Every module is documented with `///` doc comments in its `.gob` source, and the generated signature index lives in `doc/ai/stdlib.md`.

## The Prelude

`stdlib/prelude.gob` re-exports **70 symbols** into every module without `use`. They must stay in sync with the compiler's Prelude table (`70/70`), enforced by `gob doc --check` and `cargo test`.

Prelude groups:

- **Built-in types:** `Option` (`Some`, `None`), `Result` (`Ok`, `Err`), `Step` (`Continue`, `Stop`), `Array`/`array`, `Vec`/`vec`, `Slice`, `RangeFrom`, `Ordering`.
- **Closed built-in traits:** `Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath`.
- **`std::error`:** `Error`, `ErrorKind`, `and_then`, `get_or`, `get_or_else`.
- **`std::io`:** `Console`, `Fs`, `Io`, `eprint`, `eprintln`, `print`, `println`.
- **`std::iter`:** `all`, `any`, `cartesian`, `chain`, `chunks`, `collect`, `converge`, `count`, `drop`, `drop_while`, `each`, `eachb`, `event_loop`, `filter`, `filter_map`, `find`, `find_map`, `flat_map`, `flatten`, `fold`, `foldb`, `is_empty`, `len`, `map`, `max`, `min`, `nth`, `position`, `product`, `rev`, `saturating_sub`, `scan`, `scanb`, `skip_while`, `step_by`, `sum`, `take`, `take_while`, `unfold`, `windows`, `zip`, `zip_with_index`, `Ordering`.
- **`std::path`:** `Path`.
- **`std::shell`:** `Shell`.
- **`std::string`:** `ParseError`, `to_string`.
- **`std::async`:** `Async`.
- **`std::testing`:** `assert`, `assert_eq`.

## Naming conventions

- Modules are lowercase `snake_case` (`std::collections::map`, `std::math`).
- Types, enum variants, traits, and effects are `PascalCase` (`IoError`, `ErrorKind::NotFound`, `Shell::open`).
- Functions and constants are `snake_case`; constants are usually `SCREAMING_SNAKE_CASE` (`std::math::PI`).
- Dot-call sugar resolves on the receiver's defining module and via controlled first-argument ADL: `s.trim()`, `xs.push(1)`, `m.insert(k, v)`.

## How to browse the library

`gob query` is the fastest way to look up signatures and notes:

```sh
gob query Shell::open              # one symbol
gob query Fs::append IoError       # several symbols
gob query --full String            # notes, examples, file:line:col
gob query --search "sort stable"   # weighted keyword search
gob query --list                   # 7-column TSV of all 498 rows
gob query --list --json            # JSON array
```

`gob query --list` currently reports **498 rows**: 243 `builtin` rows and 255 `stdlib` rows. By kind they are 419 `fn`, 39 `effect_op`, 22 `type`, 8 `effect`, 7 `enum`, and 3 `const`. Effect operations appear as `effect_op` entries (for example `Shell::open`, `Fs::metadata`, `Console::println`).

- `builtin` rows are compiler/runtime primitives declared as `builtin fn` in `stdlib/*.gob` (including type-directed operations and closed-trait methods).
- `stdlib` rows are ordinary `.gob` functions, types, enums, effects, and constants.
- `--stdlib-only` disables project `gob.toml` auto-detection; `--stdlib-dir <DIR>` overrides the source directory.

## Built-in traits

Gobln has a closed set of first-order built-in traits; users cannot declare `trait` items or inherent `impl Type { ... }`. Custom `impl Trait for Type` is allowed only for the closed traits on user-defined nominal types in their defining module, with pure methods and no duplicate `derive` (except built-in-only `AsPath`, `Float`, and `Signed`).

- `Eq` — `==`, `!=`, `Eq::eq`; floats use unified total order (`-0.0 == +0.0`, one NaN class); derivable, feeds `xs.dedup()`.
- `Ord` — `<`, `<=`, `>`, `>=`, `Ord::cmp -> Ordering`, `max`, `min`, `clamp`; requires `Eq`; floats order `-Inf < finite < +Inf < NaN`.
- `Hash` — deterministic streaming `Hasher`; `Hash::hash(x) -> u64`; floats canonicalize `-0.0` and NaN.
- `Show` — `to_string(x)` and `"{x}"` interpolation; floats use shortest round-trip formatting; excludes `Id[_]`, `Map`, `Set`.
- `Numeric` — `+ - * / %`, `sum`, `product`; built-in for the integer/float primitives and `BigInt`; manual `impl` must define all 8 methods.
- `Parse` — strict `s.parse[T]()` (no trimming); built-in for integers, `f32`/`f64`, `bool`, `String`, `BigInt`.
- `ParseRadix` — strict radix parsing (`2..=36`) via `s.parse_radix[T](radix)`.
- `AsPath` — zero-copy path normalization (`AsPath::as_path(p) -> Path`); built-in for `Path` and `String`; no manual impl.
- `Float` — IEEE 754 classification and helpers; built-in for `f32`/`f64` only.
- `Signed` — `abs`, `signum`, sign predicates; built-in for `i32`, `i64`, `BigInt` only.
- Derive-only markers: `derive(Discriminant)` on enums, `derive(CRepr)` on records.
