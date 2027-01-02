# Gobln Cautions and Syntax Guardrails

> Scope: Writing user applications in the Gobln language (`.gob`).
> Avoid importing Rust or object-oriented habits into Gobln code.

This document lists common syntax traps, forbidden constructs, and code-generation pitfalls in Gobln.

---

## 1. Do Not Write Rust or OOP Habits

- **Generics use `[]`, never `<>`:**
  - Good: `Vec[i64]`, `Option[String]`, `Result[String, IoError]`, `deque::new[i64]()`
  - Bad: `Vec<i64>`, `Result<String, IoError>`, `Vec::new::<i64>()`
- **Static paths use `::`, value operations use `.`:**
  - Good: `use std::io::Fs;`, `Fs::read_to_string(path)`, `Some(x)`, `vec::push(xs, 1)`, `x.len()`, `p.x`
  - Bad: `use std.io.Fs;`, `Fs.read_to_string(path)`, `Option.Some(x)`, `vec.push(xs, 1)`, `x.math::gcd(y)`
- **Match arms use `->`, never `=>`:**
  - Good: `match opt { Some(v) -> v, None -> 0 }`
  - Bad: `match opt { Some(v) => v, None => 0 }`
- **No custom `trait` declarations or inherent `impl Type { ... }` blocks:** `trait`, inherent `impl MyType { ... }`, method-receiver `self`/`&self` (note: `self` is contextual only inside `use path::{self, Item};`), `for` loops, and the pipeline operator `|>` are forbidden (`E0109_FORBIDDEN_CONSTRUCT`). Custom `impl Trait for Type` is allowed **only** for the closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath` — excluding built-in-only `AsPath`) on user-defined types in their defining module, with strictly pure methods and no duplicate/`derive` conflicts (`E0204`, `E0304`, `E0305`, `E0306`). For `Hash`, implement `fn hash_into(x: T, h: Hasher) -> Hasher` (not 1-arg `fn hash`). For `Numeric`, `Parse`, and `ParseRadix`, `derive(...)` is forbidden and all required methods must be implemented. Call regular functions via lowercase module qualifiers (`vec::push(xs, x)`, `math::gcd(a, b)`) or Koka-style dot-call sugar (`xs.push(x)`, `x.(math::gcd)(b)`).
  - Good: `type Point = (x: i64, y: i64) derive(Eq, Show);`, `impl Hash for Point { fn hash_into(p: Point, h: Hasher) -> Hasher { h.write_i64(p.x).write_i64(p.y) } }`, `xs.push(x)`, `x.(math::gcd)(y)`
  - Bad: `Vec::push(xs, x)`, `Math::gcd(x, y)`, `x.math::gcd(y)`, `trait Foo { ... }`, `impl MyType { fn foo(self) {} }`, `impl Hash for Point { fn hash(p: Point) -> u64 { 0u64 } }`, `type V = (x: i64) derive(Numeric);`
- **Pass Rust-style lambdas inside `(...)`:** Do not write `{ x -> ... }` or trailing blocks outside parentheses.
  - Good: `xs.filter(|x| x > 0)`, `transaction(|| { ... })`
  - Bad: `xs.filter { x -> x > 0 }`, `transaction { ... }`
- **No mutable bindings, loops, `null`, or pointer types:** `mut`, `var`, `for`, `while`, `loop`, `break`, `continue`, `goto`, `null`, `nil`, and compound assignments (`+=`, `-=`, `&=`, `|=`, etc.) are forbidden.
  - Use `const NAME: Type = expr;` at module scope (top-level `let` is removed; type annotation required; pure expressions only, no effects/cycles). Local `const` is forbidden — use `let x = expr;` inside blocks.
  - Reassigning an existing binding (`x = expr;`) is illegal; local-to-local `let` rebinding is allowed, but shadowing types, traits, effects, `const`, or in-scope enum variants is forbidden (`E0204`).
  - In `match` (Rule M2), compare against `const` values with a guard (`v if v == LIMIT -> ...`), never as bare patterns (`LIMIT -> ...`).
  - Prefer tail expressions for normal returns; use Rust-style local `return expr;` (or bare `return;` for `()`) for early exits — it exits only the innermost `fn` or closure (including fused-loop closures like `foldb`, where `return Stop(acc)` exits only the step closure), cannot cross a `handle` body or arm boundary, and is forbidden inside `const` initializers (`E0208_INVALID_OPERATION`).
  - Do not reach for `Box`, `Rc`, `Arc`, `RefCell`, or references; use `Arena[T]` + `Id[T]` for graphs or cyclic structures.
  - Use bounded/breakable traversals (`each`, `eachb`, `fold`, `foldb`, `scan`, `scanb`, `map`, `filter`, `collect`) instead of loops.
  - **Capturing lambdas (Tier 1 fast path & Tier 2 fat closures):** Lambdas may capture immutable enclosing locals everywhere — local calls, fused loops, and specializable HOFs stay unboxed (Tier 1), while escaping lambdas (returning from `fn`, storing in `Vec`/tuples/structs/`Option`/`Result`, merging across `if`/`match`, recursive/unspezializable HOFs) automatically box into 2-word fat closures `(code, env_ptr)` with Perceus `env_drop` (Tier 2). Named local `fn`s remain strictly non-capturing (`E0208_INVALID_OPERATION`), and `extern "C"` FFI callbacks reject capturing closures (`E0214_INVALID_FFI`).

---

## 2. Constructors, Declarations, Naming, and Literals

- **Place `use` statements at the top of the file:** `use` inside functions/blocks or after declarations is a syntax error, and wildcard imports (`use mod::*;`) are forbidden.
- **Canonical empty parameters, Unit returns, and `main`:**
  - Omit `-> ()` on `fn` and `effect` declarations (`fn log(msg: String) with(Console)`), though function types (`cb: fn(i64) -> ()`) still require `-> ()`.
  - Write zero-arg functions/calls/lambdas as `fn f()`, `f()`, and `|| expr` — never `fn f(_: ())`, `f(())`, or `|()| expr`.
  - `main` must be `fn main()` or `fn main() with(...)` (no parameters, Unit return; `fn main() -> i64` is forbidden).
- **Capitalize prelude constructors:** Use `Some(v)`, `None`, `Ok(v)`, `Err(e)`, `Continue(s)`, `Stop(r)`. Lowercase `some`, `none`, `ok`, `err`, `continue`, or `stop` in `match` arms is a compile error.
- **Nominal record construction rules (`type`):**
  - Good: `Point(1, 2)`, `Point(x: 1, y: 2)` (declaration order only), `OptSpec(help: "version")` (omitting fields with defaults), `ParseErr("invalid")`, or expected-type `let p: Point = (1, 2);`.
  - Bad: `Point { x: 1, y: 2 }` (brace literal), `(x: 1, y: 2)` (anonymous named tuple), `Point(y: 2, x: 1)` (out-of-order labels), `Point(1, y: 2)` (mixed positional+named), `let Point(x, y) = p;` (type-name record pattern — use `let (x, y) = p;`), `Err(err: "invalid")` (named arg on unnamed enum variant), or `foo(x: 1)` (named arg on regular function).
- **First-argument overloading:** Same-named user/imported functions are permitted only when their first parameter types are distinct (e.g., `scale(v: Vec3, s: f64)` and `scale(v: Vec2, s: f64)`). Conflicting first-parameter types fail with `E0204_DUPLICATE_DEFINITION`; disambiguate with `Type::fn(...)` or an explicit annotation.
- **`Vec` initialization (`vec::new()` and `[]` are both idiomatic; annotate non-empty `Vec` literals):**
  - Use `vec::new()` / `vec::new[T]()` when creating an empty `Vec`, clarifying intent, or matching other module constructors (`map::new()`, `set::new()`).
  - Use `[]` / `[a, b]` when elements are present or when contextual type inference makes it concise (e.g., `let xs: Vec[i64] = [];`, `fold([], ...)`, `let ys: Vec[i64] = [1, 2, 3];`).
  - Untyped `[a, b, c]` infers fixed-size `Array[T, N]`, so `Vec` methods like `.append(...)` fail with `E0203_UNDEFINED_SYMBOL` unless annotated as `Vec[T]`.
- **Use canonical standard library names and signatures:**
  - Prelude re-exports `print`, `println`, `eprint`, and `eprintln` (`with(Console)`, delegating to `Console::*`; `Console::read_line` stays qualified). Always use lowercase module qualifiers (`math::gcd`, `math::PI`, `vec::new()`, `string::from_bytes`, `bigint::from_i64`, `map::new()`, `set::new()`); PascalCase is strictly for Effects (`Console`, `Fs`, `Sys`, `Clock`) and Types/Enums (`ErrorKind`, `ParseError`).
  - Call `Shell::run(program, args)` (returns `Result[CmdOutput, IoError]`, `code: Option[i32]`) or `Shell::run_with(program, args, opts)` (with `CmdOptions` / `shell::default_options()`); single-string `Shell::run` and `Shell::exec` do not exist.
  - Use `zip_with_index(xs)` (yielding `(T, usize)`), not `enumerate`.
  - Use `get_or` / `get_or_else` / `and_then` (or `Option::*` / `Result::*`), not `unwrap_or` / `unwrap_or_else`.
  - Use `to_string(x)` (or `"{x}"`) for any `Show` type, and `derive(Eq, Ord, Hash, Show)` or custom `impl` for the closed built-in traits (excluding built-in-only `AsPath`; no user `trait` or inherent `impl`).
  - Use range literals `a..b` / `a..=b` / `a..`, not `range(a, b)`.
  - There is no `StringBuilder`; build strings with `string::with_capacity`, `string::append`, `string::push_char`, and `string::join`.
- **Numeric types, conversions, and floats:**
  - Indices and lengths use `usize`. Do not mix `usize` and `i64` (or other numeric types) without an explicit conversion (`widen[T](x)`, `narrow[T](x)`, `bitcast[T](x)`, or primitive numeric `as`; non-numeric `as` casts and legacy `convert[T](x)` are forbidden).
  - Use `bitcast[T](x)` only for same-bit-width numeric bit reinterpretation (`f32 <-> u32`/`i32`, `f64 <-> u64`/`i64`, `i32 <-> u32`, `i64 <-> u64`), and `retag[T](x)` only for zero-cost identical-layout/identical-RC nominal or phantom types (`Id[User] -> Id[Admin]`, `Point -> Velocity`).
  - Float literals require digits on both sides of `.`: write `0.0` or `0.5`, never `0.` or `.5`. Standard `==`/`<`/`Ord::cmp`/`Hash` on `f32`/`f64` use unified total order (`-0.0 == +0.0`, `NaN == NaN`, `+Inf < NaN`); use `std::float` (`float::is_nan`, `float::is_finite`, `float::ieee_eq`, `float::minimum`, `float::maximum`, `float::clamp`) when raw IEEE 754-2019 behavior is needed.
  - `float::format_fixed(x, digits: usize) -> String` (`f32`/`f64`, also `x.format_fixed(digits)` via ADL; lossless `f32 -> f64` widening) uses round-half-to-even and traps when `digits > 1024`.
  - **SIMD `v.rsqrt_approx()` domain & target divergence:** Always call as a dot-call method `v.rsqrt_approx()` (`T::rsqrt_approx(v)` is not accepted). Valid domain is positive finite lanes (`x > 0.0`). For `f32x4` and `f32x8`, unmasked results for `x <= 0.0`, `NaN`, and `+Inf` diverge across targets; always mask when those values can occur using ordered `gt` and an exact `+0.0` false arm (e.g., `f32x8::select(r2.gt(eps_v), r2.rsqrt_approx(), zero_v)` or `f32x4::select(r2.gt(eps_v), r2.rsqrt_approx(), zero_v)` with finite `eps_v > 0.0` and `zero_v = f32x8::splat(0.0f32)` / `f32x4::splat(0.0f32)`). For `f64x2`, `v.rsqrt_approx()` stays strict `1.0 / sqrt(x)` on both LLVM and Wasm (no `arcp afn`, no AVX+FMA `vrsqrtps`). On `x86-64` AVX+FMA native, the backend folds `0.5^3` scaling into a constant `dt` for `f32x8` only when `select(r2 > eps, rsqrt_approx(r2), +0.0)` uses an exact `+0.0` false arm and finite `eps >= 1.0e-24f32` (in a single-use, single-block `^3 * other * dt` chain).

    | Input `x` | `x86-64` AVX+FMA native (`vrsqrtps` + FMA-NR1)                | Baseline `x86-64` (`fdiv arcp afn 1.0, sqrt(x)`) | Wasm (`1.0 / sqrt(x)`) |
    | --------- | ------------------------------------------------------------- | ------------------------------------------------ | ---------------------- |
    | `+0.0`    | `NaN` (`vrsqrtps(+0.0) = +Inf`, `fma(-Inf, +0.0, 3.0) = NaN`) | `+Inf` (subject to LLVM `arcp afn` rewrites)     | `+Inf`                 |
    | `-0.0`    | `NaN` (`vrsqrtps(-0.0) = -Inf`, `fma(-Inf, -0.0, 3.0) = NaN`) | `-Inf` (subject to LLVM `arcp afn` rewrites)     | `-Inf`                 |
    | `< 0.0`   | `NaN`                                                         | `NaN`                                            | `NaN`                  |
    | `NaN`     | `NaN`                                                         | `NaN`                                            | `NaN`                  |
    | `+Inf`    | `NaN` (`vrsqrtps(+Inf) = +0.0`, `fma(-0.0, +Inf, 3.0) = NaN`) | `+0.0` (subject to LLVM `arcp afn` rewrites)     | `+0.0`                 |

  - Byte literals `b'...'` have type `u8`. Avoid `char` arithmetic; iterate with `string::bytes` or `string::chars`.
- **Comments and multi-line strings:**
  - Use `//` only (`/* ... */` is forbidden). Place `///` doc comments directly above top-level `fn`, `type`, `enum`, or `effect` with no blank line.
  - In `""" ... """` / `r""" ... """`, the closing `"""` line may contain only leading whitespace, and every non-empty body line must be indented at least as deeply as the closing `"""`.

---

## 3. Effects, `?`, and Termination Traps

- **Pure functions omit `with(...)`:** `with()` with no effects is a syntax error.
- **Do not apply `?` directly to `Option[T]`:** Convert to `Result` first (for example `Option::ok_or(opt, err)?` or `opt.(Option::ok_or)(err)?`).
- **Do not materialize or run full scans on unbounded ranges (`0..`) or `Unbounded` recipes:** `each`, `fold`, `collect`, `rev`, `sum`, `product`, `max`, `min`, `count`, and standalone unbounded transforms (`(0..).step_by(3)`, `(0..).flat_map(...)`, `chain(0.., xs)`, `zip(0.., 1..)`) reject `0..` and `Unbounded` recipes (`E0208_INVALID_OPERATION`) unless bounded first with `take`, `take_while`, or `zip` with a bounded input (`zip(0.., xs)` is bounded); alternatively consume directly with short-circuiting consumers (`eachb`, `foldb`, `find`, `find_map`, `position`, `nth`, `any`, `all`). `scan` and `scanb` return **lazy fused recipes** (not `Vec[S]`) — append `.collect()` to materialize, and remember they use Rust `scan` order (do not emit `init`).
- **Affine local recipe bindings are single-use and non-first-class:** There are no `Stream` / `Iterator` types. Never alias (`let s2 = s;`), reuse, branch-split, return, pass to regular `fn`s, store in containers, merge across `if`/`match`, consume inside a lambda/loop, cross a `handle` boundary with, or pass `unfold`/`scan`/`scanb`/bound recipes as the inner operand of `cartesian` (`E0208_INVALID_OPERATION`); materialize with `.collect()` instead. `rev` also rejects `MayTerminate` recipes (`unfold`, `scanb`, `take_while` on `Unbounded`).
- **Pass a positive `usize` step/size to `step_by`, `windows`, and `chunks`:** Passing `0` to `step_by(xs, step)`, `windows(xs, size)`, or `chunks(xs, size)` traps at runtime before loop entry. `windows` and `chunks` accept `Vec[T]` or `Slice[T]` only (materialize lazy sources with `.collect()` first).
- **Respect `Vec`, `Slice`, and `BitSet` bounds & length traps:** `vec::update(xs, idx, f)` traps if `idx >= len(xs)`, `vec::swap(xs, i, j)` traps if `i >= len(xs) || j >= len(xs)`, and `vec::slice(xs, start, end)` / `slice::slice(s, start, end)` trap if `start > end || end > len(...)`. `bitset::new(len)` / `bitset::ones(len)` take a fixed `usize` bit width (`bitset::len(bs)` returns bit width, distinct from `count_ones(bs)`); `bitset::get`/`set`/`clear`/`toggle` trap if `idx >= bitset::len(bs)`, and `bitset::and`/`or`/`xor` trap if `bitset::len(a) != bitset::len(b)`. `Array` (`std::collections::array`, stack-allocated for non-escaping locals, heap RC-promoted when escaping; direct `Array[fn(...) -> ..., N]` is rejected at parse time with `E0101_UNEXPECTED_TOKEN`) and `Vec` (`std::collections::vec`) plus their lowercase `array`/`vec` namespaces are in Prelude; `Slice` lives in `std::collections::slice` (re-exported in Prelude; `use std::collections::vec::Slice;` does not exist), `PriorityQueue` (max-heap) lives in `std::collections::priority_queue`, and `BitSet` lives in `std::collections::bitset`.
- **Direct `fn(...)` elements are rejected in `Map`, `SortedMap`, `Deque`, and `Grid` (`E0208_INVALID_OPERATION`):** `map::new`/`map::insert`/`collect` reject `fn(...)` keys and values, `sorted_map::new`/`sorted_map::insert` reject `fn(...)` keys and values, `deque::new`/`deque::push_back`/`deque::push_front`/`collect` reject `fn(...)` elements, and `grid::new`/`grid::set` reject direct `fn(...)` elements. Wrap the function in a `type` or `enum` (dropped via `drop_fn`), or store it in `Vec[fn(...)]`.
- **`Heap[T]` is restricted to signed-`i64`-safe scalar `Ord` elements (`E0208_INVALID_OPERATION`):** `heap::new` and `heap::push` accept only `i32`, `i64`, `u8`, `u16`, `u32`, `bool`, and `char`. For `String`, `u64`, `f64`, `usize`, `fn(...)`, structs, enums, or any other `Ord` type, use `std::collections::priority_queue::PriorityQueue[T]`.
- **Wasm32 `Vec[POD]` / `Slice[POD]` `Usize` wrap:** Pure-scalar flat POD structs (`MAX_INLINE_POD_BYTES = 128`, `MAX_INLINE_POD_FIELDS = 16`, natural alignment, stride floored at 4B) store unboxed inline inside `Vec[T]` / `Slice[T]`. On `Wasm32`, `usize` fields inside unboxed `Vec[POD]` / `Slice[POD]` occupy 4B (`i32`), so values above `u32::MAX` wrap to 32 bits (unlike boxed `StructPtr` where `usize` is 8B `i64`).
- **Use `std::math::*` directly or import `std::math`, and respect math overflow/domain traps:** `std::math` is not in Prelude; call `std::math::sqrt(x)` directly without `use` (or `x.(std::math::sqrt)()` — `|>` stays forbidden as `E0109`), or import via `use std::math::{...};` / `use std::math;` when using unqualified `sqrt` or short `math::*`. Float scientific notation requires a decimal point (`1.0e-12`, not `1e-12`). Runtime traps occur on `Signed::abs(i32::MIN)`, `Signed::abs(i64::MIN)`, `mod_inv`/`mod_pow` with modulus `0u64`, `lcm`/`pow_u64`/`binomial` on `u64` overflow, and `next_power_of_two` above half-max (`> 2^31` for `u32`, `> 2^63` for `u64`/`usize`). `round(x)` always rounds halfway cases away from zero (`round(2.5) == 3.0`, `round(-2.5) == -3.0`).
- **Bottom type `!`, `Error`/`ErrorKind`, and `std::sys` effect isolation:** `!` is valid in return/type positions (`-> !`, `Result[T, !]`) and coerces into any branch type, but cannot be used as a `type` record field (`E0208_INVALID_OPERATION`) and functions declared `-> !` must diverge on every path (`E0202_TYPE_MISMATCH`). Calling `Sys::args()`, `Sys::env(...)`, or `Sys::exit(...)` requires `with(Sys)`, `Sys::cwd()` requires `with(Sys, Failed[Error])` (catchable via `Failed::catch(|| Sys::cwd()) -> Result[String, Error]`), and `Sys::os()` / `Sys::arch()` are pure. Promote pure `Result[T, ParseError]` errors into `with(Failed[Error])` using `.map_err(to_error).or_fail()` (or `?`).
- **Strict `string::parse` / `parse_radix` and `string::split` empty-separator trap:** `parse[T]` and `parse_radix[T]` never trim leading or trailing whitespace (`" 42 ".parse[i64]()` returns `Err(ParseError::InvalidDigit)`); always compose `s.trim().parse[i64]()`. Specify the target type via `[T]` (`s.parse[i64]()`) or expected return type, otherwise `E0202_TYPE_MISMATCH` is reported. `string::split(s, sep)` traps at runtime if `sep == ""`; use `string::chars(s)` to iterate characters or `string::split_whitespace(s)` to split on whitespace. `ParseError` is in Prelude—do not redefine a custom `type ParseError` in user code.
- **Use `bigint::*` directly or import `bigint`, and respect `BigInt` domain traps:** `BigInt` is not in Prelude (`use bigint::BigInt;` or direct `bigint::*`) and its runtime is linked/emitted only when reachable post-DCE. Integer literals do not implicitly coerce to `BigInt`—construct via `bigint::from_i64`, `bigint::from_u64`, or `string::parse[BigInt]` / `string::parse_radix[BigInt]`. Runtime traps occur on `div` / `/` and `rem` / `%` with divisor `0`, and on `mod_pow(base, exp, modulus)` when `exp < 0` or `modulus <= 0`. Narrowing `to_i64` / `to_u64` returns `None` when out of range.
- **Mark non-structurally terminating loops/recursion with `with(Diverge)`:** Guarded reductions (`n / 2`, `n >> 1`, `n - 1`, `a % b`) and structural recursion can omit `with(Diverge)`.
