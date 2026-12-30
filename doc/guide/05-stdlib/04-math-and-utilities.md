# Math, Utilities, and Remaining Modules

## `std::math`

Opt-in module (`use std::math::{...};`, `use std::math;`, or `std::math::*`).

- Constants: `PI`, `TAU`, `E` (`f64`).
- Integer and modular (unsigned `u64` unless noted): `gcd`, `lcm`, `extended_gcd(i64, i64) -> (i64, i64, i64)`, `mod_inv(a, m) -> Option[u64]`, `mod_pow(base, exp, modulus)`, `pow_u64(base, exp: u32)`, `isqrt`, `icbrt`, `binomial(n, k)`.
- Bit intrinsics overloaded over `u32` / `u64` / `usize`: `popcount`, `leading_zeros`, `trailing_zeros`, `next_power_of_two`.
- Portable `f64` math: `sqrt`, `cbrt`, `hypot`, `lerp`, `to_radians`, `to_degrees`, `floor`, `ceil`, `round`, `abs`, `ln`, `log2`, `log10`, `exp`, `sin`, `cos`, `tan`, `atan2`. Signed integer absolute value uses Prelude `Signed::abs`.

## `std::bigint`

Opt-in arbitrary-precision signed integers (`use std::bigint::BigInt;` or direct `std::bigint::*`). The runtime archive is linked only when `BigInt` operations remain reachable.

- Conversion: `from_i64`, `from_u64`, checked narrowings `to_i64` / `to_u64 -> Option`, `to_f64`, `is_zero`, `signum`.
- Arithmetic: `add`, `sub`, `mul`, `div` (truncated toward zero), `rem`, `neg`, `abs`, `pow(base, exp: u32)`, `gcd`, `mod_pow`, `bit_len`.
- Traits: `Eq`, `Ord`, `Hash`, `Show`, `Numeric` (`+ - * / %`, unary `-`, `sum`, `product`), `Parse`, `ParseRadix`.

## `std::float`

Explicit IEEE 754 helpers (`use std::float;` or `std::float::*`); not Prelude-visible.

- `is_nan`, `is_finite`, `ieee_eq` (raw IEEE equality: `NaN != NaN`, `-0.0 == +0.0`), `minimum`, `maximum`, `clamp` (propagates NaN, orders `-0.0 < +0.0`), `format_fixed(x, digits)`.
- Standard operators and `Ord`/`Hash` on `f32`/`f64` use Gobln's unified total order (`-Inf < finite < +Inf < NaN`, `-0.0 == +0.0`), so `x.clamp(lo, hi)` is total-order `Ord::clamp`, while `float::clamp(x, lo, hi)` is the IEEE version (qualified because `x.clamp(...)` is occupied by `Ord`).
- The other `float::*` helpers also work as methods on an `f64`: `x.is_nan()`, `x.is_finite()`, `x.ieee_eq(y)`, `x.minimum(y)`, `x.maximum(y)`, `x.format_fixed(digits)`. `x.format_fixed(digits)` traps when `digits > 1024`.

## `std::sort`

Stable iterative bottom-up merge sort (`O(n log n)` worst case, `O(n)` auxiliary buffer, no recursion overflow) using the `Ord::cmp` convention (`fn(T, T) -> Ordering`): `merge_sort`, `merge_sort_by`, `merge_sort_by_key`, `is_sorted`, `is_sorted_by`.

## `std::error`

Structured errors and `Failed[E]` interop. `Error` and `ErrorKind` are Prelude-visible.

- `Error = (kind: ErrorKind, message: String, cause: Option[String] = None) derive(Eq, Show)`.
- `ErrorKind`: `NotFound`, `PermissionDenied`, `AlreadyExists`, `InvalidInput`, `InvalidData`, `UnexpectedEof`, `TimedOut`, `Interrupted`, `Unsupported`, `Io`, `Other`.
- Constructors: `error::new(kind, message)`, `error::other(message)`, `error::with_cause(message, cause)`, `error::context("msg", || { ... })`.
- Interop: `r.map_err(f)`, `r.or_fail()`, `opt.ok_or(err)`, `Failed::fail`, `Failed::raise`, `Failed::catch` / `catch`, and `to_error` conversions from `ParseError` (`e.to_error()`), `IoError` (`e.to_error()`), and `CliError` (`err.to_error()`).

```gobln
use std::error;

fn parse_port(raw: String) -> u16 with(Failed[Error]) {
  raw.trim().parse[u16]().map_err(ParseError::to_error).or_fail()
}
```

## `std::hasher`

Deterministic streaming `Hasher` for custom `impl Hash` implementations: `hasher::new()` (constructor), `hasher::new_seeded(seed)`, chained method calls `h.write_string(...)`, `h.write_bool(...)`, `h.write_{char,i32,i64,u8,u16,u32,u64,usize,f32,f64}(...)`, and `h.finish() -> u64`. It is a fixed-size value type with zero heap allocation; floats are canonicalized (`-0.0` to `+0.0`, NaN canonicalized).

## `std::ffi`

Safe C ABI FFI primitives isolated under `with(Ffi)`. This module has no documented declarations at v0.1.2; it holds the effect boundary for FFI.

## `std::cmdopt`

Declarative CLI parser (detailed in [Data Structures and Iteration](../04-language/07-data-structures-and-iter.md)). Constructors and builders: `cmdopt::command`, `cmdopt::flag`, `cmdopt::opt`, `cmdopt::pos`, then dot-call chains `cmd.version(...)`, `cmd.about(...)`, `cmd.subcommand_required()`, `cmd.add_flag(...)`, `cmd.add_opt(...)`, `cmd.add_pos(...)`, `cmd.add_subcommand(...)`, `f.short(c)`, `f.help(msg)`, `f.global()`, `o.short(c)`, `o.help(msg)`, `o.value_name(name)`, `o.env(key)`, `o.default_val(val)`, `o.required()`, `o.multiple()`, `o.global()`, `p.help(msg)`, `p.required()`, `p.multiple()`. Parse/extract API: `cmd.parse_argv(argv)`, `cmd.parse_with_env(env)`, `m.has_flag(long)`, `m.flag_count(long)`, `m.get_opt[T](long)`, `m.require_opt[T](long)`, `m.get_opt_or[T](long, fallback)`, `m.get_opts[T](long)`, `m.get_pos[T](name)`, `m.require_pos[T](name)`, `m.get_pos_or[T](name, fallback)`, `m.get_pos_many[T](name)`, `m.subcommand()`, `m.subcommand_name()`, `m.subcommand_matches()`, `cmd.render_usage()`, `cmd.render_help()`, `err.format_cli_error()`, `err.to_error()`, plus the effectful runner entry points `cmdopt::run(cmd)` and `cmdopt::unwrap_or_exit(cmd, res)`. `enum CliError` covers help/version requests, unknown flags/options/subcommands, missing values/required arguments, unexpected positionals, and invalid values.

## `std::testing`

Prelude-visible assertion primitives for `test "..." { ... }` blocks and `gob test`: `assert(cond: bool)` and `assert_eq[T: Eq + Show](actual, expected)`. Failure traps with a diagnostic that prints both values via `Show`.

## Full module index

All 31 documented `std::` modules (matching `doc/ai/stdlib.md`):

- Runtime and I/O: `std::async`, `std::io`, `std::sys`, `std::shell`, `std::html`.
- Data and text: `std::string`, `std::path`, `std::regex`, `std::iter`, `std::sort`, `std::cmdopt`.
- Collections: `std::collections::arena`, `array`, `bitset`, `deque`, `grid`, `heap`, `map`, `nonempty`, `priority_queue`, `set`, `slice`, `sorted_map`, `vec`.
- Numbers and low-level: `std::math`, `std::bigint`, `std::float`, `std::hasher`, `std::ffi`.
- Errors and tests: `std::error`, `std::testing`.

Count: 5 + 6 + 13 + 5 + 2 = 31. `stdlib/prelude.gob` and `stdlib/traits.gob` are support modules, not documented sections.
