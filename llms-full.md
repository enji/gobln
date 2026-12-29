# Gobln Quick Reference (`llms-full.md`)

> Compact, verified reference for generating **Gobln (`.gob`)** programs.
> Gobln is a statically verified, purely functional language compiling to Wasm (WASI) and native binaries.

## 1. Forbidden vs. Required Syntax

| Forbidden (NEVER write) | Required Gobln |
| :--- | :--- |
| `pub fn`, `pub type`, `pub let` | No `pub` keyword; prefix file-private helpers with `_` |
| `let mut x = 0;` / `x = 1;` | Immutable `let` only (shadow with `let x = ...;` or use `fold`/`foldb`) |
| `for`, `while`, `loop`, `break`, `continue`, `return` | `fold`, `foldb`, `map`, `filter`, `find`, `find_map`, `each`, `eachb`; tail expression returns |
| `iter()`, `enumerate()`, `sliding(xs, n)` | Direct dot-call/pipeline on collections/ranges; `zip_with_index()`, `windows(xs, n)` |
| `Vec<T>`, `Result<T, E>`, `f::<T>()` | Square brackets: `Vec[T]`, `Result[T, E]`, `f[T]()` |
| `Option.Some`, `Fs.read_to_string` | `::` separator for static paths: `Some`, `None`, `Ok`, `Err`, `Continue`, `Stop` (unqualified in prelude), `std::iter::Ordering::Greater`, `Fs::read_to_string` (`.` is value-only) |
| `match x { Some(v) => v }` | Arrow `->`: `match x { Some(v) -> v, None -> 0 }` |
| `struct P { x: i64 }`, `P { x: 1 }`, `(x: 1)` | `type P = (x: i64);` constructed via `P(1)`, `P(x: 1)`, or `let p: P = (1,);` |
| `x as u64`, `convert[u64](x)` | `widen[u64](x)`, `narrow[T](x)`, `bitcast[T](x)`, `retag[T](x)` |
| `Vec::push(xs, x)`, `Math::gcd(a, b)`, `x.math::gcd(b)` | Lowercase modules (`vec::push`, `math::gcd`), dot-call `xs.push(x)`, or `x.(math::gcd)(b)` |
| `use std::io::{Console};` (for single item) | Single item: `use std::io::Console;` / Multi-item: `use std::io::{Console, Fs};` / Direct: `std::math::sqrt(x)` |
| `trait Foo { ... }`, `impl MyType { ... }`, `self` | No user `trait`, no inherent `impl`, no `self`; custom `impl` only for closed built-in traits (excluding built-in-only `AsPath`) |
| `type V = (x: i64) derive(Numeric);` | `derive(...)` only for `Eq`, `Ord`, `Hash`, `Show`; `Numeric`/`Parse`/`ParseRadix` require manual `impl` |
| `impl Hash for T { fn hash(x: T) -> u64 { ... } }` | Implement `fn hash_into(x: T, h: Hasher) -> Hasher` (1-arg `Hash::hash(x)` is shorthand) |
| `0.` / `.5` / `1e-5` / `range(0, 10)` | `0.0` / `0.5` / `1.0e-5` / `0..10` (`0..=10`, unbounded `0..`) |
| `'9' - '0'`, `/* block comment */`, `with()` | `b'9' - b'0'` on `s.bytes()`, `//` line comments only, omit `with(...)` when pure |

**Closed Built-in Traits:**

Gobln has a closed set of first-order built-in traits (no user-defined `trait` or inherent `impl Type { ... }` blocks). Custom `impl Trait for Type` is allowed on user-defined nominal types in their defining module with pure methods and no duplicate/`derive` conflicts (except `AsPath`, `Float`, and `Signed`, which are built-in only):

- `Eq` — Total equality (`==`, `!=`, `Eq::eq`); derivable via `derive(Eq)`. Floats use unified total order (`-0.0 == +0.0` and one canonical `NaN` equivalence class). Supports `vec::dedup`, `derive(Eq)`, and pure manual `impl Eq for Type`.
- `Ord` — Total ordering (`<`, `<=`, `>`, `>=`, `Ord::cmp`, `max`, `min`, `clamp`). Requires `Eq`; `Ord::cmp` returns `Ordering`. Floats follow `-Inf < finite < +Inf < NaN` with `-0.0 == +0.0`, so `Ord::clamp(NaN, lo, hi)` returns `hi`. Supports `derive(Ord)` and pure manual `impl Ord for Type`.
- `Hash` — Deterministic streaming hashing for `Map[K, V]` and `Set[T]` keys. Requires `Eq`. Floats normalize `-0.0` to `+0.0` and canonicalize `NaN`. Convenience `Hash::hash(x) -> u64` delegates to `Hash::hash_into(x, hasher::new()).finish()`. Supports `derive(Hash)` and pure manual `impl Hash for Type`.
- `Show` — String formatting via `to_string(x)` and `"{x}"` interpolation. Floats use shortest round-trip decimal formatting (Dragon4; exact midpoint ties round-half-to-even). Built-in support excludes `Id[_]`, `Map`, and `Set`. Supports `derive(Show)` and pure manual `impl Show for Type`.
- `Numeric` — Arithmetic trait for `+`, `-`, `*`, `/`, `%`, `sum`, and `product`. Built-in for `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, and `BigInt` (`saturating_sub` applies to fixed-width integers). No `derive` and no default bodies; manual `impl Numeric for Type` must define all 8 required methods.
- `Parse` — Strict string parsing via `string::parse[T](s)` (no trimming). Built-in for `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `bool`, `String`, and `BigInt`. No `derive`; supports pure manual `impl Parse for Type`.
- `ParseRadix` — Strict radix string parsing (`2..=36`) via `string::parse_radix[T]`. Requires `Parse`. Built-in for `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, and `BigInt`. No `derive`; supports pure manual `impl ParseRadix for Type`.
- `AsPath` — Zero-copy path normalization via `AsPath::as_path(p) -> Path`. Built-in only for `Path` (identity) and `String` (UTF-8 wrap into `Path`). No `derive` and no manual `impl`.
- `Float` — IEEE 754 floating-point core operations and classification predicates. Built-in only for `f32` and `f64` (no `derive` and no manual `impl`). `round` rounds halfway cases away from zero (matching `math::round`). `is_infinite` evaluates `!is_nan(x) && !is_finite(x)`.
- `Signed` — Signed integer operations and sign predicates. Built-in only for `i32`, `i64`, and `BigInt` (no `derive` and no manual `impl`). `abs` traps at runtime on `i32::MIN` and `i64::MIN`; `BigInt` is exact. `signum` returns `-1i32`, `0i32`, or `1i32`.
- Derive-only markers (not generic bounds): `derive(Discriminant)` on `enum`, `derive(CRepr)` on `type` records.

**Imports & Naming:**
- Single item: `use std::io::Console;`, `use std::sys::Sys;`, `use std::string::ParseError;`
- Multi-item: `use std::io::{Console, Fs};`
- **`use`-free `std::` direct calls (Option B):** Full paths under reserved `std::` (`std` cannot be shadowed: `E0204`) work directly without `use` — e.g., `std::math::sqrt(9.0)`, `std::math::PI`, `16.0.(std::math::sqrt)()`, `[4.0, 25.0].map(std::math::sqrt)`, `std::collections::arena::Arena[Node]`, `std::iter::Ordering::Greater`. `Option`/`Result`/`Step` are compiler built-ins (no `library/std/option.gob`); write prelude variants unqualified (`Some(v)`, `None`, `Ok(v)`, `Err(e)`, `Continue`, `Stop`). Short prefixes (`math::sqrt`), unqualified items (`sqrt`), and local modules (`foo::bar::baz()`, `foo::Bar`) still require `use`. Module-owned `impl`/`derive` and ADL travel with the type; effects, privacy, and DCE stay enforced.
- Modules are lowercase (`vec`, `map`, `set`, `slice`, `string`, `math`, `bigint`, `hasher`, `io`). PascalCase is only for effects (`Console`, `Fs`, `Sys`, `Clock`, `Io`), types/enums (`ErrorKind`, `ParseError`, `Option`, `Result`), and traits.
- Use dot-call chaining (`expr.fn(args)`, `expr.(mod::fn)(args)`, `expr.(std::mod::fn)(args)`, `s.trim().parse[i64]()`); `|>` and `expr.std::...()` are forbidden (`E0109`). Wrap ranges and binary/unary expressions in parens (`(0..10).map(...)`, `(a + b).fn()`).

## 2. Canonical Verified Example

```gobln
use std::io::Console;
use std::string::ParseError;
use std::math;

type Item = (name: String, count: i64) derive(Eq, Show);

impl Hash for Item {
  fn hash_into(it: Item, h: Hasher) -> Hasher {
    h.write_string(it.name).write_i64(it.count)
  }
}

impl Parse for Item {
  fn parse(s: String) -> Result[Item, ParseError] {
    match s.trim().split_once(":") {
      Some((name, raw_n)) -> match raw_n.trim().parse[i64]() {
        Ok(n) -> Ok(Item(name: name.trim(), count: n)),
        Err(e) -> Err(e),
      },
      None -> Err(ParseError::InvalidDigit),
    }
  }
}

fn main() with(Console) {
  let raw = [" alpha : 12 ", " beta : 18 ", "bad"];
  let parsed = raw
    .filter_map(|line| match line.parse[Item]() {
      Ok(it) -> Some(it),
      Err(_) -> None,
    })
    .collect();
  let total = parsed.map(|it| it.count).sum();
  let g = 12u64.(math::gcd)(18u64);
  let h = Hash::hash(Item(name: "ok", count: total));
  println("count={len(parsed)} total={total} gcd={g} hash_nz={h != 0u64}");
}
```

## 3. Standalone WASI Target Status

- **Standard WASI Preview 1 (zero `gobln_host` imports):** `Console` (`print`, `println`, `eprint`, `eprintln`, `read_line`, `read_line_opt`, `flush`, `read_bytes`, `read_all_bytes`, `read_all` via `fd_write`/`fd_read`), `Sys` (`args`, `env`, `exit` via `args_*`/`environ_*`/`proc_exit`), `Clock` timestamps (`now_ms`, `monotonic_ns` via `clock_time_get`). Pure compute `.wasm` modules emit **zero** `gobln_host` imports.
- **`gobln_host` imports (emitted strictly on demand post-DCE; `34` total):** `23` core ops (`sleep_ms`, `fs_*`, `shell_run`, `shell_run_with`, `shell_stream_{spawn,poll,stop}`, `async_yield`; `Vec[u8]` packed `elem_size = 1`) + `11` `regex_*` ops (`regex_drop`, `regex_compile`, `regex_is_match`, `regex_find`, `regex_find_all_pairs`, `regex_captures_flat`, `regex_captures_all_flat`, `regex_replace`, `regex_replace_all`, `regex_split`, `regex_escape`; `IrInst::RegexSliceUtf8` stays pure in-guest Wasm).
- **`std::regex` (explicit import required, excluded from Prelude):** Optional post-DCE Native `libgobln_rt_regex.a` archive via `RUNTIME_FEATURE_SPECS`; WASI delegates to `gobln_host::regex_*` reusing `gobln-rt-regex::compile_regex` (`regex 1.13.2` trimmed UTF-8 features, `size_limit = 10 MiB`, `dfa_size_limit = 2 MiB`, no `.wasm` bundling, half-open UTF-8 byte offsets `[start, end)`).
- **Runtime & compiler state (`HEAD = 2461c60`):** `31` stdlib modules, `243` builtin stubs, `161` verified doctests, `498` `gob query --list` rows. Includes M2 bi-directional `O(1)` `String` ↔ `Vec[u8]` buffer steal (`365cf87`/`49c57d9`), `u128` range-interval overflow hoisting (`bfa8a02`), unified `Vec`/`InlineArray`/`Deque` overflow & OOB trap parity (`88ec714`/`ed954c4`), and compiler-repo-only `gob doc --check` wording (`d5f8458`).

## 4. Concise Standard Library Signatures

### `std::async`
- `effect Async`
  - `Async::yield_now()`

### `std::bigint`
- `builtin fn from_i64(n: i64) -> BigInt`
- `builtin fn from_u64(n: u64) -> BigInt`
- `builtin fn to_i64(n: BigInt) -> Option[i64]`
- `builtin fn to_u64(n: BigInt) -> Option[u64]`
- `builtin fn to_f64(n: BigInt) -> f64`
- `builtin fn add(a: BigInt, b: BigInt) -> BigInt`
- `builtin fn sub(a: BigInt, b: BigInt) -> BigInt`
- `builtin fn mul(a: BigInt, b: BigInt) -> BigInt`
- `builtin fn div(a: BigInt, b: BigInt) -> BigInt`
- `builtin fn rem(a: BigInt, b: BigInt) -> BigInt`
- `builtin fn neg(a: BigInt) -> BigInt`
- `builtin fn abs(a: BigInt) -> BigInt`
- `builtin fn pow(base: BigInt, exp: u32) -> BigInt`
- `builtin fn gcd(a: BigInt, b: BigInt) -> BigInt`
- `builtin fn mod_pow(base: BigInt, exp: BigInt, modulus: BigInt) -> BigInt`
- `builtin fn bit_len(n: BigInt) -> u64`
- `builtin fn signum(n: BigInt) -> i32`
- `builtin fn is_zero(n: BigInt) -> bool`

### `std::cmdopt`
- `enum CliError derive(Eq, Show) { HelpRequested(Vec[String]), VersionRequested(Vec[String]), UnknownFlag(String), UnknownOption(String), UnknownSubcommand(String), MissingValue(String), MissingRequired(String), MissingSubcommand(String), UnexpectedPositional(String), InvalidValue(String, String, ParseError) }`
- `fn format_cli_error(err: CliError) -> String`
- `fn to_error(err: CliError) -> Error`
- `type FlagSpec = (long: String, short: Option[char], help: String, global: bool) derive(Eq, Show)`
- `type OptSpec = (long: String, short: Option[char], value_name: String, help: String, env: Option[String], default_val: Option[String], required: bool, multiple: bool, global: bool) derive(Eq, Show)`
- `type PosSpec = (name: String, help: String, required: bool, multiple: bool) derive(Eq, Show)`
- `type Command = (name: String, version: String, about: String, flags: Vec[FlagSpec], opts: Vec[OptSpec], positionals: Vec[PosSpec], subcommands: Vec[Command], subcommand_required: bool) derive(Eq, Show)`
- `type Matches = (command_name: String, flags: Map[String, usize], opts: Map[String, Vec[String]], positionals: Map[String, Vec[String]], subcommand: Vec[(String, Matches)])`
- `fn command(name: String) -> Command`
- `fn version(cmd: Command, ver: String) -> Command`
- `fn about(cmd: Command, desc: String) -> Command`
- `fn subcommand_required(cmd: Command) -> Command`
- `fn add_flag(cmd: Command, f: FlagSpec) -> Command`
- `fn add_opt(cmd: Command, o: OptSpec) -> Command`
- `fn add_pos(cmd: Command, p: PosSpec) -> Command`
- `fn add_subcommand(cmd: Command, sub: Command) -> Command`
- `fn flag(long: String) -> FlagSpec`
- `fn short(f: FlagSpec, c: char) -> FlagSpec`
- `fn help(f: FlagSpec, msg: String) -> FlagSpec`
- `fn global(f: FlagSpec) -> FlagSpec`
- `fn opt(long: String) -> OptSpec`
- `fn short(o: OptSpec, c: char) -> OptSpec`
- `fn value_name(o: OptSpec, name: String) -> OptSpec`
- `fn help(o: OptSpec, msg: String) -> OptSpec`
- `fn env(o: OptSpec, key: String) -> OptSpec`
- `fn default_val(o: OptSpec, val: String) -> OptSpec`
- `fn required(o: OptSpec) -> OptSpec`
- `fn multiple(o: OptSpec) -> OptSpec`
- `fn global(o: OptSpec) -> OptSpec`
- `fn pos(name: String) -> PosSpec`
- `fn help(p: PosSpec, msg: String) -> PosSpec`
- `fn required(p: PosSpec) -> PosSpec`
- `fn multiple(p: PosSpec) -> PosSpec`
- `type ParseFrame = (cmd: Command, flag_counts: Map[String, usize], opt_values: Map[String, Vec[String]], raw_positionals: Vec[String])`
- `type ParseState = (frames: Vec[ParseFrame], after_double_dash: bool, skip_next: bool, error: Option[CliError])`
- `type ShortBundleState = (flag_counts: Map[String, usize], opt_values: Map[String, Vec[String]], skip_next: bool, error: Option[CliError])`
- `type OptResolveState = (opt_values: Map[String, Vec[String]], error: Option[CliError])`
- `type PosResolveState = (positionals: Map[String, Vec[String]], error: Option[CliError])`
- `fn parse_with_env(cmd: Command, argv: Vec[String], env_vars: Map[String, String]) -> Result[Matches, CliError]`
- `fn parse_argv(cmd: Command, argv: Vec[String]) -> Result[Matches, CliError]`
- `fn has_flag(m: Matches, long: String) -> bool`
- `fn flag_count(m: Matches, long: String) -> usize`
- `fn get_opt[T: Parse](m: Matches, long: String) -> Result[Option[T], CliError]`
- `fn require_opt[T: Parse](m: Matches, long: String) -> Result[T, CliError]`
- `fn get_opt_or[T: Parse](m: Matches, long: String, fallback: T) -> Result[T, CliError]`
- `fn get_opts[T: Parse](m: Matches, long: String) -> Result[Vec[T], CliError]`
- `fn get_pos[T: Parse](m: Matches, name: String) -> Result[Option[T], CliError]`
- `fn require_pos[T: Parse](m: Matches, name: String) -> Result[T, CliError]`
- `fn get_pos_or[T: Parse](m: Matches, name: String, fallback: T) -> Result[T, CliError]`
- `fn get_pos_many[T: Parse](m: Matches, name: String) -> Result[Vec[T], CliError]`
- `fn subcommand(m: Matches) -> Option[(String, Matches)]`
- `fn subcommand_name(m: Matches) -> Option[String]`
- `fn subcommand_matches(m: Matches) -> Option[Matches]`
- `fn render_usage(cmd: Command) -> String`
- `fn render_help(cmd: Command) -> String`
- `fn run(cmd: Command) -> Matches with(Sys, Console)`
- `fn unwrap_or_exit[T](cmd: Command, res: Result[T, CliError]) -> T with(Sys, Console)`

### `std::collections::arena`
- `builtin fn new[T]() -> Arena[T]`
- `builtin fn len[T](a: Arena[T]) -> usize`
- `builtin fn alloc[T](a: Arena[T], val: T) -> (Arena[T], Id[T])`
- `builtin fn get[T](a: Arena[T], id: Id[T]) -> T`
- `builtin fn set[T](a: Arena[T], id: Id[T], val: T) -> Arena[T]`
- `fn is_empty[T](a: Arena[T]) -> bool`

### `std::collections::array`
- `builtin fn len[T, N](arr: Array[T, N]) -> usize`
- `builtin fn get[T, N](arr: Array[T, N], idx: usize) -> T`
- `builtin fn set[T, N](arr: Array[T, N], idx: usize, val: T) -> Array[T, N]`
- `builtin fn from_vec[T, N](xs: Vec[T]) -> Option[Array[T, N]]`

### `std::collections::bitset`
- `type BitSet = (words: Vec[u64], len: usize)`
- `fn new(len: usize) -> BitSet`
- `fn ones(len: usize) -> BitSet`
- `fn len(bs: BitSet) -> usize`
- `fn get(bs: BitSet, idx: usize) -> bool`
- `fn set(bs: BitSet, idx: usize) -> BitSet`
- `fn clear(bs: BitSet, idx: usize) -> BitSet`
- `fn toggle(bs: BitSet, idx: usize) -> BitSet`
- `fn count_ones(bs: BitSet) -> usize`
- `fn count_zeros(bs: BitSet) -> usize`
- `fn next_set_bit(bs: BitSet, from: usize) -> Option[usize]`
- `fn next_clear_bit(bs: BitSet, from: usize) -> Option[usize]`
- `fn and(a: BitSet, b: BitSet) -> BitSet`
- `fn or(a: BitSet, b: BitSet) -> BitSet`
- `fn xor(a: BitSet, b: BitSet) -> BitSet`

### `std::collections::deque`
- `builtin fn new[T]() -> Deque[T]`
- `builtin fn len[T](dq: Deque[T]) -> usize`
- `builtin fn push_back[T](dq: Deque[T], val: T) -> Deque[T]`
- `builtin fn push_front[T](dq: Deque[T], val: T) -> Deque[T]`
- `builtin fn pop_front[T](dq: Deque[T]) -> (Deque[T], Option[T])`
- `builtin fn pop_back[T](dq: Deque[T]) -> (Deque[T], Option[T])`
- `builtin fn get[T](dq: Deque[T], idx: usize) -> Option[T]`
- `fn is_empty[T](dq: Deque[T]) -> bool`
- `fn front[T](dq: Deque[T]) -> Option[T]`
- `fn back[T](dq: Deque[T]) -> Option[T]`
- `fn get_or[T](dq: Deque[T], idx: usize, default: T) -> T`
- `fn sort[T: Ord](dq: Deque[T]) -> Deque[T]`
- `fn sort_by[T](dq: Deque[T], cmp: fn(T, T) -> Ordering) -> Deque[T]`
- `fn sort_by_key[T, K: Ord](dq: Deque[T], key: fn(T) -> K) -> Deque[T]`
- `fn is_sorted[T: Ord](dq: Deque[T]) -> bool`
- `fn is_sorted_by[T](dq: Deque[T], cmp: fn(T, T) -> Ordering) -> bool`

### `std::collections::grid`
- `builtin fn new[T](width: usize, height: usize, fill: T) -> Grid[T]`
- `builtin fn width[T](g: Grid[T]) -> usize`
- `builtin fn height[T](g: Grid[T]) -> usize`
- `builtin fn get[T](g: Grid[T], x: usize, y: usize) -> Option[T]`
- `builtin fn set[T](g: Grid[T], x: usize, y: usize, val: T) -> Grid[T]`
- `builtin fn coords[T](g: Grid[T]) -> Vec[(usize, usize)]`
- `builtin fn entries[T](g: Grid[T]) -> Vec[(usize, usize, T)]`
- `fn len[T](g: Grid[T]) -> usize`
- `fn is_empty[T](g: Grid[T]) -> bool`
- `fn in_bounds[T](g: Grid[T], x: usize, y: usize) -> bool`
- `fn get_or[T](g: Grid[T], x: usize, y: usize, default: T) -> T`
- `fn row[T](g: Grid[T], y: usize) -> Option[Vec[T]]`
- `fn col[T](g: Grid[T], x: usize) -> Option[Vec[T]]`
- `fn swap[T](g: Grid[T], x1: usize, y1: usize, x2: usize, y2: usize) -> Grid[T]`
- `fn fill[T](g: Grid[T], val: T) -> Grid[T]`

### `std::collections::heap`
- `builtin fn new[T: Ord]() -> Heap[T]`
- `builtin fn len[T](h: Heap[T]) -> usize`
- `builtin fn push[T](h: Heap[T], val: T) -> Heap[T]`
- `builtin fn peek[T](h: Heap[T]) -> Option[T]`
- `builtin fn pop[T](h: Heap[T]) -> (Heap[T], Option[T])`
- `fn is_empty[T](h: Heap[T]) -> bool`
- `fn peek_or[T](h: Heap[T], default: T) -> T`
- `fn to_sorted_vec[T: Ord](h: Heap[T]) -> Vec[T]`

### `std::collections::map`
- `builtin fn new[K: Eq + Hash, V]() -> Map[K, V]`
- `builtin fn len[K, V](m: Map[K, V]) -> usize`
- `builtin fn insert[K: Eq + Hash, V](m: Map[K, V], k: K, v: V) -> Map[K, V]`
- `builtin fn get[K, V](m: Map[K, V], k: K) -> Option[V]`
- `builtin fn contains[K, V](m: Map[K, V], k: K) -> bool`
- `builtin fn remove[K, V](m: Map[K, V], k: K) -> Map[K, V]`
- `builtin fn keys[K, V](m: Map[K, V]) -> Vec[K]`
- `builtin fn values[K, V](m: Map[K, V]) -> Vec[V]`
- `builtin fn update[K: Eq + Hash, V](m: Map[K, V], k: K, default: V, f: fn(V) -> V) -> Map[K, V]`
- `fn sorted_keys[K: Ord, V](m: Map[K, V]) -> Vec[K]`
- `fn sorted_entries[K: Ord, V](m: Map[K, V]) -> Vec[(K, V)]`

### `std::collections::nonempty`
- `builtin fn new[T](head: T, tail: Vec[T]) -> NonEmpty[T]`
- `builtin fn from_vec[T](xs: Vec[T]) -> Option[NonEmpty[T]]`
- `builtin fn head[T](ne: NonEmpty[T]) -> T`
- `builtin fn len[T](ne: NonEmpty[T]) -> usize`
- `builtin fn push[T](ne: NonEmpty[T], val: T) -> NonEmpty[T]`
- `builtin fn get[T](ne: NonEmpty[T], idx: usize) -> Option[T]`
- `fn singleton[T](val: T) -> NonEmpty[T]`
- `fn get_or[T](ne: NonEmpty[T], idx: usize, default: T) -> T`
- `fn last[T](ne: NonEmpty[T]) -> T`
- `fn sort[T: Ord](ne: NonEmpty[T]) -> NonEmpty[T]`
- `fn sort_by[T](ne: NonEmpty[T], cmp: fn(T, T) -> Ordering) -> NonEmpty[T]`
- `fn sort_by_key[T, K: Ord](ne: NonEmpty[T], key: fn(T) -> K) -> NonEmpty[T]`
- `fn is_sorted[T: Ord](ne: NonEmpty[T]) -> bool`
- `fn is_sorted_by[T](ne: NonEmpty[T], cmp: fn(T, T) -> Ordering) -> bool`

### `std::collections::priority_queue`
- `type PriorityQueue[T] = (data: Vec[T])`
- `fn new[T]() -> PriorityQueue[T]`
- `fn len[T](pq: PriorityQueue[T]) -> usize`
- `fn push[T: Ord](pq: PriorityQueue[T], val: T) -> PriorityQueue[T]`
- `fn pop[T: Ord](pq: PriorityQueue[T]) -> (PriorityQueue[T], Option[T])`
- `fn peek[T](pq: PriorityQueue[T]) -> Option[T]`
- `fn to_sorted_vec[T: Ord](pq: PriorityQueue[T]) -> Vec[T]`

### `std::collections::set`
- `builtin fn new[T: Eq + Hash]() -> Set[T]`
- `builtin fn len[T](s: Set[T]) -> usize`
- `builtin fn insert[T: Eq + Hash](s: Set[T], x: T) -> Set[T]`
- `builtin fn contains[T](s: Set[T], x: T) -> bool`
- `builtin fn remove[T](s: Set[T], x: T) -> Set[T]`
- `builtin fn to_vec[T](s: Set[T]) -> Vec[T]`
- `builtin fn union[T: Eq + Hash](a: Set[T], b: Set[T]) -> Set[T]`
- `builtin fn intersection[T: Eq + Hash](a: Set[T], b: Set[T]) -> Set[T]`
- `builtin fn difference[T: Eq + Hash](a: Set[T], b: Set[T]) -> Set[T]`
- `fn to_sorted_vec[T: Ord](s: Set[T]) -> Vec[T]`

### `std::collections::slice`
- `builtin fn len[T](s: Slice[T]) -> usize`
- `builtin fn is_empty[T](s: Slice[T]) -> bool`
- `builtin fn get[T](s: Slice[T], idx: usize) -> Option[T]`
- `builtin fn slice[T](s: Slice[T], start: usize, end: usize) -> Slice[T]`
- `builtin fn to_vec[T](s: Slice[T]) -> Vec[T]`
- `fn get_or[T](s: Slice[T], idx: usize, default: T) -> T`
- `fn sort[T: Ord](s: Slice[T]) -> Slice[T]`
- `fn sort_by[T](s: Slice[T], cmp: fn(T, T) -> Ordering) -> Slice[T]`
- `fn sort_by_key[T, K: Ord](s: Slice[T], key: fn(T) -> K) -> Slice[T]`
- `fn is_sorted[T: Ord](s: Slice[T]) -> bool`
- `fn is_sorted_by[T](s: Slice[T], cmp: fn(T, T) -> Ordering) -> bool`

### `std::collections::sorted_map`
- `builtin fn new[K: Ord, V]() -> SortedMap[K, V]`
- `builtin fn len[K, V](m: SortedMap[K, V]) -> usize`
- `builtin fn insert[K, V](m: SortedMap[K, V], k: K, v: V) -> SortedMap[K, V]`
- `builtin fn get[K, V](m: SortedMap[K, V], k: K) -> Option[V]`
- `builtin fn min_key[K, V](m: SortedMap[K, V]) -> Option[K]`
- `builtin fn keys[K, V](m: SortedMap[K, V]) -> Vec[K]`
- `fn is_empty[K, V](m: SortedMap[K, V]) -> bool`
- `fn contains_key[K, V](m: SortedMap[K, V], k: K) -> bool`
- `fn get_or[K, V](m: SortedMap[K, V], k: K, default: V) -> V`
- `fn min_entry[K, V](m: SortedMap[K, V]) -> Option[(K, V)]`

### `std::collections::vec`
- `builtin fn new[T]() -> Vec[T]`
- `builtin fn with_capacity[T](cap: usize) -> Vec[T]`
- `builtin fn repeat[T](val: T, count: usize) -> Vec[T]`
- `builtin fn from_array[T, N](arr: Array[T, N]) -> Vec[T]`
- `builtin fn len[T](xs: Vec[T]) -> usize`
- `builtin fn get[T](xs: Vec[T], idx: usize) -> Option[T]`
- `builtin fn push[T](xs: Vec[T], elem: T) -> Vec[T]`
- `builtin fn set[T](xs: Vec[T], idx: usize, elem: T) -> Vec[T]`
- `builtin fn pop[T](xs: Vec[T]) -> (Vec[T], Option[T])`
- `builtin fn update[T](xs: Vec[T], idx: usize, f: fn(T) -> T) -> Vec[T]`
- `builtin fn swap[T](xs: Vec[T], i: usize, j: usize) -> Vec[T]`
- `builtin fn append[T](xs: Vec[T], ys: Vec[T]) -> Vec[T]`
- `builtin fn reverse[T](xs: Vec[T]) -> Vec[T]`
- `builtin fn sort_by_key[T, K: Ord](xs: Vec[T], key: fn(T) -> K) -> Vec[T]`
- `builtin fn dedup[T: Eq](xs: Vec[T]) -> Vec[T]`
- `builtin fn binary_search[T: Ord](xs: Vec[T], target: T) -> Result[usize, usize]`
- `builtin fn permutations[T](xs: Vec[T]) -> Vec[Vec[T]]`
- `builtin fn combinations[T](xs: Vec[T], k: usize) -> Vec[Vec[T]]`
- `builtin fn next_permutation[T: Ord](xs: Vec[T]) -> Option[Vec[T]]`
- `builtin fn slice[T](xs: Vec[T], start: usize, end: usize) -> Slice[T]`
- `fn unused_stdlib_helper(a: i64, b: i64) -> i64`
- `fn sort[T: Ord](xs: Vec[T]) -> Vec[T]`
- `fn sort_by[T](xs: Vec[T], cmp: fn(T, T) -> Ordering) -> Vec[T]`
- `fn is_sorted[T: Ord](xs: Vec[T]) -> bool`
- `fn is_sorted_by[T](xs: Vec[T], cmp: fn(T, T) -> Ordering) -> bool`

### `std::error`
- `error::new(kind: ErrorKind, message: String) -> Error`
- `error::other(message: String) -> Error`
- `error::with_cause(message: String, cause: String) -> Error`
- `Failed::fail(err: E) -> ! with(Failed[E])`
- `Failed::catch(|| { ... }) -> Result[T, E]`
- `Ok(v: T) / Err(e: E)`
- `Result::map_err[T, E, F](res: Result[T, E], f: fn(E) -> F) -> Result[T, F]`
- `Result::or_fail[T, E](res: Result[T, E]) -> T with(Failed[E])`
- `Result::get_or[T, E](res: Result[T, E], default: T) -> T`
- `Result::get_or_else[T, E](res: Result[T, E], fallback: fn(E) -> T) -> T`
- `Result::and_then[T, U, E](res: Result[T, E], f: fn(T) -> Result[U, E]) -> Result[U, E]`
- `Option::ok_or(opt: Option[T], err: E) -> Result[T, E]`
- `Option::get_or[T](opt: Option[T], default: T) -> T`
- `Option::get_or_else[T](opt: Option[T], fallback: fn() -> T) -> T`
- `Option::and_then[T, U](opt: Option[T], f: fn(T) -> Option[U]) -> Option[U]`
- `expr?`
- `context(message: String, || { ... }) -> T with(Failed[Error])`
- `enum ErrorKind derive(Eq, Show) { NotFound, PermissionDenied, AlreadyExists, InvalidInput, InvalidData, UnexpectedEof, TimedOut, Interrupted, Unsupported, Io, Other }`
- `type Error = (kind: ErrorKind, message: String, cause: Option[String] = ...) derive(Eq, Show)`
- `builtin fn get_or[C, T](x: C, default: T) -> T`
- `builtin fn get_or_else[C, F, T](x: C, fallback: F) -> T`
- `builtin fn and_then[C, F, R](x: C, f: F) -> R`
- `builtin fn new(kind: ErrorKind, message: String) -> Error`
- `builtin fn other(message: String) -> Error`
- `fn with_cause(message: String, cause: String) -> Error`

### `std::ffi`

### `std::float`
- `builtin fn is_nan(x: f32) -> bool`
- `builtin fn is_nan(x: f64) -> bool`
- `builtin fn is_finite(x: f32) -> bool`
- `builtin fn is_finite(x: f64) -> bool`
- `builtin fn ieee_eq(a: f32, b: f32) -> bool`
- `builtin fn ieee_eq(a: f64, b: f64) -> bool`
- `builtin fn minimum(a: f32, b: f32) -> f32`
- `builtin fn minimum(a: f64, b: f64) -> f64`
- `builtin fn maximum(a: f32, b: f32) -> f32`
- `builtin fn maximum(a: f64, b: f64) -> f64`
- `builtin fn clamp(x: f32, lo: f32, hi: f32) -> f32`
- `builtin fn clamp(x: f64, lo: f64, hi: f64) -> f64`
- `builtin fn format_fixed(x: f32, digits: usize) -> String`
- `builtin fn format_fixed(x: f64, digits: usize) -> String`

### `std::hasher`
- `builtin fn new() -> Hasher`
- `builtin fn new_seeded(seed: u64) -> Hasher`
- `builtin fn write_bool(h: Hasher, v: bool) -> Hasher`
- `builtin fn write_char(h: Hasher, v: char) -> Hasher`
- `builtin fn write_i32(h: Hasher, v: i32) -> Hasher`
- `builtin fn write_i64(h: Hasher, v: i64) -> Hasher`
- `builtin fn write_u8(h: Hasher, v: u8) -> Hasher`
- `builtin fn write_u16(h: Hasher, v: u16) -> Hasher`
- `builtin fn write_u32(h: Hasher, v: u32) -> Hasher`
- `builtin fn write_u64(h: Hasher, v: u64) -> Hasher`
- `builtin fn write_usize(h: Hasher, v: usize) -> Hasher`
- `builtin fn write_f32(h: Hasher, v: f32) -> Hasher`
- `builtin fn write_f64(h: Hasher, v: f64) -> Hasher`
- `builtin fn write_string(h: Hasher, s: String) -> Hasher`
- `builtin fn finish(h: Hasher) -> u64`

### `std::html`
- `enum Attr { Id(String), Class(String), Style(String), Href(String), Disabled(bool), Data(key: String, value: String), OnClick(fn() -> () with(Html)), OnInput(fn(String) -> () with(Html)) }`
- `effect Html`
  - `Html::open_tag(tag: String)`
  - `Html::attr(a: Attr)`
  - `Html::close_tag(tag: String)`
  - `Html::text(content: String)`
- `builtin fn div[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `builtin fn h1[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `builtin fn h2[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `builtin fn p[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `builtin fn span[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `builtin fn button[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `builtin fn a[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `builtin fn ul[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `builtin fn li[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `builtin fn text(content: String) with(Html)`

### `std::io`
- `enum FileType derive(Eq, Show) { File, Dir, Symlink, Other }`
- `type IoError = (kind: ErrorKind, message: String) derive(Eq, Show)`
- `fn to_error(err: IoError) -> Error`
- `type Metadata = (file_type: FileType, len: u64, modified_ms: Option[i64]) derive(Eq, Show)`
- `type DirEntry = (path: String, file_name: String, file_type: FileType) derive(Eq, Show)`
- `fn path(entry: DirEntry) -> String`
- `fn file_name(entry: DirEntry) -> String`
- `fn file_type(entry: DirEntry) -> FileType`
- `effect Console`
  - `Console::print(msg: String)`
  - `Console::println(msg: String)`
  - `Console::eprint(msg: String)`
  - `Console::eprintln(msg: String)`
  - `Console::read_line() -> String`
  - `Console::read_line_opt() -> Option[String]`
  - `Console::flush()`
  - `Console::read_bytes(max: usize) -> Vec[u8]`
  - `Console::read_all_bytes() -> Vec[u8]`
  - `Console::read_all() -> String`
- `effect Fs`
  - `Fs::read_to_string(path: Path) -> Result[String, IoError]`
  - `Fs::read(path: Path) -> Result[Vec[u8], IoError]`
  - `Fs::write(path: Path, contents: Vec[u8]) -> Result[(), IoError]`
  - `Fs::write_string(path: Path, contents: String) -> Result[(), IoError]`
  - `Fs::copy(from: Path, to: Path) -> Result[u64, IoError]`
  - `Fs::rename(from: Path, to: Path) -> Result[(), IoError]`
  - `Fs::remove_file(path: Path) -> Result[(), IoError]`
  - `Fs::exists(path: Path) -> Result[bool, IoError]`
  - `Fs::create_dir(path: Path) -> Result[(), IoError]`
  - `Fs::create_dir_all(path: Path) -> Result[(), IoError]`
  - `Fs::remove_dir(path: Path) -> Result[(), IoError]`
  - `Fs::remove_dir_all(path: Path) -> Result[(), IoError]`
  - `Fs::read_dir(path: Path) -> Result[Vec[DirEntry], IoError]`
  - `Fs::metadata(path: Path) -> Result[Metadata, IoError]`
  - `Fs::append(path: Path, contents: Vec[u8]) -> Result[(), IoError]`
  - `Fs::append_string(path: Path, contents: String) -> Result[(), IoError]`
- `fn is_file[P: AsPath](path: P) -> Result[bool, IoError] with(Fs)`
- `fn is_dir[P: AsPath](path: P) -> Result[bool, IoError] with(Fs)`
- `effect Clock`
  - `Clock::now_ms() -> i64`
  - `Clock::monotonic_ns() -> i64`
  - `Clock::sleep_ms(ms: i64)`
- `effect Io = Console + Fs`
- `fn print(s: String) with(Console)`
- `fn println(s: String) with(Console)`
- `fn eprint(s: String) with(Console)`
- `fn eprintln(s: String) with(Console)`

### `std::iter`
- `enum Ordering derive(Eq, Ord, Hash, Show) { Less, Equal, Greater }`
- `builtin fn len[C](xs: C) -> usize`
- `builtin fn is_empty[C](xs: C) -> bool`
- `builtin fn saturating_sub[T: Numeric](a: T, b: T) -> T`
- `builtin fn map[T, U, C](xs: C, f: fn(T) -> U) -> Vec[U]`
- `builtin fn filter[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]`
- `builtin fn filter_map[T, U, C](xs: C, f: fn(T) -> Option[U]) -> Vec[U]`
- `builtin fn flat_map[T, U, C, I](xs: C, f: fn(T) -> I) -> Vec[U]`
- `builtin fn flatten[T, C](xs: C) -> Vec[T]`
- `builtin fn step_by[T, C](xs: C, step: usize) -> Vec[T]`
- `builtin fn chain[T, C1, C2](xs: C1, ys: C2) -> Vec[T]`
- `builtin fn zip[T, U, C1, C2](xs: C1, ys: C2) -> Vec[(T, U)]`
- `builtin fn cartesian[T, U, C1, C2](xs: C1, ys: C2) -> Vec[(T, U)]`
- `builtin fn zip_with_index[T, C](xs: C) -> Vec[(T, usize)]`
- `builtin fn windows[T, C](xs: C, size: usize) -> Vec[Slice[T]]`
- `builtin fn chunks[T, C](xs: C, size: usize) -> Vec[Slice[T]]`
- `builtin fn take[T, C](xs: C, n: usize) -> Vec[T]`
- `builtin fn drop[T, C](xs: C, n: usize) -> Vec[T]`
- `builtin fn take_while[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]`
- `builtin fn drop_while[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]`
- `builtin fn skip_while[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]`
- `builtin fn rev[T, C](xs: C) -> Vec[T]`
- `builtin fn each[T, C](xs: C, f: fn(T) -> ())`
- `builtin fn eachb[T, C](xs: C, f: fn(T) -> Step[()])`
- `builtin fn fold[T, A, C](xs: C, init: A, f: fn(A, T) -> A) -> A`
- `builtin fn foldb[T, A, C](xs: C, init: A, f: fn(A, T) -> Step[A]) -> A`
- `builtin fn unfold[S, T](seed: S, step: fn(S) -> Option[(T, S)]) -> Vec[T]`
- `builtin fn scan[T, S, C](xs: C, init: S, f: fn(S, T) -> S) -> Vec[S]`
- `builtin fn scanb[T, S, C](xs: C, init: S, f: fn(S, T) -> Step[S]) -> Vec[S]`
- `builtin fn collect[T, C](xs: C) -> Vec[T]`
- `builtin fn sum[T: Numeric, C](xs: C) -> T`
- `builtin fn product[T: Numeric, C](xs: C) -> T`
- `builtin fn max[T: Ord, C](xs: C) -> Option[T]`
- `builtin fn min[T: Ord, C](xs: C) -> Option[T]`
- `builtin fn count[T, C](xs: C) -> usize`
- `builtin fn find[T, C](xs: C, pred: fn(T) -> bool) -> Option[T]`
- `builtin fn find_map[T, U, C](xs: C, f: fn(T) -> Option[U]) -> Option[U]`
- `builtin fn position[T, C](xs: C, pred: fn(T) -> bool) -> Option[usize]`
- `builtin fn nth[T, C](xs: C, n: usize) -> Option[T]`
- `builtin fn any[T, C](xs: C, pred: fn(T) -> bool) -> bool`
- `builtin fn all[T, C](xs: C, pred: fn(T) -> bool) -> bool`
- `builtin fn converge[S](init: S, max_steps: i64, f: fn(S) -> Step[S]) -> Option[S]`
- `builtin fn event_loop[S](init: S, f: fn(S) -> Step[S]) -> S with(Diverge)`

### `std::math`
- `const PI: f64`
- `const TAU: f64`
- `const E: f64`
- `fn gcd(a: u64, b: u64) -> u64`
- `fn lcm(a: u64, b: u64) -> u64`
- `fn extended_gcd(a: i64, b: i64) -> (i64, i64, i64)`
- `fn mod_inv(a: u64, m: u64) -> Option[u64]`
- `fn mod_pow(base: u64, exp: u64, modulus: u64) -> u64`
- `fn pow_u64(base: u64, exp: u32) -> u64`
- `fn isqrt(n: u64) -> u64`
- `fn icbrt(n: u64) -> u64`
- `fn binomial(n: u64, k: u64) -> u64`
- `builtin fn popcount(x: u32) -> u32`
- `builtin fn popcount(x: u64) -> u32`
- `builtin fn popcount(x: usize) -> u32`
- `builtin fn leading_zeros(x: u32) -> u32`
- `builtin fn leading_zeros(x: u64) -> u32`
- `builtin fn leading_zeros(x: usize) -> u32`
- `builtin fn trailing_zeros(x: u32) -> u32`
- `builtin fn trailing_zeros(x: u64) -> u32`
- `builtin fn trailing_zeros(x: usize) -> u32`
- `fn next_power_of_two(x: u32) -> u32`
- `fn next_power_of_two(x: u64) -> u64`
- `fn next_power_of_two(x: usize) -> usize`
- `builtin fn sqrt(x: f64) -> f64`
- `builtin fn cbrt(x: f64) -> f64`
- `builtin fn hypot(x: f64, y: f64) -> f64`
- `fn lerp(a: f64, b: f64, t: f64) -> f64`
- `fn to_radians(deg: f64) -> f64`
- `fn to_degrees(rad: f64) -> f64`
- `builtin fn floor(x: f64) -> f64`
- `builtin fn ceil(x: f64) -> f64`
- `builtin fn round(x: f64) -> f64`
- `builtin fn abs(x: f64) -> f64`
- `builtin fn ln(x: f64) -> f64`
- `builtin fn log2(x: f64) -> f64`
- `builtin fn log10(x: f64) -> f64`
- `builtin fn exp(x: f64) -> f64`
- `builtin fn sin(x: f64) -> f64`
- `builtin fn cos(x: f64) -> f64`
- `builtin fn tan(x: f64) -> f64`
- `builtin fn atan2(y: f64, x: f64) -> f64`

### `std::path`
- `type Path = (raw: String) derive(Eq, Ord, Hash)`
- `fn new(raw: String) -> Path`
- `fn to_string(p: Path) -> String`
- `fn is_absolute(p: Path) -> bool`
- `fn join[P: AsPath](base: Path, part: P) -> Path`
- `fn parent(p: Path) -> Option[Path]`
- `fn file_name(p: Path) -> Option[String]`
- `fn extension(p: Path) -> Option[String]`
- `fn normalize(p: Path) -> Path`
- `fn file_stem(p: Path) -> Option[String]`
- `fn with_extension(p: Path, ext: String) -> Path`
- `fn strip_prefix[P: AsPath](p: Path, base: P) -> Option[Path]`

### `std::regex`
- `type RegexError = (message: String) derive(Eq, Show)`
- `type Match = (start: usize, end: usize, text: String) derive(Eq, Show)`
- `builtin fn compile(pattern: String) -> Result[Regex, RegexError]`
- `builtin fn is_match(re: Regex, text: String) -> bool`
- `builtin fn find(re: Regex, text: String) -> Option[Match]`
- `builtin fn find_all(re: Regex, text: String) -> Vec[Match]`
- `builtin fn captures(re: Regex, text: String) -> Option[Vec[Option[String]]]`
- `builtin fn captures_all(re: Regex, text: String) -> Vec[Vec[Option[String]]]`
- `builtin fn replace(re: Regex, text: String, rep: String) -> String`
- `builtin fn replace_all(re: Regex, text: String, rep: String) -> String`
- `builtin fn split(re: Regex, text: String) -> Vec[String]`
- `builtin fn escape(text: String) -> String`

### `std::shell`
- `type CmdOutput = (code: Option[i32], stdout: String, stderr: String) derive(Eq, Show)`
- `type CmdOptions = (cwd: Option[String], env: Vec[(String, String)], env_remove: Vec[String], stdin: Option[String]) derive(Eq, Show)`
- `enum ShellEvent { Stdout(Vec[u8]), Stderr(Vec[u8]), Eof(Option[i32]), Err(IoError) }`
- `type ShellStream = (id: i64)`
- `fn default_options() -> CmdOptions`
- `fn success(out: CmdOutput) -> bool`
- `effect Shell`
  - `Shell::run(program: String, args: Vec[String]) -> Result[CmdOutput, IoError]`
  - `Shell::run_with(program: String, args: Vec[String], opts: CmdOptions) -> Result[CmdOutput, IoError]`
  - `Shell::open(program: String, args: Vec[String], opts: CmdOptions) -> Result[ShellStream, IoError]`
  - `Shell::poll(stream: ShellStream) -> ShellEvent`
  - `Shell::stop(stream: ShellStream)`
- `fn open(program: String, args: Vec[String]) -> Result[ShellStream, IoError] with(Shell)`

### `std::sort`
- `fn merge_sort[T: Ord](xs: Vec[T]) -> Vec[T]`
- `fn merge_sort_by[T](xs: Vec[T], cmp: fn(T, T) -> Ordering) -> Vec[T]`
- `fn merge_sort_by_key[T, K: Ord](xs: Vec[T], key: fn(T) -> K) -> Vec[T]`
- `fn is_sorted[T: Ord](xs: Vec[T]) -> bool`
- `fn is_sorted_by[T](xs: Vec[T], cmp: fn(T, T) -> Ordering) -> bool`

### `std::string`
- `enum ParseError derive(Eq, Show) { Empty, InvalidDigit, Overflow, InvalidRadix, InvalidUtf8 }`
- `fn to_error(err: ParseError) -> Error`
- `builtin fn to_string[T: Show](x: T) -> String`
- `builtin fn parse[T: Parse](s: String) -> Result[T, ParseError]`
- `builtin fn parse_radix[T: ParseRadix](s: String, radix: u32) -> Result[T, ParseError]`
- `builtin fn with_capacity(cap: usize) -> String`
- `builtin fn len(s: String) -> usize`
- `builtin fn concat(a: String, b: String) -> String`
- `builtin fn eq(a: String, b: String) -> bool`
- `builtin fn append(s: String, other: String) -> String`
- `builtin fn push_char(s: String, c: char) -> String`
- `builtin fn from_bytes(bs: Vec[u8]) -> Result[String, ParseError]`
- `builtin fn from_chars(cs: Vec[char]) -> String`
- `builtin fn bytes(s: String) -> Vec[u8]`
- `builtin fn chars(s: String) -> Vec[char]`
- `builtin fn contains(s: String, pat: String) -> bool`
- `builtin fn starts_with(s: String, prefix: String) -> bool`
- `builtin fn ends_with(s: String, suffix: String) -> bool`
- `builtin fn replace(s: String, from: String, to: String) -> String`
- `builtin fn split_once(s: String, sep: String) -> Option[(String, String)]`
- `builtin fn strip_prefix(s: String, prefix: String) -> Option[String]`
- `builtin fn strip_suffix(s: String, suffix: String) -> Option[String]`
- `fn lines(s: String) -> Vec[String]`
- `fn split(s: String, sep: String) -> Vec[String]`
- `fn split_whitespace(s: String) -> Vec[String]`
- `fn trim_start(s: String) -> String`
- `fn trim_end(s: String) -> String`
- `fn trim(s: String) -> String`
- `fn join(parts: Vec[String], sep: String) -> String`
- `fn rsplit_once(s: String, sep: String) -> Option[(String, String)]`
- `fn to_ascii_lowercase(s: String) -> String`
- `fn to_ascii_uppercase(s: String) -> String`

### `std::sys`
- `effect Sys`
- `fn args() -> Vec[String] with(Sys)`
- `fn env(key: String) -> Option[String] with(Sys)`
- `fn exit(code: i32) -> ! with(Sys)`
- `fn cwd() -> String with(Sys, Failed[Error])`
- `fn temp_dir() -> String with(Sys)`
- `fn os() -> String`
- `fn arch() -> String`

### `std::testing`
- `builtin fn assert(cond: bool)`
- `builtin fn assert_eq[T: Eq + Show](actual: T, expected: T)`

### `web::dom`
- `enum Attr derive(Eq, Show) { Pair(name: String, value: String), BoolAttr(name: String, enabled: bool) }`
- `type KeyedItem = (key: String, node: Node) derive(Eq, Show)`
- `enum Node derive(Eq, Show) { Element(tag: String, attrs: Vec[Attr], children: Vec[Node]), Text(content: String), Anchor(slot_id: String, branch_key: String, child: Node), KeyedList(slot_id: String, items: Vec[KeyedItem]), Empty }`
- `fn attr(name: String, value: String) -> Attr`
- `fn class(value: String) -> Attr`
- `fn id(value: String) -> Attr`
- `fn disabled(enabled: bool) -> Attr`
- `fn main(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn div(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn section(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn header(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn footer(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn h1(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn h2(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn h3(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn p(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn span(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn ul(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn li(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn button(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn a(attrs: Vec[Attr], children: Vec[Node]) -> Node`
- `fn text(content: String) -> Node`
- `fn empty() -> Node`
- `fn when(slot_id: String, cond: bool, render: fn() -> Node) -> Node`
- `fn switch_branch(slot_id: String, branch_key: String, render: fn() -> Node) -> Node`
- `fn each_keyed[T](slot_id: String, items: Vec[T], key_of: fn(T) -> String, render: fn(T) -> Node) -> Node`
- `fn render_html(node: Node) -> String`

### `web::tea`
- `effect Tea`
  - `Tea::dispatch(msg: String)`
- `type Cell[T] = (value: T, dirty: bool)`
- `fn cell[T](initial: T) -> Cell[T]`
- `fn get[T](c: Cell[T]) -> T`
- `fn set[T](c: Cell[T], next: T) -> Cell[T]`
- `fn is_dirty[T](c: Cell[T]) -> bool`
- `fn clear_dirty[T](c: Cell[T]) -> Cell[T]`
- `fn map[T, U](c: Cell[T], f: fn(T) -> U) -> U`

## 5. Mandatory 5-Item Output Self-Check Checklist

Before returning Gobln code, verify every item:
1. **Pure & canonical:** Zero `pub`, `mut`, `for`, `while`, `loop`, `return`, `iter()`, `self`, or `x as T` casts (use `widen`/`narrow`/`bitcast`/`retag`).
2. **Delimiters & arrows:** Generics use `[...]`, static paths use `::` (`.` is value-only), `match` arms use `->` (never `=>`), records use `type Name = (...);` (never braces `{...}`).
3. **Imports & casing:** Single-item imports use `::` paths (`use std::io::Console;`), multi-item imports use braces (`use std::io::{Console, Fs};`), or call `std::...` directly without `use` (`std` is reserved, local modules require `use`); write prelude variants unqualified (`Some`, `None`, `Ok`, `Err`, `Continue`, `Stop`); module qualifiers are lowercase (`vec`, `map`, `math`, `string`, `hasher`).
4. **Traits & effects:** Only the closed built-in traits are implemented via pure same-module `impl` (with `hash_into` for `Hash`, no `derive` for `Numeric`/`Parse`/`ParseRadix`, excluding built-in-only `AsPath`); all called effects appear in `with(...)`.
5. **Dot-calls & errors:** Prefer dot-call chaining (`s.trim().parse[T]()`, `x.(mod::fn)(y)`); never apply `?` directly to `Option[T]` (convert via `opt.ok_or(err)?`).
