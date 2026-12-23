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
| `Option::Some`, `Fs::read_to_string` | Dot separator: `Some` / `Option.Some`, `Fs.read_to_string` |
| `match x { Some(v) => v }` | Arrow `->`: `match x { Some(v) -> v, None -> 0 }` |
| `struct P { x: i64 }`, `P { x: 1 }`, `(x: 1)` | `type P = (x: i64);` constructed via `P(1)`, `P(x: 1)`, or `let p: P = (1,);` |
| `x as u64`, `convert[u64](x)` | `widen[u64](x)`, `narrow[T](x)`, `bitcast[T](x)`, `retag[T](x)` |
| `Vec.push(xs, x)`, `Math.gcd(a, b)`, `x.math.gcd(b)` | Lowercase modules (`vec.push`, `math.gcd`), dot-call `xs.push(x)`, or `x.(math.gcd)(b)` |
| `use std.io.{Console};` (for single item) | Single item: `use std.io.Console;` / Multi-item: `use std.io.{Console, Fs};` |
| `trait Foo { ... }`, `impl MyType { ... }`, `self` | No user `trait`, no inherent `impl`, no `self`; custom `impl` only for closed built-in traits (excluding built-in-only `AsPath`) |
| `type V = (x: i64) derive(Numeric);` | `derive(...)` only for `Eq`, `Ord`, `Hash`, `Show`; `Numeric`/`Parse`/`ParseRadix` require manual `impl` |
| `impl Hash for T { fn hash(x: T) -> u64 { ... } }` | Implement `fn hash_into(x: T, h: Hasher) -> Hasher` (1-arg `Hash.hash(x)` is shorthand) |
| `0.` / `.5` / `1e-5` / `range(0, 10)` | `0.0` / `0.5` / `1.0e-5` / `0..10` (`0..=10`, unbounded `0..`) |
| `'9' - '0'`, `/* block comment */`, `with()` | `b'9' - b'0'` on `s.bytes()`, `//` line comments only, omit `with(...)` when pure |

**Closed Built-in Traits:**
- `Eq` (`eq(a: T, b: T) -> bool`) — derivable
- `Ord` (`cmp(a: T, b: T) -> Ordering`, requires `Eq`) — derivable
- `Hash` (`hash_into(x: T, h: Hasher) -> Hasher`; 1-arg `Hash.hash(x) -> u64` calls `hash_into(x, hasher.new()).finish()`) — derivable
- `Show` (`show(x: T) -> String`) — derivable
- `Numeric` (`zero`, `one`, `add`, `sub`, `mul`, `div`, `rem`, `neg`) — **no `derive`, no defaults**
- `Parse` (`parse(s: String) -> Result[T, ParseError]`) — **no `derive`, no defaults**
- `ParseRadix` (`parse_radix(s: String, radix: u32) -> Result[T, ParseError]`) — **no `derive`, no defaults**
- `AsPath` (`as_path(p) -> Path`) — built-in only for `Path` and `String`; **no `derive`, no manual `impl`**
- Custom `impl[T: Bound] Trait for Type` must live in the type's defining module, be strictly pure (no `with(...)`), and must not duplicate `derive(...)` or another `impl` for the same `(Type, Trait)`.

**Imports & Naming:**
- Single item: `use std.io.Console;`, `use std.sys.Sys;`, `use std.string.ParseError;`
- Multi-item: `use std.io.{Console, Fs};`
- Modules are lowercase (`vec`, `map`, `set`, `slice`, `string`, `math`, `bigint`, `hasher`, `io`). PascalCase is only for effects (`Console`, `Fs`, `Sys`, `Clock`, `Io`), types/enums (`ErrorKind`, `ParseError`, `Option`, `Result`), and traits.
- Use dot-call chaining (`expr.fn(args)`, `expr.(mod.fn)(args)`, `s.trim().parse[i64]()`); the pipeline operator `|>` is forbidden (`E0109`). Wrap ranges and binary/unary expressions in parens (`(0..10).map(...)`, `(a + b).fn()`).

## 2. Canonical Verified Example

```gobln
use std.io.Console;
use std.string.ParseError;
use std.math;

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
      None -> Err(ParseError.InvalidDigit),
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
  let g = 12u64.(math.gcd)(18u64);
  let h = Hash.hash(Item(name: "ok", count: total));
  println("count={len(parsed)} total={total} gcd={g} hash_nz={h != 0u64}");
}
```

## 3. Standalone WASI Target Status

- **Standard WASI Preview 1 (zero `gobln_host` imports):** `Console` (`print`, `println`, `eprint`, `eprintln`, `read_line` via `fd_write`/`fd_read`), `Sys` (`args`, `env`, `exit` via `args_*`/`environ_*`/`proc_exit`), `Clock` timestamps (`now_ms`, `monotonic_ns` via `clock_time_get`).
- **Remaining `gobln_host` imports (emitted only when reachable post-DCE):** `sleep_ms`, `fs_*` ops, `shell_run`, `async_yield`.

## 4. Concise Standard Library Signatures

### `std.async`
- `effect Async`
  - `Async.yield_now()`

### `std.bigint`
- `fn from_i64(n: i64) -> BigInt`
- `fn from_u64(n: u64) -> BigInt`
- `fn to_i64(n: BigInt) -> Option[i64]`
- `fn to_u64(n: BigInt) -> Option[u64]`
- `fn to_f64(n: BigInt) -> f64`
- `fn add(a: BigInt, b: BigInt) -> BigInt`
- `fn sub(a: BigInt, b: BigInt) -> BigInt`
- `fn mul(a: BigInt, b: BigInt) -> BigInt`
- `fn div(a: BigInt, b: BigInt) -> BigInt`
- `fn rem(a: BigInt, b: BigInt) -> BigInt`
- `fn neg(a: BigInt) -> BigInt`
- `fn abs(a: BigInt) -> BigInt`
- `fn pow(base: BigInt, exp: u32) -> BigInt`
- `fn gcd(a: BigInt, b: BigInt) -> BigInt`
- `fn mod_pow(base: BigInt, exp: BigInt, modulus: BigInt) -> BigInt`
- `fn bit_len(n: BigInt) -> u64`
- `fn signum(n: BigInt) -> i32`
- `fn is_zero(n: BigInt) -> bool`

### `std.cmdopt`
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
- `fn run(cmd: Command) -> Matches with(Sys, Io)`
- `fn unwrap_or_exit[T](cmd: Command, res: Result[T, CliError]) -> T with(Sys, Io)`

### `std.collections.arena`
- `arena.new[T]() -> Arena[T]`
- `arena.len[T](a: Arena[T]) -> usize`
- `arena.alloc[T](a: Arena[T], val: T) -> (Arena[T], Id[T])`
- `arena.get[T](a: Arena[T], id: Id[T]) -> T`
- `arena.set[T](a: Arena[T], id: Id[T], val: T) -> Arena[T]`
- `fn is_empty[T](a: Arena[T]) -> bool`

### `std.collections.array`
- `fn array_is_empty_len(n: usize) -> bool`

### `std.collections.bitset`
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

### `std.collections.deque`
- `deque.new[T]() -> Deque[T]`
- `deque.len[T](dq: Deque[T]) -> usize`
- `deque.push_back[T](dq: Deque[T], val: T) -> Deque[T]`
- `deque.push_front[T](dq: Deque[T], val: T) -> Deque[T]`
- `deque.pop_front[T](dq: Deque[T]) -> (Deque[T], Option[T])`
- `deque.pop_back[T](dq: Deque[T]) -> (Deque[T], Option[T])`
- `deque.get[T](dq: Deque[T], idx: usize) -> Option[T]`
- `fn is_empty[T](dq: Deque[T]) -> bool`
- `fn front[T](dq: Deque[T]) -> Option[T]`
- `fn back[T](dq: Deque[T]) -> Option[T]`
- `fn get_or[T](dq: Deque[T], idx: usize, default: T) -> T`

### `std.collections.grid`
- `grid.new[T](width: usize, height: usize, fill: T) -> Grid[T]`
- `grid.width[T](g: Grid[T]) -> usize`
- `grid.height[T](g: Grid[T]) -> usize`
- `grid.get[T](g: Grid[T], x: usize, y: usize) -> Option[T]`
- `grid.set[T](g: Grid[T], x: usize, y: usize, val: T) -> Grid[T]`
- `grid.coords[T](g: Grid[T]) -> Vec[(usize, usize)]`
- `grid.entries[T](g: Grid[T]) -> Vec[(usize, usize, T)]`
- `fn len[T](g: Grid[T]) -> usize`
- `fn is_empty[T](g: Grid[T]) -> bool`
- `fn in_bounds[T](g: Grid[T], x: usize, y: usize) -> bool`
- `fn get_or[T](g: Grid[T], x: usize, y: usize, default: T) -> T`
- `fn row[T](g: Grid[T], y: usize) -> Option[Vec[T]]`
- `fn col[T](g: Grid[T], x: usize) -> Option[Vec[T]]`
- `fn swap[T](g: Grid[T], x1: usize, y1: usize, x2: usize, y2: usize) -> Grid[T]`
- `fn fill[T](g: Grid[T], val: T) -> Grid[T]`

### `std.collections.heap`
- `heap.new[T]() -> Heap[T]`
- `heap.len[T](h: Heap[T]) -> usize`
- `heap.push[T](h: Heap[T], val: T) -> Heap[T]`
- `heap.peek[T](h: Heap[T]) -> Option[T]`
- `heap.pop[T](h: Heap[T]) -> (Heap[T], Option[T])`
- `fn is_empty[T](h: Heap[T]) -> bool`
- `fn peek_or[T](h: Heap[T], default: T) -> T`

### `std.collections.map`
- `map.new[K, V]()`
- `map.len(m)`
- `map.insert(m, k, v)`
- `map.get(m, k)`
- `map.contains(m, k)`
- `map.remove(m, k)`
- `map.keys(m)`
- `map.values(m)`
- `map.update(m, k, default, f: fn(V) -> V)`

### `std.collections.nonempty`
- `nonempty.new[T](head: T, tail: Vec[T]) -> NonEmpty[T]`
- `nonempty.from_vec[T](xs: Vec[T]) -> Option[NonEmpty[T]]`
- `nonempty.head[T](ne: NonEmpty[T]) -> T`
- `nonempty.len[T](ne: NonEmpty[T]) -> usize`
- `nonempty.push[T](ne: NonEmpty[T], val: T) -> NonEmpty[T]`
- `nonempty.get[T](ne: NonEmpty[T], idx: usize) -> Option[T]`
- `fn singleton[T](val: T) -> NonEmpty[T]`
- `fn get_or[T](ne: NonEmpty[T], idx: usize, default: T) -> T`
- `fn last[T](ne: NonEmpty[T]) -> T`

### `std.collections.priority_queue`
- `type PriorityQueue[T] = (data: Vec[T])`
- `fn new[T]() -> PriorityQueue[T]`
- `fn len[T](pq: PriorityQueue[T]) -> usize`
- `fn push[T: Ord](pq: PriorityQueue[T], val: T) -> PriorityQueue[T]`
- `fn pop[T: Ord](pq: PriorityQueue[T]) -> (PriorityQueue[T], Option[T])`
- `fn peek[T](pq: PriorityQueue[T]) -> Option[T]`

### `std.collections.set`
- `set.new[T]()`
- `set.len(s)`
- `set.insert(s, x)`
- `set.contains(s, x)`
- `set.remove(s, x)`
- `set.to_vec(s)`
- `set.union(a, b)`
- `set.intersection(a, b)`
- `set.difference(a, b)`

### `std.collections.slice`
- `len(s)`
- `is_empty(s)`
- `slice.get(s, idx: usize)`
- `slice.slice(s, start: usize, end: usize)`
- `slice.to_vec(s)`
- `fn slice_sum_i64(s: Slice[i64]) -> i64`
- `fn get_or[T](s: Slice[T], idx: usize, default: T) -> T`

### `std.collections.sorted_map`
- `sorted_map.new[K, V]() -> SortedMap[K, V]`
- `sorted_map.len[K, V](m: SortedMap[K, V]) -> usize`
- `sorted_map.insert[K, V](m: SortedMap[K, V], k: K, v: V) -> SortedMap[K, V]`
- `sorted_map.get[K, V](m: SortedMap[K, V], k: K) -> Option[V]`
- `sorted_map.min_key[K, V](m: SortedMap[K, V]) -> Option[K]`
- `sorted_map.keys[K, V](m: SortedMap[K, V]) -> Vec[K]`
- `fn is_empty[K, V](m: SortedMap[K, V]) -> bool`
- `fn contains_key[K, V](m: SortedMap[K, V], k: K) -> bool`
- `fn get_or[K, V](m: SortedMap[K, V], k: K, default: V) -> V`
- `fn min_entry[K, V](m: SortedMap[K, V]) -> Option[(K, V)]`

### `std.collections.vec`
- `vec.new[T]()`
- `vec.repeat[T](val: T, count: usize)`
- `vec.from_array[T, N](arr: Array[T, N])`
- `len(v)`
- `vec.get(v, idx: usize)`
- `vec.push(v, elem)`
- `vec.update(xs, idx: usize, f: fn(T) -> T)`
- `vec.swap(xs, i: usize, j: usize)`
- `vec.append(xs, ys)`
- `vec.sort_by_key[T, K: Ord](xs, key: fn(T) -> K)`
- `vec.dedup[T: Eq](xs)`
- `vec.binary_search[T: Ord](xs, target: T)`
- `vec.permutations[T](xs)`
- `vec.next_permutation[T: Ord](xs)`
- `vec.slice(v, start: usize, end: usize)`
- `fn vec_sum_i64(xs: Vec[i64]) -> i64`
- `fn vec_product_i64(xs: Vec[i64]) -> i64`
- `fn vec_count_positive(xs: Vec[i64]) -> i64`
- `fn unused_stdlib_helper(a: i64, b: i64) -> i64`

### `std.error`
- `error.new(kind: ErrorKind, message: String) -> Error`
- `error.other(message: String) -> Error`
- `error.with_cause(message: String, cause: String) -> Error`
- `Failed.fail(err: E) -> ! with(Failed[E])`
- `Failed.catch(|| { ... }) -> Result[T, E]`
- `Result.Ok(v: T) / Result.Err(e: E)`
- `Result.map_err[T, E, F](res: Result[T, E], f: fn(E) -> F) -> Result[T, F]`
- `Result.or_fail[T, E](res: Result[T, E]) -> T with(Failed[E])`
- `Result.get_or[T, E](res: Result[T, E], default: T) -> T`
- `Result.get_or_else[T, E](res: Result[T, E], fallback: fn(E) -> T) -> T`
- `Result.and_then[T, U, E](res: Result[T, E], f: fn(T) -> Result[U, E]) -> Result[U, E]`
- `Option.ok_or(opt: Option[T], err: E) -> Result[T, E]`
- `Option.get_or[T](opt: Option[T], default: T) -> T`
- `Option.get_or_else[T](opt: Option[T], fallback: fn() -> T) -> T`
- `Option.and_then[T, U](opt: Option[T], f: fn(T) -> Option[U]) -> Option[U]`
- `expr?`
- `context(message: String, || { ... }) -> T with(Failed[Error])`
- `enum ErrorKind derive(Eq, Show) { NotFound, PermissionDenied, AlreadyExists, InvalidInput, InvalidData, UnexpectedEof, TimedOut, Interrupted, Unsupported, Io, Other }`
- `type Error = (kind: ErrorKind, message: String, cause: Option[String] = ...) derive(Eq, Show)`
- `fn get_or[C, T](x: C, default: T) -> T`
- `fn get_or_else[C, F, T](x: C, fallback: F) -> T`
- `fn and_then[C, F, R](x: C, f: F) -> R`
- `fn with_cause(message: String, cause: String) -> Error`

### `std.ffi`

### `std.float`
- `float.is_nan(x) -> bool`
- `float.is_finite(x) -> bool`
- `float.ieee_eq(a, b) -> bool`
- `float.minimum(a, b) -> T`
- `float.maximum(a, b) -> T`
- `float.clamp(x, lo, hi) -> T`

### `std.hasher`
- `fn new() -> Hasher`
- `fn new_seeded(seed: u64) -> Hasher`
- `fn write_bool(h: Hasher, v: bool) -> Hasher`
- `fn write_char(h: Hasher, v: char) -> Hasher`
- `fn write_i32(h: Hasher, v: i32) -> Hasher`
- `fn write_i64(h: Hasher, v: i64) -> Hasher`
- `fn write_u8(h: Hasher, v: u8) -> Hasher`
- `fn write_u16(h: Hasher, v: u16) -> Hasher`
- `fn write_u32(h: Hasher, v: u32) -> Hasher`
- `fn write_u64(h: Hasher, v: u64) -> Hasher`
- `fn write_usize(h: Hasher, v: usize) -> Hasher`
- `fn write_f32(h: Hasher, v: f32) -> Hasher`
- `fn write_f64(h: Hasher, v: f64) -> Hasher`
- `fn write_string(h: Hasher, s: String) -> Hasher`
- `fn finish(h: Hasher) -> u64`

### `std.html`
- `enum Attr { Id(String), Class(String), Style(String), Href(String), Disabled(bool), Data(key: String, value: String), OnClick(fn() -> () with(Html)), OnInput(fn(String) -> () with(Html)) }`
- `effect Html`
  - `Html.open_tag(tag: String)`
  - `Html.attr(a: Attr)`
  - `Html.close_tag(tag: String)`
  - `Html.text(content: String)`
- `fn div[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `fn h1[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `fn h2[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `fn p[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `fn span[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `fn button[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `fn a[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `fn ul[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `fn li[C](attrs: C, children: fn() -> () with(Html)) with(Html)`
- `fn text(content: String) with(Html)`

### `std.io`
- `type IoError = (message: String) derive(Eq, Show)`
- `type DirEntry = (path: String, file_name: String) derive(Eq, Show)`
- `fn path(entry: DirEntry) -> String`
- `fn file_name(entry: DirEntry) -> String`
- `effect Console`
  - `Console.print(msg: String)`
  - `Console.println(msg: String)`
  - `Console.eprint(msg: String)`
  - `Console.eprintln(msg: String)`
  - `Console.read_line() -> String`
- `effect Fs`
  - `Fs.read_to_string(path: Path) -> Result[String, IoError]`
  - `Fs.read(path: Path) -> Result[Vec[u8], IoError]`
  - `Fs.write(path: Path, contents: Vec[u8]) -> Result[(), IoError]`
  - `Fs.write_string(path: Path, contents: String) -> Result[(), IoError]`
  - `Fs.copy(from: Path, to: Path) -> Result[u64, IoError]`
  - `Fs.rename(from: Path, to: Path) -> Result[(), IoError]`
  - `Fs.remove_file(path: Path) -> Result[(), IoError]`
  - `Fs.exists(path: Path) -> Result[bool, IoError]`
  - `Fs.create_dir(path: Path) -> Result[(), IoError]`
  - `Fs.create_dir_all(path: Path) -> Result[(), IoError]`
  - `Fs.remove_dir(path: Path) -> Result[(), IoError]`
  - `Fs.remove_dir_all(path: Path) -> Result[(), IoError]`
  - `Fs.read_dir(path: Path) -> Result[Vec[DirEntry], IoError]`
- `effect Clock`
  - `Clock.now_ms() -> i64`
  - `Clock.monotonic_ns() -> i64`
  - `Clock.sleep_ms(ms: i64)`
- `effect Io = Console + Fs`
- `fn print(s: String) with(Console)`
- `fn println(s: String) with(Console)`
- `fn eprint(s: String) with(Console)`
- `fn eprintln(s: String) with(Console)`

### `std.iter`
- `enum Ordering derive(Eq, Ord, Hash, Show) { Less, Equal, Greater }`
- `fn len[C](xs: C) -> usize`
- `fn is_empty[C](xs: C) -> bool`
- `fn saturating_sub[T: Numeric](a: T, b: T) -> T`
- `fn map[T, U, C](xs: C, f: fn(T) -> U) -> Vec[U]`
- `fn filter[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]`
- `fn filter_map[T, U, C](xs: C, f: fn(T) -> Option[U]) -> Vec[U]`
- `fn flat_map[T, U, C, I](xs: C, f: fn(T) -> I) -> Vec[U]`
- `fn flatten[T, C](xs: C) -> Vec[T]`
- `fn step_by[T, C](xs: C, step: usize) -> Vec[T]`
- `fn chain[T, C1, C2](xs: C1, ys: C2) -> Vec[T]`
- `fn zip[T, U, C1, C2](xs: C1, ys: C2) -> Vec[(T, U)]`
- `fn cartesian[T, U, C1, C2](xs: C1, ys: C2) -> Vec[(T, U)]`
- `fn zip_with_index[T, C](xs: C) -> Vec[(T, usize)]`
- `fn windows[T, C](xs: C, size: usize) -> Vec[Slice[T]]`
- `fn chunks[T, C](xs: C, size: usize) -> Vec[Slice[T]]`
- `fn take[T, C](xs: C, n: usize) -> Vec[T]`
- `fn drop[T, C](xs: C, n: usize) -> Vec[T]`
- `fn take_while[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]`
- `fn drop_while[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]`
- `fn skip_while[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]`
- `fn rev[T, C](xs: C) -> Vec[T]`
- `fn each[T, C](xs: C, f: fn(T) -> ())`
- `fn eachb[T, C](xs: C, f: fn(T) -> Step[()])`
- `fn fold[T, A, C](xs: C, init: A, f: fn(A, T) -> A) -> A`
- `fn foldb[T, A, C](xs: C, init: A, f: fn(A, T) -> Step[A]) -> A`
- `fn unfold[S, T](seed: S, step: fn(S) -> Option[(T, S)]) -> Vec[T]`
- `fn scan[T, S, C](xs: C, init: S, f: fn(S, T) -> S) -> Vec[S]`
- `fn scanb[T, S, C](xs: C, init: S, f: fn(S, T) -> Step[S]) -> Vec[S]`
- `fn collect[T, C](xs: C) -> Vec[T]`
- `fn sum[T: Numeric, C](xs: C) -> T`
- `fn product[T: Numeric, C](xs: C) -> T`
- `fn max[T: Ord, C](xs: C) -> Option[T]`
- `fn min[T: Ord, C](xs: C) -> Option[T]`
- `fn count[T, C](xs: C) -> usize`
- `fn find[T, C](xs: C, pred: fn(T) -> bool) -> Option[T]`
- `fn find_map[T, U, C](xs: C, f: fn(T) -> Option[U]) -> Option[U]`
- `fn position[T, C](xs: C, pred: fn(T) -> bool) -> Option[usize]`
- `fn nth[T, C](xs: C, n: usize) -> Option[T]`
- `fn any[T, C](xs: C, pred: fn(T) -> bool) -> bool`
- `fn all[T, C](xs: C, pred: fn(T) -> bool) -> bool`
- `fn converge[S](init: S, max_steps: i64, f: fn(S) -> Step[S]) -> Option[S]`
- `fn event_loop[S](init: S, f: fn(S) -> Step[S]) -> S with(Diverge)`
- `fn range_sum(start: i64, end: i64) -> i64`
- `fn range_sum_inclusive(start: i64, end: i64) -> i64`

### `std.math`
- `let const PI: f64`
- `let const TAU: f64`
- `let const E: f64`
- `fn abs_i64(x: i64) -> i64`
- `fn gcd(a: u64, b: u64) -> u64`
- `fn lcm(a: u64, b: u64) -> u64`
- `fn extended_gcd(a: i64, b: i64) -> (i64, i64, i64)`
- `fn mod_inv(a: u64, m: u64) -> Option[u64]`
- `fn mod_pow(base: u64, exp: u64, modulus: u64) -> u64`
- `fn pow_u64(base: u64, exp: u32) -> u64`
- `fn isqrt(n: u64) -> u64`
- `fn icbrt(n: u64) -> u64`
- `fn binomial(n: u64, k: u64) -> u64`
- `fn popcount(x: u32) -> u32`
- `fn popcount(x: u64) -> u32`
- `fn popcount(x: usize) -> u32`
- `fn leading_zeros(x: u32) -> u32`
- `fn leading_zeros(x: u64) -> u32`
- `fn leading_zeros(x: usize) -> u32`
- `fn trailing_zeros(x: u32) -> u32`
- `fn trailing_zeros(x: u64) -> u32`
- `fn trailing_zeros(x: usize) -> u32`
- `fn next_power_of_two(x: u32) -> u32`
- `fn next_power_of_two(x: u64) -> u64`
- `fn next_power_of_two(x: usize) -> usize`
- `fn sqrt(x: f64) -> f64`
- `fn cbrt(x: f64) -> f64`
- `fn hypot(x: f64, y: f64) -> f64`
- `fn lerp(a: f64, b: f64, t: f64) -> f64`
- `fn to_radians(deg: f64) -> f64`
- `fn to_degrees(rad: f64) -> f64`
- `fn floor(x: f64) -> f64`
- `fn ceil(x: f64) -> f64`
- `fn round(x: f64) -> f64`
- `fn abs(x: f64) -> f64`
- `fn ln(x: f64) -> f64`
- `fn log2(x: f64) -> f64`
- `fn log10(x: f64) -> f64`
- `fn exp(x: f64) -> f64`
- `fn sin(x: f64) -> f64`
- `fn cos(x: f64) -> f64`
- `fn tan(x: f64) -> f64`
- `fn atan2(y: f64, x: f64) -> f64`

### `std.path`
- `type Path = (raw: String) derive(Eq, Ord, Hash)`
- `fn new(raw: String) -> Path`
- `fn to_string(p: Path) -> String`
- `fn is_absolute(p: Path) -> bool`
- `fn join[P: AsPath](base: Path, part: P) -> Path`
- `fn parent(p: Path) -> Option[Path]`
- `fn file_name(p: Path) -> Option[String]`
- `fn extension(p: Path) -> Option[String]`
- `fn normalize(p: Path) -> Path`

### `std.shell`
- `type CmdOutput = (code: i32, stdout: String, stderr: String) derive(Eq, Show)`
- `effect Shell`
  - `Shell.run(program: String, args: Vec[String]) -> CmdOutput`

### `std.string`
- `enum ParseError derive(Eq, Show) { Empty, InvalidDigit, Overflow, InvalidRadix, InvalidUtf8 }`
- `fn to_error(err: ParseError) -> Error`
- `fn to_string[T: Show](x: T) -> String`
- `fn parse[T: Parse](s: String) -> Result[T, ParseError]`
- `fn parse_radix[T: ParseRadix](s: String, radix: u32) -> Result[T, ParseError]`
- `fn with_capacity(cap: usize) -> String`
- `fn append(s: String, other: String) -> String`
- `fn push_char(s: String, c: char) -> String`
- `fn from_bytes(bs: Vec[u8]) -> Result[String, ParseError]`
- `fn from_chars(cs: Vec[char]) -> String`
- `fn bytes(s: String) -> Vec[u8]`
- `fn chars(s: String) -> Vec[char]`
- `fn contains(s: String, pat: String) -> bool`
- `fn starts_with(s: String, prefix: String) -> bool`
- `fn ends_with(s: String, suffix: String) -> bool`
- `fn replace(s: String, from: String, to: String) -> String`
- `fn split_once(s: String, sep: String) -> Option[(String, String)]`
- `fn strip_prefix(s: String, prefix: String) -> Option[String]`
- `fn strip_suffix(s: String, suffix: String) -> Option[String]`
- `fn lines(s: String) -> Vec[String]`
- `fn split(s: String, sep: String) -> Vec[String]`
- `fn split_whitespace(s: String) -> Vec[String]`
- `fn trim_start(s: String) -> String`
- `fn trim_end(s: String) -> String`
- `fn trim(s: String) -> String`
- `fn string_is_empty(s: String) -> bool`
- `fn join(parts: Vec[String], sep: String) -> String`
- `fn string_join(xs: Vec[String], sep: String) -> String`

### `std.sys`
- `effect Sys`
- `fn args() -> Vec[String] with(Sys)`
- `fn env(key: String) -> Option[String] with(Sys)`
- `fn exit(code: i32) -> ! with(Sys)`
- `fn cwd() -> String with(Sys, Failed[Error])`
- `fn os() -> String`
- `fn arch() -> String`

### `std.testing`
- `fn assert(cond: bool)`
- `fn assert_eq[T: Eq + Show](actual: T, expected: T)`
- `fn testing_i64_eq(a: i64, b: i64) -> bool`

## 5. Mandatory 5-Item Output Self-Check Checklist

Before returning Gobln code, verify every item:
1. **Pure & canonical:** Zero `pub`, `mut`, `for`, `while`, `loop`, `return`, `iter()`, `self`, or `x as T` casts (use `widen`/`narrow`/`bitcast`/`retag`).
2. **Delimiters & arrows:** Generics use `[...]`, paths use `.` (never `::`), `match` arms use `->` (never `=>`), records use `type Name = (...);` (never braces `{...}`).
3. **Imports & casing:** Single-item imports use dot paths (`use std.io.Console;`), multi-item imports use braces (`use std.io.{Console, Fs};`), module qualifiers are lowercase (`vec`, `map`, `math`, `string`, `hasher`).
4. **Traits & effects:** Only the closed built-in traits are implemented via pure same-module `impl` (with `hash_into` for `Hash`, no `derive` for `Numeric`/`Parse`/`ParseRadix`, excluding built-in-only `AsPath`); all called effects appear in `with(...)`.
5. **Dot-calls & errors:** Prefer dot-call chaining (`s.trim().parse[T]()`, `x.(mod.fn)(y)`); never apply `?` directly to `Option[T]` (convert via `opt.ok_or(err)?`).
