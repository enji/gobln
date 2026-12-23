# gobln Language Reference (AI Edition)

Concise reference for writing valid `.gob` code.

## 1. Primitive & Built-in Types

- Signed integers: `i32`, `i64` (default unsuffixed integer literal; e.g., `42`, `1_000`, `0xFF`, `0b1010`, `7i32`).
- Unsigned integers: `u8`, `u16`, `u32`, `u64`, `usize` (e.g., `0u8`, `10u32`, `42usize`). Unsuffixed literals unify contextually when an unsigned type is expected (e.g., `xs[0]`, `0..len(xs)`).
- ASCII byte literals: `b'...'` (`0x00`–`0x7F`, plus escapes `b'\n'`, `b'\r'`, `b'\t'`, `b'\\'`, `b'\''`, `b'\0'`, `b'\xNN'`) strictly have type `u8`. Non-ASCII byte literals (e.g. `b'あ'`) are compile errors. Use `b - b'0'` on `u8` bytes (arithmetic on `char` like `'9' - '0'` is disallowed).
- Floating-point: `f32`, `f64` (digits required on both sides of `.`: `0.0`, `0.5`, `1.25f32`). `f32`/`f64` implement unified total-order `Eq`, `Ord` (`Ord.cmp -> Ordering`), and `Hash` (`-0.0 == +0.0`, `-Inf < finite < +Inf < NaN`, single canonical `NaN` class across `==`, `<`, `Map`, `Set`, and `SortedMap`); use `std.float` (`float.is_nan`, `float.is_finite`, `float.ieee_eq`, `float.minimum`, `float.maximum`, `float.clamp`; not in Prelude) for raw IEEE 754-2019 semantics (`NaN` propagates, `-0.0 < +0.0`, `float.clamp(x, lo, hi)` expects `lo <= hi` and evaluates `minimum(maximum(x, lo), hi)` — unlike `Ord.clamp(NaN, 0.0, 1.0) == 1.0`). `Numeric` includes `+`, `-`, `*`, `/`, `%`, `sum`, and `product`.
- Other primitives: `bool` (`true`, `false`), `char` (`'a'`, `'\n'`), `String`, `()` (unit), `!` (bottom/diverging type; coerces into any expected branch type such as `if bad { Sys.exit(1i32) } else { 42 }`, supports 0-arm `match x {}`, and rejects non-diverging paths in `-> !` functions).
- Conversions (implicit conversions are forbidden):
  - Primitive numeric casts use explicit functions (`x as T` in expressions is forbidden): `widen[T](x)`, `narrow[T](x)`, `bitcast[T](x)`, `retag[T](x)`.
  - Lossless target-independent widening uses `widen[T](x)` (`u8->u16/u32/u64/usize/i32/i64/f32/f64`, `u16->u32/u64/usize/i32/i64/f32/f64`, `u32->u64/usize/i64/f64`, `usize->u64`, `i32->i64/f64`, `f32->f64`), returning `T`. `usize -> i64` and lossy pairs (`i64/u64 -> f64`, `i32/u32 -> f32`, `i* -> u*`) are rejected (`E0209_INVALID_CONVERSION`).
  - Checked narrowing uses `narrow[T](x)` (`i64 -> i32`, `f64 -> i64`, etc.), returning `Option[T]`.
  - Same-bit-width primitive bit reinterpretation uses `bitcast[T](x)` (`i32 <-> u32`, `f32 <-> u32`/`i32`, `i64 <-> u64`, `f64 <-> u64`/`i64`).
  - Zero-cost nominal-wrapper / phantom-type / identical-layout retagging uses `retag[Target](x)` (e.g., `Id[User] -> Id[Admin]`, `Point -> Velocity`, `Point -> (i64, i64)`). Both `bitcast` and `retag` also work as dot calls (`x.bitcast[u64]()`, `id.retag[Id[Admin]]()`).
- Unsigned `+`, `-`, `*` and integer `sum` / `product` trap on overflow/underflow; use `saturating_sub(a, b)` for saturating subtraction. Unary `-` is forbidden on unsigned types.
- Bitwise operators on integer types: `&`, `|`, `^`, `<<`, `>>` (arithmetic shift for signed, logical shift for unsigned), unary `~`. Bitwise binds tighter than comparisons (`n & 1 == 0` parses as `(n & 1) == 0`).

## 2. Nominal Records, Tuples, Enums & Generics

- Generics use `[]`: `Vec[T]`, `Slice[T]`, `Array[T, N]`, `Option[T]`, `Result[T, E]`, `Step[T]`, `Map[K, V]`, `Set[T]`, `PriorityQueue[T]`, `Deque[T]`, `SortedMap[K, V]`, `Heap[T]`, `Grid[T]`, `NonEmpty[T]`, `BitSet`.
- Cyclic or graph structures without GC use `Arena[T]` + typed index `Id[T]`.
- `std.collections.*`: per-collection submodules under `stdlib/collections/`: `std.collections.map` (`Map[K, V]`; `map.update(m, k, default, f)` inserts `default` without calling `f` if absent, updates via `f(v)` and drops `default` if present, propagates effects on `f`, FBIP in-place when `rc == 1`), `std.collections.set` (`Set[T]`; `set.union`, `set.intersection` in `O(min(|a|, |b|))`, `set.difference`), `std.collections.priority_queue` (pure-Gobln max-heap `PriorityQueue[T]` over `Vec[T]`: `new[T]()`, `len`, `push`, `pop`, `peek`), `std.collections.bitset` (dense fixed-length `BitSet` over `Vec[u64]` with zero-masked trailing bits: `new(len: usize)`, `ones(len: usize)`, bit-width `len`, `get`, `set`, `clear`, `toggle`, `count_ones`, `count_zeros`, `next_set_bit`, `next_clear_bit`, `and`, `or`, `xor`), `std.collections.deque` (`Deque[T]`, `deque.*`: `is_empty`, `front`, `back`, `get_or`), `std.collections.sorted_map` (`SortedMap[K, V]`, `sorted_map.*`: `is_empty`, `contains_key`, `get_or`, `min_entry`), `std.collections.heap` (`Heap[T]`, `heap.*`: `is_empty`, `peek_or`), `std.collections.arena` (`Arena[T]`, `Id[T]`, `arena.*`, `get -> T`: `is_empty`), `std.collections.grid` (`Grid[T]`, `grid.*` using `(width, height)` / `(x, y)` `usize` coordinates over row-major `y * width + x` storage, plus `len`, `is_empty`, `in_bounds`, `get_or`, `row`, `col`, `swap`, `fill`), `std.collections.slice` (`Slice[T]`, `slice.*`: `get_or`), and `std.collections.nonempty` (`NonEmpty[T]`, `nonempty.*`: `singleton`, `get_or`, `last`). All collection types support Controlled First-Argument ADL via their submodule.
- `Slice[T]` (`std.collections.slice`, also in Prelude) is an immutable RC-backed view over a `Vec[T]` buffer (`vec.slice(xs, start, end)`, `slice.slice(s, start, end)`, `slice.to_vec(s)`, `slice.len(s)` / `len(s)`, `slice.is_empty(s)` / `is_empty(s)`, `slice.get(s, i)`, `s[i]`, and all traversal primitives). Mutating the original `Vec[T]` while a `Slice[T]` is live automatically triggers Copy-on-Write, leaving the slice unchanged.
- `Array[T, N]` (`std.collections.array`; `Array` and `array` namespace in Prelude, **strictly stack-allocated**) and `Vec[T]` (`std.collections.vec`; `Vec` and `vec` namespace in Prelude; functions stay qualified under `array.*` / `vec.*` or dot calls) provide fixed-size inline stack arrays and FBIP-managed dynamic arrays (`vec.new`, `vec.with_capacity`, `vec.repeat`, `vec.from_array`, `vec.get`, `vec.push`, `vec.set`, `vec.pop`, `vec.update`, `vec.swap`, `vec.append`, `vec.reverse`, `vec.sort_by_key`, `vec.dedup`, `vec.binary_search`, `vec.permutations`, `vec.combinations`, `vec.next_permutation`, `vec.slice`). `vec.repeat`, `vec.permutations`, and `vec.combinations` work for any unconstrained `[T]` via Perceus RC (no `Clone` bound). All other `std.collections.*` types require explicit `use std.collections.<name>...;` imports.
- **Nominal records (`type`):** Gobln has no `struct` keyword. Define records as named tuples with optional defaults, optional `derive(...)`, and mandatory trailing `;`:
  - `type Point = (x: i64, y: i64) derive(Eq, Ord, Hash, Show);`
  - Construct via positional constructor `Point(1, 2)` (`ParseErr("invalid")`, `Pair[i64, String](1, "a")`), declaration-order named constructor `Point(x: 1, y: 2)` (with optional default omission `OptSpec(help: "version")`), or expected-type anonymous tuple `let p: Point = (1, 2);`.
  - Anonymous named tuples `(x: 1, y: 2)`, brace literals `Point { x: 1, y: 2 }`, out-of-order named fields `Point(y: 2, x: 1)`, and labeled args on regular functions / unnamed `enum` variants (`Err(err: "...")`) are forbidden. Named-field `enum` variants accept both positional `Command.Move(1, 2)` and declaration-order named `Command.Move(x: 1, y: 2)`.
  - Single-element anonymous tuples require a trailing comma: `let err: ParseErr = ("missing",);` (or use `ParseErr("missing")`).
  - **Single-arg variant shorthand:** When constructing a single-argument `enum` variant whose expected payload is a single-field nominal record, the inner constructor/tuple may be omitted: `Err("invalid")` desugars to `Err(("invalid",))`.
- **Closed built-in traits & custom `impl` (no user `trait` or inherent `impl`):**
  - User-defined `trait` declarations and inherent `impl MyType { ... }` blocks do not exist (`E0109_FORBIDDEN_CONSTRUCT`), and `self` / `&self` parameters are forbidden.
  - Custom `impl Trait for Type` (and generic `impl[T: Bound] Trait for Wrapper[T]`) IS supported for the 8 closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath` — excluding built-in-only `AsPath`) on user-defined nominal types in their defining module (`E0304_ORPHAN_IMPL` across modules; `E0306_BUILTIN_IMPL_TARGET` on primitives/built-ins/compiler-owned types including `Hasher`, `Ordering`, `ParseError`). Methods must be strictly pure (`E0201_EFFECT_MISMATCH`), with no duplicates or `derive`+`impl` overlap (`E0204_DUPLICATE_DEFINITION`).
  - `derive(Eq, Ord, Hash, Show)` (plus derive-only `Discriminant` and `CRepr`) is supported. `Numeric`, `Parse`, and `ParseRadix` have **no `derive`** (`E0305_NON_DERIVABLE_TRAIT`) and **no default method bodies** (all 8 `Numeric` methods required). `impl Ord` requires `Eq` (`E0303_UNSATISFIED_TRAIT_BOUND`).
  - **Streaming `Hasher` (`std.hasher`, Prelude):** `impl Hash for T` implements `fn hash_into(x: T, h: Hasher) -> Hasher` using `hasher.new()` / `hasher.new_seeded(seed)` / `h.write_*` (dot-call chainable, with length-prefixed `write_string`) / `h.finish() -> u64`. Nested generic impls thread state directly: `Hash.hash_into(w.value, h.write_u32(w.tag))`. `Hash.hash(x) -> u64` remains available as the 1-arg shorthand `Hash.hash_into(x, hasher.new()).finish()`.
  - `impl Ord for T` implements `fn cmp(a: T, b: T) -> Ordering` (returning `Ordering.Less` / `Ordering.Equal` / `Ordering.Greater`).
  - Polymorphic prelude operations (`get_or`, `get_or_else`, `and_then`, `len`, `is_empty`, `to_string`, `collect`, traversals) AND same-named user/imported functions with distinct first-parameter types (e.g., `use math.vec3.{Vec3, scale, add}; use math.vec2.{Vec2, scale, add};` in `b.scale(s).add(a)`) dispatch statically at compile time with zero runtime dictionary allocation.
  - **Controlled First-Argument ADL:** When an unqualified call `f(arg0, ...)` or dot call `arg0.f(...)` has no matching candidate in lexical scope or Prelude, the compiler falls back to searching **only** the `pub` functions (or built-in receiver methods) of `arg0`'s single defining module whose first parameter unifies with `arg0` (e.g., `xs.dedup().sort_by_key(|x| x).reverse()`, `s.slice(1, 3).to_vec()`, `m.get("a")`, or `use math.vec3.Vec3; v.scale(2.0).add(w)` without importing individual functions). Lexical definitions and Prelude fused operations always take precedence; private `fn` items are excluded; ADL never inspects `arg1+` and never triggers on untyped `[]` (`vec.push([], 1)` or `let xs: Vec[T] = [];` is required) or unconstrained generic type parameters `T`.
  - **Koka-style dot-call sugar (no `|>` operator):** `expr.fn(args)` / `expr.fn[T](args)` desugars to `fn(expr, args)` / `fn[T](expr, args)`. The pipeline operator `|>` is removed / forbidden (`E0109_FORBIDDEN_CONSTRUCT`). Wrap range, binary, and unary receivers in parentheses (`(0..10).map(...)`, `(a + b).fn()`). Record function-typed fields take precedence over dot-call sugar on collision. Unparenthesized `expr.mod.fn(args)` is disallowed (parsed as field access); use parenthesized `expr.(mod.fn)(args)` instead. Module qualifiers are strictly lowercase (`math.gcd`, `math.PI`, `vec.new()`, `string.from_bytes`, `bigint.from_i64`, `io.println`), while PascalCase is reserved for Effects (`Console.*`, `Fs.*`, `Sys.*`, `Clock.*`), Types/Enums (`ErrorKind.*`, `ParseError.*`, `Option.*`, `Result.*`), and closed built-in traits.
- **HTML DSL (`std.html`):** Uses `effect Html`, `enum Attr` (`Id`, `Class`, `Style`, `Href`, `Disabled`, `Data`, `OnClick`, `OnInput`), and stack-allocated attribute array literals: `div([Class("card"), Data("id", "1")], || h2([], || text(title)))`.
- Sum types (`enum`) use tuple variants only (no `{ ... }` variants):
  - `enum Shape { Circle(f64), Rect(w: f64, h: f64), Empty }`
  - Match arms use `->` and must be exhaustive.
- Bidirectional `[]` inference (canonical empty `Vec` syntax):
  - Use bare `[]` whenever `Vec[T]` is inferred from context (return values, function arguments, record fields, and `fold` / `foldb` / `scan` / `scanb` accumulators).
  - When a `let` binding requires an explicit element type, prefer `let xs: Vec[T] = [];` over `vec.new[T]()`.
  - Explicit type arguments are allowed on calls when needed: `deque.new[usize]()`, `map.new[String, i64]()`, or `vec.new[T]()` only if an inline `[]` cannot be inferred without an awkward temporary binding.
- Non-nested `Option[T]` automatically lifts `v: T` to `Some(v)` when `Option[T]` is expected.

## 3. Bindings, Comments, Imports, Functions, Lambdas & Pipelines

- **Immutable bindings, `const` & comments:**
  - Module-level constants use `const NAME: Type = expr;` (top-level `let` is removed with `E0109`; type annotation is mandatory; pure expressions including calls/constructors like `path.new("a")` are allowed; effects, cycles, and duplicates are rejected; forward references between `const` items work). `const` is forbidden inside blocks.
  - Local bindings use `let x = expr;` (`mut`, `var`, reassignment `x = expr;`, and compound assignments are forbidden). Local `let`, params, closure params, and `match` bindings are **case-insensitive** (`let A: Path = path.new("a"); A.join("b")`), and local-to-local `let` rebinding is allowed.
  - **Shadowing prohibited (`E0204`):** `const`, `let`, params, local `fn`, closures, and `match` bindings may NOT shadow types, traits, effects, `const` bindings, or in-scope enum variants. Lowercase module names remain shadowable by local values (value wins on `.`; use `expr.(mod.fn)(args)` to disambiguate).
  - **`match` Rule M2 (guards):** Match arms support `pattern if guard -> expr`. Only enum variants match as variants; bare non-variant identifiers bind variables (or error if colliding with `const`/type/trait/effect — compare constants with guards: `v if v == LIMIT -> ...`). Guarded arms do not satisfy exhaustiveness.
  - Only single-line `// ...` comments are allowed (`/* ... */` block comments are forbidden). Doc comments `/// ...` are allowed only immediately before top-level declarations with no blank lines in between.
- `use` statements MUST appear at the top of the file before any declaration. Wildcard imports (`use mod.*;`) are forbidden.
  - Single-item imports use dot path: `use std.io.Console;`, `use std.sys.Sys;`, `use std.string.ParseError;`, `use std.collections.deque.Deque;`
  - Multi-item imports use braces: `use std.io.{Console, Fs};` and `use std.collections.bitset.{self, BitSet};` (binds both leaf module `bitset` and `BitSet`; `self` is contextual only inside `{...}`, not globally reserved, no `use self.foo;`, no `as` alias; prefer `use path;` over standalone `use path.{self};`).
  - Module imports use lowercase names: `use std.math;` (exposes `math.gcd`, `math.PI`); imported and Prelude modules can also qualify types in type positions (`use std.collections.bitset;` -> `bitset.BitSet`, `Option[bitset.BitSet]`, `vec.Vec[i64]`, `array.Array[i64, 3]`). Unimported dotted paths like `std.collections.bitset.BitSet` are rejected with an import hint.
  - Inline child modules: `mod helper { ... }` (lowercase `name`; `mod foo;` without `{ ... }` and `pub mod` are forbidden; supports `//!` inner docs, top-of-block `use`, and nesting) defines canonical child module `<parent>.helper`, lexically inherits the enclosing module's imports/decls without `use super::*;`, and never leaks inner `use` bindings outward. It collides as a hard error (`E0204`) with `<stem>/helper.gob`, duplicate `mod helper`, or a same-name `use` binding.
  - Selective: `use std.error.catch;` / `use std.math.{gcd, mod_pow, popcount, PI, sqrt};`
  - Aliased: `use std.collections.map.Map as Dict;`
  - Opt-in `std.math` provides constants (`PI`, `TAU`, `E`), exact integer/modular math (`abs_i64`, `gcd`, `lcm`, `extended_gcd`, `mod_inv`, `mod_pow`, `pow_u64`, `isqrt`, `icbrt`, `binomial`), bit intrinsics overloaded across `u32`/`u64`/`usize` (`popcount`, `leading_zeros`, `trailing_zeros`, `next_power_of_two`), and portable `f64` math (`sqrt`, `cbrt`, `hypot`, `lerp`, `to_radians`, `to_degrees`, `floor`, `ceil`, `round` half-away-from-zero, `abs`, `ln`, `log2`, `log10`, `exp`, `sin`, `cos`, `tan`, `atan2`).
  - **Comparison & clamping (`Ord.{max, min, clamp}`):** Available with no `use` import: 1-arg `xs.max()` / `xs.min()` / `std.iter.max(xs)` returns `Option[T]`; 2-arg `a.max(b)` / `a.min(b)` / `max(a, b)` / `min(a, b)` / `Ord.max(a, b)` / `Ord.min(a, b)` returns `T` (left-biased on ties); 3-arg `x.clamp(lo, hi)` / `clamp(x, lo, hi)` / `Ord.clamp(x, lo, hi)` returns `T` (expects `lo <= hi`, returns `x` on boundary ties). Floats use Gobln's unified total order (`-Inf < finite < +Inf < NaN`, `-0.0 == +0.0`), so `clamp(NaN, lo, hi)` returns `hi`. User-defined `fn max`/`fn min`/`fn clamp` are never shadowed.
  - Opt-in `std.bigint` (`use std.bigint.BigInt;`) provides arbitrary-precision signed integers (`from_i64`, `from_u64`, checked narrowing `to_i64`/`to_u64`, `to_f64`, `add`, `sub`, `mul`, `div`, `rem`, `neg`, `abs`, `pow`, `gcd`, `mod_pow`, `bit_len`, `signum`, `is_zero`) with full closed built-in trait support (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`) and Controlled First-Argument ADL (`a.pow(256u32).mod_pow(e, m)`). Its optional runtime (`gobln-rt-bigint` / conditional Wasm helpers) is linked/emitted only when `BigInt` is reachable post-DCE.
- Functions returning `()` omit `-> ()`. Zero-arg functions are `fn f()` and called `f()`.
- **Tail expressions & local `return`:** Prefer the final expression of a block for normal return values. For early exits, `return expr;` (or bare `return;` in `()`-returning bodies) has bottom type `!` and exits strictly the innermost `fn` or closure (including fused-loop closures such as `foldb`, `map`, `find_map`, `flat_map`). `if cond { return x; }` may omit `else` and trailing `;`. `return` is forbidden inside `const` initializers and cannot cross a `handle` body or handler arm boundary (`E0208_INVALID_OPERATION`); a `return` inside a `fn` or closure nested wholly inside `handle` is allowed.
- **Non-capturing local `fn`:** Blocks may declare `fn helper(x: i64) -> i64 { ... }` items (no `pub`, no local generics yet, no enclosing `[T]`, no local `type`/`enum`/`impl`/`mod`/`use`). Local `fn`s are hoisted across the block (enabling forward calls, self-recursion, and mutual recursion), never capture enclosing `let` bindings or parameters (`E0208_INVALID_OPERATION` — pass them as explicit arguments instead), declare `with(...)` explicitly (no effect inheritance), must be called directly (or via dot call `x.helper(...)`), are excluded from `gob doc`, and are automatically pruned by DCE or inlined when pure and contract-free.
- Entrypoint & exit codes: `fn main()` or `fn main() with(...)` (no parameters, Unit return). Normal return exits with `0`; unhandled `with(Failed[E])` prints to `stderr` and exits with `1`; `Sys.exit(code: i32) -> ! with(Sys)` (`use std.sys.Sys;`) exits immediately with `code`.
- **Lambdas & captures (Tier 1 fast path & Tier 2 fat closures):** `|x| x + 1`, `|acc, x| { let y = x * 2; acc + y }`, `|(a, b), _| a + b`, `|| 42`.
  - Non-capturing lambdas have zero env overhead and zero heap allocation; when coerced to a first-class `fn(A) -> B` value, they pack `(thunk(f), null)`.
  - Capturing lambdas (including transitive nested captures) use **Tier 1 (zero-boxing)** at local direct-call sites, immediate calls, fused loop builtins/combinators, and specializable HOFs (automatic specialization, devirtualization, and Phase 1/2 env unboxing — no `inline` keyword).
  - When a capturing lambda escapes (returned from `fn`, stored in `Vec`/arrays/tuples/`Option`/`Result`/structs/enums, merged across `if`/`match`, assigned to `fn(...)`, or passed to recursive/unspecializable HOFs), it automatically boxes into a **Tier 2 2-word fat closure `(code, env_ptr)`** (`i64` on `wasm32`, `{ ptr, ptr }` on native 64-bit) with a unified indirect call ABI `(env_ptr, args...) -> ret` and Perceus `env_drop` cleanup (code `9`).
  - Named `fn` items (top-level and local `fn`) remain strictly non-capturing (`E0208_INVALID_OPERATION`), and `extern "C"` FFI callbacks reject capturing closures (`E0214_INVALID_FFI`).
  - Pure `fn(...)` slots enforce their declared effect set (`E0201_EFFECT_MISMATCH`).
  - Perceus RC keeps `env` borrowed (no double-drop on repeated calls), `dup`s captured RC values when returned/consumed, and drops captured fields deterministically after the last use (strict drop-fields-before-free order for `env_drop`, with 0 extra bytes on any heap header).
- Dot call: `x.f(a)` desugars to `f(x, a)`. `x.f()?` desugars to `(x.f())?`. (`|>` is removed / `E0109`.)
- Parameter tuple destructuring (irrefutable patterns only): `fn dot((x1, y1): (i64, i64), (x2, y2): (i64, i64)) -> i64 { x1 * x2 + y1 * y2 }`.
- In-file unit tests: Top-level `test "description" { ... }` blocks can access private functions/types in the same file, are type-checked during normal builds, are stripped from production binaries, and run under `gob test`.

## 4. Algebraic Effects, Effect Aliases & Postfix `?`

- Declare effects in parentheses: `fn load(p: String) -> String with(Fs, Failed[IoError])`.
- Pure functions MUST omit `with(...)` (empty `with()` is a syntax error).
- Compose reusable effect aliases with `+`:
  - Prelude defines `effect Io = Console + Fs;`.
  - User-defined: `effect AppEffects = Console + Failed[ParseErr];` (aliases flatten recursively into primitive sets; `with(Io)` and `with(Console, Fs)` are mutually interchangeable).
- Standard I/O & process effects:
  - `Console` operations are qualified (`Console.println`, `Console.print`, `Console.eprint`, `Console.eprintln`, `Console.read_line`); stdio helpers `print`, `println`, `eprint`, and `eprintln` are re-exported directly in Prelude (`with(Console)`, also satisfied by `with(Io)`), delegate to `Console.*`, and are also available as `io.*` after `use std.io;`.
  - **Paths (`std.path`, `Path`, `AsPath`):** `Path` (`type Path = (raw: String) derive(Eq, Ord, Hash)` with `impl Show` returning `p.raw`) is re-exported in Prelude so `Fs` calls work without `use std.path;`; import `use std.path;` for pure lexical POSIX `/` helpers (`path.new`, `path.to_string`, `path.join[P: AsPath]`, `path.is_absolute`, `path.parent`, `path.file_name`, `path.extension`, `path.normalize` — UTF-8 only, no symlink resolution). `AsPath` (`AsPath.as_path(p) -> Path` / `p.as_path()`) is built-in only for `Path` (identity) and `String` (zero-copy wrap; no `derive`, no manual `impl`, no implicit `String -> Path` coercion outside `[P: AsPath]`). All path-taking `Fs.*` ops accept any `P: AsPath` at call sites (independent `[P: AsPath, Q: AsPath]` on `copy`/`rename`) and normalize to `Path` for the effect ABI and `handle` arms. Prelude `path(entry: DirEntry) -> String` coexists with `use std.path;`.
  - `Shell.run(program: String, args: Vec[String]) -> CmdOutput` returns `(code: i32, stdout: String, stderr: String)`.
  - Opt-in `std.sys` (`use std.sys.Sys;` or `use std.sys.{Sys, args, env, exit, cwd, os, arch};`) provides `Sys.args() -> Vec[String] with(Sys)`, `Sys.env(key: String) -> Option[String] with(Sys)`, `Sys.exit(code: i32) -> ! with(Sys)`, `Sys.cwd() -> String with(Sys, Failed[Error])`, plus pure target queries `Sys.os() -> String` and `Sys.arch() -> String`.
- Two-tier error model & postfix `?` (`Result[T, E]` -> `T with(Failed[E])`, same precedence as `()`, `.x`, `[i]`):
  - Prelude provides `ErrorKind` (`NotFound`, `PermissionDenied`, `AlreadyExists`, `InvalidInput`, `InvalidData`, `UnexpectedEof`, `TimedOut`, `Interrupted`, `Unsupported`, `Io`, `Other`) and `Error = (kind: ErrorKind, message: String, cause: Option[String] = Option.None)` (`error.new(kind, msg)`, `error.other(msg)`).
  - Pure parsers return `Result[T, ParseErr]` and promote into `with(Failed[Error])` via `Result.map_err` + `Result.or_fail` / `?`; OS/I/O ops raise `with(Failed[Error])` via `Failed.fail(err)` / `Failed.raise(err)` and are caught via `Failed.catch(|| ...)` / `catch(|| ...)`.
  - `let lines = Fs.read_to_string(path)?.(string.lines)();`
  - `let text = path.(Fs.read_to_string)()?;`
  - Multiple error types compose as `with(Failed[E1], Failed[E2])`.
  - `opt?` on `Option[T]` is a compile error; write `Option.ok_or(opt, err)?` or `opt.(Option.ok_or)(err)?`.
  - Fallback extraction and chaining for `Option[T]` and `Result[T, E]` use `get_or(x, default)`, `get_or_else(x, fallback)`, and `and_then(x, f)` (or qualified `Option.*` / `Result.*`); `get_or_else` takes `|| expr` for `Option[T]` and `|e| expr` for `Result[T, E]` and evaluates lazily only on `None` / `Err(e)`, while `and_then` evaluates `f` lazily only on `Some(v)` / `Ok(v)`.
- Handle effects with `handle`:
  - `handle { expr } { Failed[IoError].raise(e) -> fallback }`

## 5. Strings & Multi-Line String Literals

- Single-line `"..."`: no unescaped newlines; supports `{expr}` interpolation (`Show`) and escapes `\\`, `\"`, `\'`, `\n`, `\r`, `\t`, `\0`, `\u{HEX}`, `\{`, `\}`, `{{`, `}}`. Use prelude `to_string(x)` to convert any `Show` value to `String`.
- Single-line raw `r"..."`: no escapes, no interpolation, no newlines.
- Multi-line `""" ... """` and raw `r""" ... """` (Swift / C# 11 rules):
  - Opening newline (and optional spaces/tabs on the opening line) is stripped.
  - Closing `"""` must be preceded only by leading whitespace, which sets the base indentation stripped from every non-empty literal line.
  - Non-empty lines indented shallower than (or with mismatched spaces/tabs vs) closing `"""` are compile errors; whitespace-only lines become blank lines.
  - In `""" ... """`, single `"` and `""` need no escaping (escape `\"` only right before closing quotes or for literal `\"\"\"`), trailing `\` suppresses a newline, escapes expand *after* dedenting, and `{expr}` values are never dedented.
- String operations, parsing & FBIP construction (`std.string`, available via `string.*`, dot calls `s.trim().parse[T]()`, and Controlled First-Argument ADL):
  - There is no `StringBuilder`; use `string.with_capacity`, `string.append`, `string.push_char`, and `string.join` for $O(N)$ in-place FBIP growth (`with_capacity(0usize)` performs zero heap allocation; shared/static strings CoW safely).
  - Strict parsing: `string.parse[T: Parse](s)` (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `bool`, `BigInt`) and `string.parse_radix[T: ParseRadix](s, radix: u32)` (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `BigInt`; radix `2u32..=36u32`) return `Result[T, ParseError]` (`Empty`, `InvalidDigit`, `Overflow`, `InvalidRadix`, `InvalidUtf8`) without trimming whitespace. Promote into `with(Failed[Error])` via `s.trim().parse[i64]().map_err(to_error).or_fail()`.
  - UTF-8 conversions & combinators: `from_bytes` (strict UTF-8 -> `Result[String, ParseError]`), `from_chars`, `bytes`, `chars`, `lines` (`\n` and `\r\n`, omitting trailing empty line), `split(s, sep)` (traps if `sep == ""`), `split_once(s, sep)` (`-> Option[(String, String)]`; `sep == ""` returns `Option.Some(("", s))`), `split_whitespace`, `strip_prefix(s, prefix)` / `strip_suffix(s, suffix)` (`-> Option[String]`), `trim`, `trim_start`, `trim_end`, `contains`, `starts_with`, `ends_with`, `replace` (`from == ""` returns `s` unchanged), and `join(parts: Vec[String], sep: String)` (pre-sized FBIP join, also via `parts.join(sep)`).

## 6. Ranges, Traversals, Contracts & Static Termination

- Discrete ranges: `a..b` (half-open `[a, b)`), `a..=b` (closed `[a, b]`), `a..` (unbounded `RangeFrom[T]`).
- Full scans (`each`, `fold`, `collect`, `sum`, `product`, `max`, `min`, `count`, `rev`) reject unbounded `a..` and `Unbounded` recipes unless bounded first via `take`, `take_while`, or `zip` with a bounded source (`rev` also rejects `MayTerminate` recipes). `sum` and `product` trap on checked integer overflow; 1-arg `max` and `min` return `Option[T]` (`None` on empty; 2-arg `a.max(b)` / `Ord.max(a, b)` and 3-arg `x.clamp(lo, hi)` / `Ord.clamp(x, lo, hi)` return `T`).
- `guard cond;` may be used inside `collect`, `each`, `eachb`, `fold`, `foldb`, `scan`, or `scanb` lambdas to skip elements cleanly.
- Fused pipeline sources & transformers: `unfold(seed, |s| Some((item, next_s)) | None)` (lazy `MayTerminate` source; no `unfold_forever`), `scan(xs, init, |s, x| next_s)` and `scanb(xs, init, |s, x| Continue(next_s) | Stop(last_s))` (lazy fused recipes in Rust `scan` order — emit `next_s` after each step, do not emit `init`, empty -> `[]`, append `.collect()` to materialize `Vec[S]`), `map`, `filter`, `filter_map`, `flat_map` (fuses nested ranges/iterables with zero intermediate `Vec`), `flatten`, `step_by(xs, step: usize)` (traps if `step == 0`), `chain(xs, ys)`, `zip(xs, ys)` (stops at shorter input; bounded if either side is bounded), `cartesian(xs, ys)` (lexicographic `(a, b)` pairs; outer `xs` may be `RangeFrom` with short-circuit/bounded consumers; inner `ys` must be bounded and restartable — `Range`, `RangeInclusive`, `Vec`, `Slice`, `Array`, or `.collect()`ed — rejecting `unfold`/`scan`/`scanb`/bound recipes; empty `ys` skips the outer loop immediately; distinct from multiplicative `product`; note `cartesian(0..w, 0..h)` walks column-major `(x, y)` and `range2d` is intentionally omitted), `grid.coords(g)` / `g.coords()` (`(x, y)` in row-major order: outer `y`, inner `x`), `grid.entries(g)` / `g.entries()` (`(x, y, T)` in a single row-major pass without per-cell bounds checks), `zip_with_index(xs)` (yields `(item, index: usize)`), `string.bytes(s)` (`u8` stream), `string.chars(s)` (`char` stream), `windows(xs, size: usize)` (overlapping `Slice[T]` views), and `chunks(xs, size: usize)` (non-overlapping `Slice[T]` views over `Vec[T]`/`Slice[T]`, final chunk may be shorter; both `windows` and `chunks` trap if `size == 0`).
- **Affine local recipe bindings:** A fused recipe (`unfold`, `scan`, `scanb`, or a pipeline rooted at one) may be bound to an immutable local `let` variable (e.g., `let triangles = (1..).scan(0, |acc, k| acc + k); triangles.find(...)`) and consumed at most once in the same scope; runtime operands (`source`, `seed`, `init`, `count`, `step`) evaluate eagerly left-to-right while callbacks stay delayed until consumption. There are no first-class `Stream` or `Iterator` types, and recipes cannot be aliased, reused, returned, passed to regular `fn`s, stored in containers, merged across `if`/`match`, or consumed across a `handle` boundary (`E0208_INVALID_OPERATION`).
- Short-circuit consumers (`eachb`, `foldb`, `find`, `find_map`, `position`, `nth`, `any`, `all`) and `scanb` accept `a..` and `Unbounded` recipes directly; `eachb`/`foldb`/`scanb` stop on `Stop(val)` (`Continue(next)` keeps iterating).
- Iterative loops & contracts: Use `converge(init, max_steps, |s| ...)` for bounded convergence, `event_loop(init, |s| ...)` with `with(Diverge)` for long-lived loops, and `requires <bool>` / `ensures <bool>` for pure contracts.
- Recursion without `with(Diverge)` is permitted for structural recursion on `match` subterms or guarded integer reduction on a single parameter (`n / C` with `C >= 2` under `n != 0`, `n >> K` under `n > 0` / unsigned `n != 0`, `n - C` under `n > 0`, `a % b` under `b != 0`).

## 7. Complete Example

```gobln
type ParseErr = (msg: String) derive(Eq, Show);

fn parse_pos(s: String) -> Result[i64, ParseErr] {
  if s == "10" {
    Ok(10)
  } else {
    Err(("invalid",))
  }
}

fn summarize(x: i64, opt: Option[i64]) -> i64 with(Failed[ParseErr]) {
  let base = parse_pos("10")?;
  let miss: ParseErr = ("missing",);
  let extra = opt.(Option.ok_or)(miss)?;
  base + extra + x
}

fn main() with(Io) {
  let msg = """
    Result summary:
    value = {handle { summarize(5, Some(7)) } { Failed[ParseErr].raise(_) -> 0 }}
    """;
  Console.println(msg);
}
```

## 6. Standalone WASI Target Status

- **Standard WASI Preview 1 (no `gobln_host` required):** `Console` (`print`, `println`, `eprint`, `eprintln`, `read_line` via `fd_write`/`fd_read`), `Sys` (`args`, `env`, `exit` via `args_*`/`environ_*`/`proc_exit`), and `Clock` timestamps (`now_ms`, `monotonic_ns` via `clock_time_get`).
- **Remaining `gobln_host` imports (emitted only when reachable post-DCE):** `Clock.sleep_ms` (`sleep_ms`), 13 `Fs.*` file/directory operations (`fs_*`), `Shell.run` (`shell_run`), and `Async.yield` (`async_yield`).
