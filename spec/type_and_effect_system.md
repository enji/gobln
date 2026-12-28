# Gobln Language Specification: Type System, Collections, Traits, Algebraic Effects, and Full-Stack Web (`type_and_effect_system.md`)

This document defines **Gobln**'s unified tuple data model, bidirectional type inference (tuples, arrays, and `Option` auto-lifting), explicit conversion primitives, standard collection hierarchy, traits, algebraic effects (`with(...)`), full-stack web features (HTML DSL and RPC), and totality checking.

---

## 1. Unified Tuple Data Model and Bidirectional Type Inference

All values in Gobln follow **immutable value semantics**. Source-level Gobln has no tracing GC, explicit references (`&T`, `&mut T`), user-facing smart pointers (`Box`, `Rc`, `Arc`, `RefCell`), or `null`. (Internal reference counting or copy-on-write may be used by the compiler/runtime for FBIP.)

### 1.1 Records (`type`) with Default Fields and Nominal Separation
```gobln
type Point = (x: i64, y: i64) derive(Eq, Ord, Show);
type OptSpec = (short: Option[char] = None, help: String = "");
```
- `Point` and an aliased or structurally identical `(x: i64, y: i64)` are distinct nominal types; implicit conversion between them is forbidden.
- Nominal `type` records can be constructed in three ways (all lowering uniformly to `IrInst::StructNew`):
  1. **Positional constructor:** `Point(1, 2)`, `ParseErr("invalid")`, `Pair[i64, String](1, "a")`, omitting trailing fields that declare defaults (`OptSpec('v')`).
  2. **Declaration-order named constructor:** `Point(x: 1, y: 2)`, `OptSpec(help: "version")`. Named arguments MUST follow declaration order (out-of-order labels like `Point(y: 2, x: 1)`, unknown/duplicate labels, mixed positional+named args, or omitted fields without defaults trigger `E0207_INVALID_FIELD`).
  3. **Expected-type anonymous tuple conversion:** `let p: Point = (1, 2);` (trailing fields with defaults may be omitted).
- Anonymous named tuples `(x: 1, y: 2)` and brace struct literals `Point { x: 1, y: 2 }` are forbidden (`E0109_FORBIDDEN_CONSTRUCT`). Labeled arguments on regular function calls (`foo(x: 1)`) or unnamed `enum` variants (`Err(err: "invalid")`) are rejected (`E0207_INVALID_FIELD`). Named-field `enum` variants accept both positional `Command::Move(1, 2)` and declaration-order named `Command::Move(x: 1, y: 2)` construction.

### 1.2 Bidirectional Type Inference Rules
Four bidirectional inference and type-specification rules reduce boilerplate:

1. **Anonymous tuple literal -> nominal `type`:**
   An anonymous tuple `(32, 32)` converts to a nominal `type` only when the expected type is determined by context (e.g., `let p: Point = (32, 32);`, function argument, return type, `enum` payload, or default field value).
2. **Array literals `[1, 2, 3]` -> `Array[T, N]` / `Vec[T]` and empty literal `[]` unification:**
   - A non-empty array literal with no expected type defaults to a fixed-length `Array[T, N]` (stack-allocated when non-escaping, heap RC-promoted when escaping). Direct `Array[fn(...) -> ..., N]` is rejected at parse time (`E0101_UNEXPECTED_TOKEN`).
   - When the expected type is `Vec[T]`, it constructs `Vec[T]` according to context. To build `Set[T]`, `Map[K, V]`, `Deque[T]`, or `String` from an iterable chain, use `.collect()` with an expected type annotation.
   - An empty literal `[]` with an unresolved expected type is not rejected immediately; it starts as `Vec[?T]` with a fresh type variable `?T` and unifies across all arguments in `fold` / `foldb` / `scan` / `scanb`, pipelines, and polymorphic calls (including initial values and closure bodies). Only if `?T` remains unresolved after full type-checking and zonking does the compiler report `E0202_TYPE_MISMATCH`, suggesting `let xs: Vec[T] = [];` or `vec::new[T]()`.
3. **Explicit type arguments and empty collection construction (`func[T](...)` / `vec::new[T]()`):**
   - Both free functions and qualified functions allow explicit type arguments `[T1, T2, ...]` immediately before the argument list (e.g., `id[i64](42)`, `vec::new[i64]()`, `deque::new[u64]()`, `map::new[String, i64]()`). Empty type argument lists `f[]()` are syntax errors; wrong type-argument counts trigger `E0206_ARITY_MISMATCH`.
   - `vec::new[T]()` and an empty literal `[]` inferred as `Vec[T]` lower to the same empty-`Vec` operation in Typed IR.
4. **Auto-lifting into non-nested `Option[T]`:**
   When the expected type is `Option[T]` and `T` itself is not `Option[...]`, a value `v` of type `T` automatically lifts to `Some(v)` (e.g., `let x: Option[i64] = 42;`). Nested `Option[Option[T]]` does not auto-lift to avoid ambiguity.

### 1.3 Tuple-Unified `enum`
```gobln
enum Command derive(Eq, Show) {
  Quit,
  Move(x: i64, y: i64),
  Echo(String),
}
```
- C-style enums and sum types share a single `enum` syntax using parenthesized tuple variants (brace-delimited variants and numeric `as` casts are forbidden; use `derive(Discriminant)` when integer discriminants are needed).
- Enums whose variants all have zero payloads lower to plain integer tags without heap allocation.

### 1.4 Numeric Types, Bitwise Operations, and Explicit Conversion Primitives
- **Built-in primitive types & deferred integer literal inference (`TyVarOrigin::IntLit`):** Signed `i32`, `i64`, unsigned `u8`, `u16`, `u32`, `u64`, `usize`, floats `f32`, `f64`, plus `bool`, `char`, `String`, `()`, and `!` (`i128` and `u128` are not primitive types; valid suffixes are `i32`/`i64`/`u8`/`u16`/`u32`/`u64`/`usize` and `f32`/`f64`). Unsuffixed integer literals create a deferred `TyVarOrigin::IntLit` type variable that unifies contextually across `..`/`..=`, `a[i]`, closures, `let` annotations, arithmetic, and `float::format_fixed(x, digits)`, defaulting to `i64` only when unconstrained. Concrete `i64 -> usize` mismatches still report `E0202_TYPE_MISMATCH`, negative literals on unsigned types report `E0103_INVALID_LITERAL`, and out-of-range values fail at compile time (`zonk_expr` handles negated `i32::MIN` / `i64::MIN` folding).
- **Indexing and lengths (`usize`):** Read-only indexing `xs[i]` takes a `usize` index and returns `T` directly (not `Option[T]`) on `Array[T, N]`, `Vec[T]`, and `Slice[T]` only (`String` and `Map` reject `[]` with `E0208_INVALID_OPERATION`). Constant out-of-bounds `Array` indices fail at compile time (`E0208_INVALID_OPERATION`); dynamic out-of-bounds indices trap at runtime. Use `.get(...)` for non-trapping `Option[T]` lookup. `len(xs)`, `is_empty(xs)`, `zip_with_index`, `windows`, `count`, `take`, and `drop` use `usize` for indices and lengths. ASCII byte literals `b'...'` have strict type `u8`.
- **Checked arithmetic, bitwise operators, and saturating subtraction:**
  - Implicit numeric conversions are forbidden; binary arithmetic and bitwise operators require identical operand types.
  - Unary `-` on unsigned types is a compile error; signed and unsigned `+`, `-`, `*`, and integer `sum` / `product` trap on overflow/underflow. `saturating_sub(a, b)` is provided in the prelude for saturating subtraction.
  - Bitwise `&`, `|`, `^`, `<<`, `>>`, and unary `~` apply to integer types only (logical `!` remains `bool`-only). Right shift `>>` performs an arithmetic shift for signed integers and a logical shift for unsigned integers, with shift counts masked by bit width (`rhs & (W - 1)`).
- **Explicit conversion primitives (legacy `convert[T]` is removed):**
  - All explicit conversions support both direct (`op[T](expr)`) and dot-call (`expr.op[T]()`) calls:
  - `bitcast[Target](expr)`: Same-bit-width primitive bit reinterpretation (`i32 <-> u32`, `f32 <-> u32`, `f32 <-> i32`, `i64 <-> u64`, `f64 <-> u64`, `f64 <-> i64`), returning `Target` directly. Rejects mismatched widths, composite/nominal types, and non-numeric types (`E0209_INVALID_CONVERSION`).
  - `retag[Target](expr)`: Zero-cost type-tag / nominal-wrapper / phantom-type reinterpretation between types with strictly identical runtime memory layout and identical FBIP reference-counting (`RcInc`/`RcDec`) structure (e.g., `Id[User] -> Id[Admin]`, `Conn[Unauth] -> Conn[Auth]`, `Point -> Velocity`, `Point -> (i64, i64)`, `UserId -> OrderId`), returning `Target` directly while preserving `rc == 1` uniqueness. Rejects layout/RC mismatches and primitive-to-primitive bit reinterpretations (`E0209_INVALID_CONVERSION`).
  - `widen[T](expr)`: Target-independent lossless numeric widening returning `T` directly (`u8 -> u16/u32/u64/usize/i32/i64/f32/f64`, `u16 -> u32/u64/usize/i32/i64/f32/f64`, `u32 -> u64/usize/i64/f64`, `usize -> u64`, `i32 -> i64/f64`, `f32 -> f64`). Rejects platform-dependent or lossy conversions such as `usize -> i64`, `usize -> u32/i32/f64`, `u64/i64 -> f64`, `u32/i32 -> f32`, `i* -> u*`, same-width signedness flips, and narrowing pairs (`E0209_INVALID_CONVERSION`).
  - `narrow[T](expr)`: Checked numeric narrowing (e.g., `i64 -> i32`, `i64 -> u64`, `u64 -> i64`, `f64 -> i64`, `f64 -> i32`, `f64 -> f32`, `f32 -> i32`), returning `Option[T]` (`None` on out-of-range or `NaN`).

### 1.5 Bottom Type (`!`)
- `!` (`Ty::Never`) represents diverging computations that never return a value (e.g., `Sys::exit(code: i32) -> ! with(Sys)` or `Result[T, !]`).
- **Asymmetric coercion:** An expression of type `!` coerces into any expected type `T` across `if`/`else` branches, `match` arms, `let` initializers, function arguments, and return positions (e.g., `if cond { Sys::exit(1i32) } else { 42 }` has type `i64`). Conversely, no non-diverging type `T != !` coerces to `!`: a function declared `-> !` whose control flow can fall through with `()` or a value fails with `E0202_TYPE_MISMATCH`.
- **Uninhabited exhaustiveness & restrictions:** A 0-arm `match` on `!` or an empty `enum Empty {}` (`match x {}`) is exhaustive and has type `!`; `match` on `Result[T, !]` does not require an `Err(_)` arm. `!` is forbidden as a direct record (`type`) field type (`E0208_INVALID_OPERATION`).
- **Local `return`:** `return expr` (and bare `return` for `()`) has type `!` (`Ty::Never`) and exits strictly the innermost `fn` or closure — including fused-loop closures such as `foldb` / `map` / `filter` / `find_map` / `flat_map` (so `return Stop(acc)` exits only the `foldb` step closure, never the enclosing `fn`). Unreachable code after `return` is terminated with `Unreachable` in IR. `return` is rejected in `const` initializers / module scope and when it would cross an enclosing `handle` body or handler arm boundary (`E0208_INVALID_OPERATION`); a `return` inside a `fn` or closure nested wholly inside a `handle` is permitted. Perceus RC drops all remaining live owned locals (excluding values moved into the return result) on every early-return path.

---

## 2. Standard Collection Hierarchy

| Category | Types | Layout, Complexity & Role |
| :--- | :--- | :--- |
| **Value / fixed-size array types** | `type` tuples, `Array[T, N]` | Non-escaping locals stay on the stack (`rc = -1` sentinel; RC elements dropped on scope exit via `InlineArrayDropElems`); escaping values (returns, struct/enum fields, containers, closures, effect dicts, nested inner arrays, `Copy` of RC-element arrays, `array::from_vec` `Some`) promote to heap RC boxes. Direct `Array[fn(...) -> ..., N]` is rejected at parse time (`E0101_UNEXPECTED_TOKEN`) |
| **Heap contiguous / views (FBIP)** | `Vec[T]`, `Slice[T]`, `String`, `Deque[T]` | Contiguous buffers; in-place update when `rc == 1`. `Slice[T]` is an RC-backed immutable view `(rc_header, backing_vec, data_ptr, len)` sharing `Vec` storage and triggering CoW on original `Vec` mutation. `String` is UTF-8 with lazy fused `string::bytes` and `string::chars` sources. Direct `fn(...)` elements are rejected in `Deque[T]` (`deque::new`, `deque::push_back`, `deque::push_front`, `collect`) with `E0208_INVALID_OPERATION` |
| **Deterministic flat hash (FBIP)** | `Map[K, V]`, `Set[T]` | Fixed-seed flat hash / IndexMap layout (`std::collections::map` / `std::collections::set`, operations re-exported in Prelude); `O(1)` lookup, `map::update`, `set::union`/`intersection`/`difference`. Direct `fn(...)` keys/values are rejected in `Map[K, V]` (`map::new`, `map::insert`, `collect`) with `E0208_INVALID_OPERATION` |
| **Ordered collections (FBIP)** | `SortedMap[K, V]`, `PriorityQueue[T]`, `Heap[T]` | `O(log N)` ordered lookup, pure-Gobln max-heap `PriorityQueue[T]` (`Vec[T]`-backed FBIP), and scalar min-heap `Heap[T]`. Direct `fn(...)` keys/values are rejected in `SortedMap[K, V]` (`sorted_map::new`, `sorted_map::insert`) with `E0208_INVALID_OPERATION`. `Heap[T]` (`heap::new`, `heap::push`) restricts elements to signed-`i64`-safe scalars (`i32`, `i64`, `u8`, `u16`, `u32`, `bool`, `char`) via `E0208_INVALID_OPERATION`; use `PriorityQueue[T]` for `String`, `u64`, `f64`, `usize`, `fn(...)`, structs, enums, or generic `Ord` |
| **Domain wrappers** | `Arena[T]` + `Id[T]` | Typed index arena for graphs and cyclic structures without GC |
| | `Grid[T]` | Rectangular 2D flat grid. Direct `fn(...)` elements are rejected in `Grid[T]` (`grid::new`, `grid::set`) with `E0208_INVALID_OPERATION` (wrapping structs holding `fn(...)` remain allowed and drop via `drop_fn`) |
| | `NonEmpty[T]` | Non-empty sequence guarantee |
| | `BitSet` | Fixed-length dense `Vec[u64]`-backed bitset (`std::collections::bitset`) with zero-masked trailing bits and FBIP word updates (`len()` is bit width) |

**Disallowed Rust/pointer concepts in source types:** `Box`, `Rc`, `Arc`, `Cell`, `RefCell`, `Mutex`, `&[T]`, `&str`, `Cow`, `LinkedList`, randomized-seed `HashMap`, and raw pointers.

---

## 3. Closed Built-in Traits and Type-Directed Static Dispatch

User-defined `trait` declarations and `impl` blocks do not exist (`E0109_FORBIDDEN_CONSTRUCT`), Higher-Kinded Types (HKT) and associated types are disallowed, and there is no `PartialEq` / `PartialOrd` split. Instead, Gobln provides a **closed, compiler-known set of first-order built-in traits** paired with **compile-time type-directed static dispatch**.

### 3.1 Closed Built-in Traits (`derive(...)` and Generic Bounds)

| Trait | Associated Operations / Syntax | Supported Types |
| :--- | :--- | :--- |
| **`Eq`** | `==`, `!=`, `Eq::eq` (`(Self, Self) -> bool`), `vec::dedup` | Primitives (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `bool`, `char`, `String`, `()`), `BigInt`, tuples & built-in containers (`Option`, `Result`, `Step`, `Vec`, `Slice`, `Array`, `Set`, `Map`) when element types satisfy `Eq`, `derive(Eq)`, or custom `impl Eq for T { fn eq(a: T, b: T) -> bool }` |
| **`Ord`** | `<`, `<=`, `>`, `>=`, `Ord::cmp` (`-> Ordering`), `Ord::max`, `Ord::min`, `Ord::clamp`, 2-arg `max`/`min`, 3-arg `clamp`, 1-arg traversal `max`/`min`, `vec::sort_by_key`, `vec::binary_search`, `vec::next_permutation` (requires `Eq`) | Ordered primitives (`f32`/`f64` use total order `-Inf < finite < +Inf < NaN`, so `clamp(NaN, lo, hi)` returns `hi`), `BigInt`, `Option`, tuples (lexicographic), `derive(Ord)`, or custom `impl Ord for T { fn cmp(a: T, b: T) -> Ordering }` |
| **`Hash`** | Keys of `Map[K, V]` and `Set[T]`, `Hash::hash_into(x, h) -> Hasher`, convenience `Hash::hash(x) -> u64` (`Hash::hash_into(x, hasher::new()).finish()`) | Hashable primitives (`f32`/`f64` normalize `-0.0` to `+0.0` and canonicalize `NaN`), `BigInt`, `Option`, tuples, `derive(Hash)`, or custom `impl Hash for T { fn hash_into(x: T, h: Hasher) -> Hasher }` |
| **`Show`** | `to_string(x)`, `Show::show(x)`, and string interpolation `"{x}"` (`(Self) -> String`) | Primitives, `BigInt`, tuples, built-in containers (`Option`, `Result`, `Step`, `Vec`, `Slice`, `Array`) when element types satisfy `Show`, `derive(Show)`, or custom `impl Show for T { fn show(x: T) -> String }` |
| **`Numeric`** | `+`, `-`, `*`, `/`, `%`, unary `-`, `sum`, `product`, `saturating_sub` (fixed-width ints only) | Built-in numeric types (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `BigInt`) or custom `impl Numeric for T` (**no `derive`, no defaults; all required methods**: `zero`, `one`, `add`, `sub`, `mul`, `div`, `rem`, `neg`) |
| **`Parse`** | `string::parse[T](s)` / `s.parse[T]()` (`-> Result[T, ParseError]`) | Strict parsing (no whitespace trimming) for `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `bool`, `BigInt`, or custom `impl Parse for T { fn parse(s: String) -> Result[T, ParseError] }` (no `derive`) |
| **`ParseRadix`** | `string::parse_radix[T](s, radix)` / `s.parse_radix[T](radix)` (`radix: u32` in `2..=36`) | Integer primitives `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `BigInt`, or custom `impl ParseRadix for T { fn parse_radix(s: String, radix: u32) -> Result[T, ParseError] }` (no `derive`) |
| **`AsPath`** | `AsPath::as_path(p)` / `p.as_path()` (`-> Path`), `Fs::*` path parameters, `path::join[P: AsPath]` | Built-in only for `Path` (identity) and `String` (zero-copy UTF-8 wrap into `Path`); no `derive`, no manual `impl`. Outside `[P: AsPath]` parameters, `String` does NOT implicitly coerce to `Path`. |

- **Return-position type instantiation for `Parse` / `ParseRadix`:** `string::parse` and `string::parse_radix` resolve `T` either from an explicit type argument (`string::parse[i64](s)`, `s.parse[i64]()`, `s.parse_radix[u32](16u32)`) or from expected return-type unification (`let n: Result[i64, ParseError] = string::parse(s);`). Supplying a type `T` that does not implement `Parse` / `ParseRadix` or leaving `T` unconstrained emits `E0202_TYPE_MISMATCH`. Generic user functions may constrain `[T: Parse]` or `[T: ParseRadix]` (unsatisfied bounds report `E0303_UNSATISFIED_TRAIT_BOUND`).

- **Float total order & explicit IEEE 754 helpers (`std::float`):**
  - `f32` and `f64` implement `Eq`, `Ord`, and `Hash` as a single unified total order (no `PartialEq`/`PartialOrd` split): `-0.0 == +0.0` (`Ord::cmp(-0.0, +0.0) == Ordering::Equal` and identical `Hash`), and all quiet/signaling `NaN` bit patterns normalize into one canonical `NaN` equivalence class ordered above `+Inf` (`-Inf < finite < +Inf < NaN`). `Map[f64, V]`, `Set[f64]`, and `SortedMap[f64, V]` (and `f32`) enforce the same total order and hashing consistency.
  - Raw IEEE 754 float predicates, min/max/clamp, and fixed-decimal formatting are provided in `std::float` (`float::is_nan`, `float::is_finite`, `float::ieee_eq`, `float::minimum`, `float::maximum`, `float::clamp`, `float::format_fixed`, not re-exported in Prelude). `float::minimum` and `float::maximum` implement IEEE 754-2019 semantics (`NaN` propagates, `-0.0 < +0.0`), and `float::clamp(x, lo, hi)` evaluates `float::minimum(float::maximum(x, lo), hi)` with single evaluation of each argument (expects `lo <= hi`). This contrasts with `Ord::{min, max, clamp}` total order (`-0.0 == +0.0`, `Ord::clamp(NaN, 0.0, 1.0) == 1.0`). `float::format_fixed(x, digits: usize) -> String` (both `f32` and `f64`, also `x.format_fixed(digits)` via ADL; lossless `f32 -> f64` widening) uses round-half-to-even and traps when `digits > 1024`.

- **Derive-only markers (not valid as generic trait bounds):**
  - `derive(Discriminant)` on `enum` types (generates integer discriminant accessor without `as` casts).
  - `derive(CRepr)` on `type` records (enables C ABI struct passing in `extern "C"`).
- **Generic trait bounds:** Generic functions may bound type parameters only with closed built-in traits (e.g., `fn contains[T: Eq](xs: Vec[T], target: T) -> bool`, `fn join_show[T: Show](xs: Vec[T], sep: String) -> String`). Unknown traits, derive-only markers, or removed container traits (`Iterable`, `FromIter`, `Len`, `FromStr`) in generic bounds or unsatisfied bounds at call/use sites report `E0303_UNSATISFIED_TRAIT_BOUND`.
- **Custom `impl` rules & coherence:**
  - User-defined `trait` declarations and inherent `impl MyType { ... }` blocks remain forbidden (`E0109_FORBIDDEN_CONSTRUCT`), as does method-receiver `self` / `&self` syntax (`self` is contextual only inside `use path::{self, Item};`).
  - Custom `impl[T: Bound] Trait for Type` is permitted **only** for the closed built-in traits (excluding built-in-only `AsPath`) on user-defined nominal `type`/`enum` types in their defining module (cross-module orphan `impl` reports `E0304_ORPHAN_IMPL`; built-in/primitive/compiler-owned targets including `Hasher`, `Ordering`, `ParseError`, `Error`, `ErrorKind` report `E0306_BUILTIN_IMPL_TARGET`).
  - `derive(Numeric)`, `derive(Parse)`, and `derive(ParseRadix)` and manual `impl` of `Discriminant`/`CRepr` are rejected (`E0305_NON_DERIVABLE_TRAIT`).
  - Duplicate `impl` blocks, overlapping generic `impl` heads for the same nominal type constructor, and `derive(Trait)` + `impl Trait` on the same type are rejected (`E0204_DUPLICATE_DEFINITION`). Mixing per-trait (e.g., `derive(Eq, Hash, Show)` alongside `impl Ord`) is allowed.
  - `impl Ord for T` requires `Eq` (`E0303_UNSATISFIED_TRAIT_BOUND`).
  - Every custom `impl` method must be strictly pure (empty effect row; any `with(...)` or effectful call reports `E0201_EFFECT_MISMATCH`).
  - **Streaming `Hasher` (`std::hasher`, Prelude):** `Hasher` is a pure, fixed-size (`u64`) compiler-owned scalar type using FNV-1a offset basis and `gob_hash_combine` (bit-exact across WASI and native). `impl Hash for T` implements `fn hash_into(x: T, h: Hasher) -> Hasher` (supporting nested state threading like `Hash::hash_into(w.value, h.write_u32(w.tag))`); writing 1-arg `fn hash` inside `impl Hash` fails with `E0202_TYPE_MISMATCH` hinting `hash_into`. `Hash::hash(x) -> u64` remains available as the 1-arg shorthand `Hash::hash_into(x, hasher::new()).finish()`. `write_string` uses length-prefixed domain separation so `("ab", "c")` and `("a", "bc")` do not collide.
  - `Ord::cmp(a, b)` always returns `Ordering` (`Less`, `Equal`, `Greater`).
  - `Map[K, V]` / `Set[T]` route lookups and inserts through `Hash::hash_into` + `finish` (via `hasher::new()`).

### 3.2 Type-Directed Static Dispatch

Polymorphic prelude operations resolve statically in `gobln-typeck` from the concrete type of their primary argument (the receiver in `x.f(...)`) with zero runtime dictionary allocation:

- **Optional/fallible operations:** `get_or`, `get_or_else`, `and_then` dispatch statically between `Option[T]` and `Result[T, E]`.
- **Collection lengths:** `len`, `is_empty` dispatch directly to built-in length intrinsics for `Vec[T]`, `Slice[T]`, `String`, `Array[T, N]`, `Deque[T]`, `Map[K, V]`, `Set[T]`, `SortedMap[K, V]`, `Heap[T]`, `Arena[T]`, `NonEmpty[T]`, `BitSet`, and `Grid[T]`.
- **Formatting:** `to_string(x)` dispatches directly to the built-in or derived `Show` implementation of `x`.
- **Traversals and collectors:** `collect`, `each`, `eachb`, `fold`, `foldb`, `scan`, `scanb`, `map`, `filter`, `filter_map`, `flat_map`, `flatten`, `step_by`, `chain`, `zip`, `cartesian`, `zip_with_index`, `windows`, `chunks`, `take`, `take_while`, `drop`, `drop_while`, `skip_while`, `rev`, `sum`, `product`, `max`, `min`, `count`, `any`, `all`, `find`, `find_map`, `position`, and `nth` dispatch over built-in iterable sources (`Range`, `RangeInclusive`, `RangeFrom`, `Vec`, `Slice`, `Array`, `string::bytes`, `string::chars`, `Deque`, `Map`, `Set`, `SortedMap`, `Heap`, `Grid`, `grid::coords`, `grid::entries`, `NonEmpty`, `BitSet`) and materialize via `collect` into built-in target containers (`Vec[T]`, `Set[T]`, `Map[K, V]`, `Deque[T]`, `String`). `grid::coords(g)` and `grid::entries(g)` are opaque zero-allocation fused sources yielding `(x, y)` / `(x, y, T)` in row-major order (outer `y`, inner `x`; `entries` reads flat backing storage without per-cell bounds checks). `cartesian(xs, ys)` is an opaque zero-allocation fused source yielding `(a, b)` in lexicographic order (outer `xs`, inner `ys`; distinct from multiplicative `product`): `ys` must be bounded and cheaply restartable (`Range`, `RangeInclusive`, `Vec`, `Slice`, `Array`, or a `.collect()`ed `Vec`; inner `RangeFrom` and transformed inner pipelines report `E0208_INVALID_OPERATION`), an empty `ys` skips the outer loop immediately (so `cartesian(0.., 0..0)` terminates), and unbounded outer `RangeFrom` is allowed with short-circuiting/bounded consumers but rejected on full scans (`E0208_INVALID_OPERATION`). Note that `cartesian(0..w, 0..h)` walks column-major `(x, y)` (prefer `g.coords()` for row-major `Grid[T]` iteration); `range2d` is intentionally omitted because `cartesian` subsumes general 2D ranges. `windows` and `chunks` dispatch statically over `Vec[T]` and `Slice[T]` (returning `Vec[Slice[T]]`). Calling a type-directed prelude operation on an unsupported receiver reports `E0208_INVALID_OPERATION` (or `E0202_TYPE_MISMATCH`) with the candidate built-in types.
- **User & selectively imported function overloading (first-argument static dispatch):**
  - User-defined and selectively imported functions (e.g., `use math::vec3::{Vec3, scale, add}; use math::vec2::{Vec2, scale, add};`) may share a name in the same scope whenever their **first parameter types** have distinct type constructors/structures; overlapping first-parameter types are rejected with `E0204_DUPLICATE_DEFINITION`.
  - At call sites (`b.scale(s).add(a)` -> `add(scale(b, s), a)`): if 1 candidate is in scope, standard bidirectional inference applies; if 2+ candidates are in scope, the checker infers `arg0` first and selects the unique candidate matching `arg0`'s type (lowering directly to `IrInst::Call` with zero runtime overhead, or reporting `E0202_TYPE_MISMATCH` listing available overloads / suggesting `mod::fn(...)` or `Type::fn(...)` disambiguation).

### 3.3 Controlled First-Argument ADL (Argument-Dependent Lookup)

When resolving an unqualified call `f(arg0, ...)` or desugared dot call `arg0.f(...)`, `gobln-typeck` applies a four-rule **Controlled First-Argument ADL** algorithm that enables concise chains (`xs.dedup().sort_by_key(|x| x).reverse()`, `s.slice(1, 3).to_vec()`, `m.get(k)`, `use math::vec3::Vec3; v.scale(2.0).add(w)`) while preserving lexical predictability and zero-overhead static dispatch:

1. **Lexical Scope & Prelude Precedence (Staged Fallback):**
   - Search the current lexical scope first (local definitions, explicit `use` imports, and Prelude functions / type-directed prelude overloads).
   - Prelude fused operations (`map`, `filter`, `fold`, `each`, `len`, `is_empty`, `rev`, `get_or`, `get_or_else`, `and_then`, `to_string`, `collect`, etc.) continue to take precedence whenever `arg0`'s type matches the Prelude operation.
   - Only when **no** candidate in the lexical scope unifies with `arg0`'s inferred type does the checker fall back to Controlled First-Argument ADL.
2. **Single-Module Target Lookup (`arg0`'s Defining Module):**
   - Trigger ADL **only** when `arg0` has a concrete nominal type constructor:
     - Built-in and `std::collections::*` nominal types map to their defining stdlib module (`Vec[T]` -> `std::collections::vec` plus `Vec[String]` `join` -> `std::string`, `Slice[T]` -> `std::collections::slice`, `Map[K, V]` -> `std::collections::map`, `Set[T]` -> `std::collections::set`, `PriorityQueue[T]` -> `std::collections::priority_queue`, `BitSet` -> `std::collections::bitset`, `Arena[T]` -> `std::collections::arena`, `SortedMap[K, V]` -> `std::collections::sorted_map`, `Deque[T]` -> `std::collections::deque`, `Heap[T]` -> `std::collections::heap`, `Grid[T]` -> `std::collections::grid`, `NonEmpty[T]` -> `std::collections::nonempty`, `String` -> `std::string`, `BigInt` -> `std::bigint`, `Array[T, N]` -> `std::collections::array`, `Option[T]`/`Result[T, E]` -> `std::error`), matching only receiver operations whose first parameter is that type (never constructors such as `new`, `ones`, `repeat`, `with_capacity`, `from_i64`, `from_u64`, or `from_array`).
     - User-defined nominal `type` records and `enum` sum types map to their declaring module (e.g., `math::vec3` for `math::vec3::Vec3`), even when only the type was imported or received as a parameter.
   - Search **only** that single defining module's `pub fn` items named `f` whose first parameter unifies with `arg0`. Private `fn` helpers in `arg0`'s defining module are never exposed via ADL outside that module.
3. **Strict Non-Triggers:**
   - Do **not** trigger ADL when `arg0` is an uninstantiated type variable or an untyped empty list literal `[]` (use module-qualified `vec::push([], 1)` or an explicit type annotation `let xs: Vec[T] = [];`).
   - Do **not** trigger ADL on an unconstrained generic type parameter `T` (e.g., `fn helper[T](x: T)`); generic operations on `T` remain restricted to closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath`). (Concrete outer nominal containers like `xs: Vec[T]` still trigger ADL on `std::collections::vec` while enforcing any required closed trait bounds such as `T: Eq` for `dedup`.)
   - Never inspect arguments beyond `arg0` (`arg1`, `arg2`, ...) for ADL.
4. **Koka-Style Dot-Call Sugar & Record Field Precedence:**
   - `expr.ident(args)` (and `expr.ident[T](args)`) desugars to `ident(expr, args)` (and `ident[T](expr, args)`) and resolves through the exact same lexical scope + Controlled First-Argument ADL rules as unqualified calls.
   - Parenthesized qualified dot calls `expr.(mod::fn)(args)` (and `expr.(mod::fn)[T](args)`) desugar directly to `mod::fn(expr, args)` (and `mod::fn[T](expr, args)`).
   - Unparenthesized `expr.mod::fn(args)` is rejected with `E0109_FORBIDDEN_CONSTRUCT` (hint: `expr.(mod::fn)(args)` or `mod::fn(expr, args)`).
   - If `expr` has a nominal `type` record with a function-typed field named `ident`, the record field takes precedence over dot-call sugar (reporting `E0208_INVALID_OPERATION` until indirect field closure calls are supported).
5. **Diagnostics & Zero-Overhead Lowering:**
   - Multiple matching candidates report `E0202_TYPE_MISMATCH` suggesting explicit module/type qualification (`mod::f(...)` / `Type::f(...)`). Missing or private targets report `E0203_UNDEFINED_SYMBOL` (or `E0202_TYPE_MISMATCH` with candidate signatures when `pub fn f` exists with a different first parameter).
   - Resolved calls lower directly to the concrete `FnId` (`IrInst::Call`) or built-in fused/FBIP intrinsic with zero runtime overhead.

---

## 4. Algebraic Effects (`with(...)`) and Full-Stack Web

### 4.1 Effect Declarations, `handle`, `Failed[E]`, and FFI Isolation
```gobln
effect Logger {
  fn log(msg: String);
}

fn load_user(id: u64) -> User with(Database, Failed[DbError]) { ... }
```
- Pure functions omit `with(...)` completely; an empty `with()` is a syntax error (`E0110_EMPTY_EFFECT_CLAUSE`).
- Every effect required by a callee must be satisfied by the caller's `with(...)` clause or an enclosing `handle` (`E0210_UNHANDLED_EFFECT`).
- Standard effects include `Console`, `Fs`, `Io` (`effect Io = Console + Fs;`, with Prelude / `std::io` `print`, `println`, `eprint`, `eprintln` delegating to `Console` with effect `with(Console)` so they work in both `with(Console)` and `with(Io)` contexts and are intercepted by `Console` handlers), `Shell`, `Sys`, `Net`, `Clock`, `Rand`, `Database`, `Html`, `Failed[E]`, `State[S]`, `Async`, `Diverge`, and `Ffi`.
- **Effect composition (effect aliases):**
  - Top-level aliases (optionally `pub`) such as `pub effect Io = Console + Fs;` or `effect AppIo = Fs + Clock;` compose multiple effects with `+`.
  - The typechecker recursively flattens aliases into primitive effect sets, rejecting cycles and undefined effects, and checks subset inclusion (`E_callee` subset of `E_caller`). Aliases are erased before IR lowering so `with(Io)` and `with(Console, Fs)` interoperate seamlessly.
- **Entry point (`main`) and exit codes:**
  - `main` takes no parameters and returns unit (`fn main()` or `fn main() with(...)`); returning a non-unit type from `main` is `E0202_TYPE_MISMATCH`.
  - Normal completion exits with code `0`; unhandled `Failed[E]` prints the error to `stderr` and exits with code `1`; `Sys::exit(code: i32) -> ! with(Sys)` exits immediately with `code` identically across `--target wasi` and `--target native`.
- **`handle` continuations:** `handle expr { Effect::op(args) -> resume(val), ... }` restricts `resume` to single-shot / tail-resumptive use (or 0-shot abort for `Failed[E]`). Multi-shot `resume`, non-tail `resume`, or escaping `resume` triggers `E0211_INVALID_CONTINUATION`.
- **`Failed[E]`, postfix `?`, two-tier error convention, and `std::error`:**
  - **Two-tier error convention:** Pure parsers and domain validators return `Result[T, ParseError]` (promotable into `with(Failed[Error])` via `Result::map_err` + `Result::or_fail` / `?`), while OS/I/O operations raise `with(Failed[Error])` directly via `Failed::fail(err)` / `Failed::raise(err)` and are caught via `Failed::catch(|| { ... })` / `catch(|| { ... })`.
  - `Failed::fail(err)` / `Failed::raise(err)` has bottom return type `!` and lowers without exceptions or dynamic boxing to zero-cost `Result`-style early-return CFG edges in IR (so Perceus RC emits `RcDec` for all live heap locals in intermediate frames on unwind).
  - Postfix `?` (`expr?`, e.g., `path.(Fs::read_to_string)()?` or `Fs::read_to_string(path)?.(string::lines)()`) promotes `Result[T, E]` into `T with(Failed[E])` (equivalent to `Result::or_fail(expr)`); multiple distinct error types compose into `with(Failed[E1], Failed[E2])`. Applying `?` directly to `Option[T]` is rejected; use `Option::ok_or(opt, err)?`.
  - `std::error` (re-exported in Prelude) provides `enum ErrorKind derive(Eq, Show) { NotFound, PermissionDenied, AlreadyExists, InvalidInput, InvalidData, UnexpectedEof, TimedOut, Interrupted, Unsupported, Io, Other }`, `type Error = (kind: ErrorKind, message: String, cause: Option[String] = None) derive(Eq, Show);`, `Error::new(kind, message)`, `Error::other(message)`, `context("message", || { ... })` (lifting `Failed[E]` with `E: Show` into `Failed[Error]`), `Result::map_err[T, E, F](res, f)` (also via ADL `.map_err(f)`), `Result::or_fail(res)`, `Option::ok_or(opt, err)` (`Option[T]` -> `Result[T, E]`), `Failed::catch(|| { expr })` / `catch(|| { expr })` (`T with(Failed[E])` -> `Result[T, E]`), and fallback/chaining helpers:
    - `Option::get_or`, `Option::get_or_else`, `Option::and_then`, `Result::get_or`, `Result::get_or_else`, `Result::and_then`.
    - Unqualified prelude dispatch: `get_or(x, default)`, `get_or_else(x, fallback)`, and `and_then(x, f)` resolve statically by the first argument's type (`Option[T]` vs `Result[T, E]`) in both direct and dot calls (`opt.and_then(|v| ...).get_or(0)`, `res.get_or_else(|e| ...)`). `get_or_else` evaluates its fallback closure lazily only on `None` / `Err(e)`, `and_then` evaluates `f` lazily only on `Some(v)` / `Ok(v)`, and both propagate any effects performed inside the closure (`unwrap_or` / `unwrap_or_else` are removed).
- **FFI effect isolation (`extern "C"` / `derive(CRepr)`):**
  - Functions in `extern "C" { fn ...; }` implicitly require `with(Ffi)` and allow only C-compatible primitives or `derive(CRepr)` record types in signatures (`E0214_INVALID_FFI`).
- **Standard Prelude:** Symbols exported in `stdlib/prelude.gob` (plus built-in generic types `Option`, `Result`, `Step`, `Array` + lowercase namespace `array` from `std::collections::array`, `Vec` + lowercase namespace `vec` from `std::collections::vec`, `Slice` from `std::collections::slice`, `String` and `ParseError` from `std::string`, `RangeFrom`) are available without `use` in all `.gob` files, including closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath`), type-directed prelude operations (`get_or`, `get_or_else`, `and_then`, `to_string`, `len`, `is_empty`, traversals), `vec::*` / `array::*` / `slice::*` / `string::*` module operations (without flattening `new`/`push`/`get` into the top-level Prelude; `vec::update` and `vec::sort_by_key` propagate any algebraic effects declared on their callbacks; `vec::repeat`, `vec::permutations`, and `vec::combinations` accept unconstrained `[T]` via Perceus RC with no `Clone` bound), and `Console` / `Fs` / `FileType` / `IoError` / `Metadata` / `DirEntry` / `Io` (`effect Io = Console + Fs;`). Other `std::collections::*` types can be imported via `use std::collections::<name>...;` or referenced directly via full `std::collections::<name>::...` paths.
- **`use`-free `std::` Resolution (Option B):**
  - Pre-scans AST paths rooted at reserved `std::` (`std` cannot be shadowed: `E0204_DUPLICATE_DEFINITION`) across expressions, calls, `x.(std::...)()` parenthesized dot-calls, traversal callbacks (e.g., `.map(std::math::sqrt)`), `TypeExpr`, `EffectRef`, and `match` patterns (`std::iter::Ordering::Greater`). Matches the **longest valid module prefix** against `GOB_STDLIB_DIR` overrides first, then the embedded `STDLIB_MODULES` registry (never calling `find_local_module_file`, which stays strictly `use`-mandatory for local modules).
  - Loads matched modules lazily and privately under their canonical `std::...` path (sharing `parsed_cache` with explicit `use` imports): short module aliases, unqualified item names, and sibling symbols are **not** injected into user scope, and `Item::Test(_)` blocks are skipped so `gob test` runs only user tests. Module-owned `derive`/`impl` blocks (sole `impl` in `stdlib/` today: `impl Show for Path` in `stdlib/path.gob:20`, on a Prelude type) travel as part of the type's contract, and Controlled First-Argument ADL resolves via `type_defining_module`.
  - Preserves algebraic effect checks (e.g., `std::sys::args()` still requires `with(Sys)`), privacy checks (`std::math::_add_mod_u64` rejected), and post-IR DCE (identical `.wasm` size with or without `use`). All `std::` modules (`std::math`, `std::float`, `std::string`, `std::collections::*`, etc.) obey the same rule.
- **Direct-style async I/O, `std::shell`, `std::sys`, and `std::async`:**
  - There is no `.await` syntax; `Console`, `Fs`, `Clock`, `Shell`, and `Sys` are called in direct style.
  - `std::shell` provides `type CmdOutput = (code: Option[i32], stdout: String, stderr: String) derive(Eq, Show);`, `type CmdOptions = (cwd: Option[String], env: Vec[(String, String)], env_remove: Vec[String], stdin: Option[String]) derive(Eq, Show);`, helpers `default_options()` / `success(out)`, and operations `Shell::run(program: String, args: Vec[String]) -> Result[CmdOutput, IoError]` and `Shell::run_with(program: String, args: Vec[String], opts: CmdOptions) -> Result[CmdOutput, IoError]`. Both decode stdout/stderr with `String::from_utf8_lossy`, map spawn/wait errors to `Err(IoError)`, apply `env_remove` before `env`, ignore `BrokenPipe` when writing piped stdin, and represent signal termination as `code: None`.
  - `std::sys` provides the built-in `Sys` effect and host operations `Sys::args() -> Vec[String] with(Sys)`, `Sys::env(key: String) -> Option[String] with(Sys)`, `Sys::exit(code: i32) -> ! with(Sys)`, `Sys::cwd() -> String with(Sys, Failed[Error])`, `Sys::temp_dir() -> String with(Sys)`, plus pure compile-time target queries `Sys::os() -> String` and `Sys::arch() -> String` (no `with(Sys)` required).
  - `std::async` provides structured concurrency primitives (`Async::all`, `Async::race`, `Async::timeout`, `Async::offload`).

### 4.2 Macro-Free Full-Stack Web (Dioxus-Style)
- **HTML DSL (`std::html`):** Written in standard `.gob` using lambda DSLs, `with(Html)`, and typed `enum Attr` values (`Id`, `Class`, `Style`, `Href`, `Disabled`, `Data`, `OnClick`, `OnInput`) passed as non-escaping stack-allocated array literals `[...]` (`Array[Attr, N]`, zero heap allocation) rather than `.gobx`/JSX or macros:
  ```gobln
  use std::html::{Class, Data, Html, OnClick, div, h2, text};

  fn card(title: String) with(Html) {
    div([Class("card"), Data("id", "1"), OnClick(|| text("clicked"))], || {
      h2([], || text(title))
    })
  }
  ```
- **Target-transparent RPC:** Server functions are declared as `effect` interfaces and bound via `handle` per target (`--target wasi` / `--target native` for server execution; `--target web` for browser `fetch` RPC).

---

## 5. Totality (Termination) Checking and Design by Contract

- Unbounded loop constructs (`while`, `for`, `loop`, `break`, `continue`, `goto`) do not exist.
- Collection iteration uses bounded/short-circuiting traversals (`collect`, `each`, `fold`, `scan`, `eachb`, `foldb`, `scanb`, `unfold`, `take`, `take_while`, `drop`, `drop_while`, `skip_while`, `step_by`, `flat_map`, `flatten`, `chain`, `zip`, `zip_with_index`, `find`, `find_map`, `position`, `nth`, `any`, `all`, `windows`, `chunks`, `rev`, etc.).
- **Three-state boundedness lattice (`Bounded` / `Unbounded` / `MayTerminate`) for fused recipes (`FusedRecipe#<id>[T]`):**
  - `unfold[S, T](seed: S, step: fn(S) -> Option[(T, S)])` is a lazy `MayTerminate` fused source (no `unfold_forever`; accepted by both full-scan and short-circuiting consumers, sets `FnEffectFlags::MAY_DIVERGE` when consumed, and rejected by `rev` and inner `cartesian` with `E0208_INVALID_OPERATION`).
  - `scan` and `scanb` return lazy fused recipes (`scan` preserves upstream boundedness; `scanb` produces `MayTerminate`) using Rust `scan` emission order (emits `next_state` after each step, does not emit `init`, empty -> `[]`; `scanb` emits `last_state` on `Stop(last_state)` before terminating). Append `.collect()` to materialize into `Vec[State]`.
  - Short-circuiting consumers (`eachb`, `foldb`, `scanb`, `find`, `find_map`, `position`, `nth`, `any`, `all`) may consume `RangeFrom[T]` and `Unbounded` recipes directly and propagate any algebraic effects declared on their callbacks.
  - Full-traversal, reversing, or standalone materializing operations (`each`, `fold`, `collect`, `rev`, `sum`, `product`, `max`, `min`, `count`) reject unbounded `RangeFrom[T]` and `Unbounded` recipes (`E0208_INVALID_OPERATION`) unless bounded first via `take`, `take_while`, or `zip` with a bounded source. `rev` also rejects `MayTerminate` recipes (`E0208_INVALID_OPERATION`).
  - **Affine local-only recipe bindings:** `FusedRecipe#<id>[T]` is compile-time-only and non-first-class (no `Stream`/`Iterator` types exist). It may be bound once to an immutable local `let` variable and consumed at most once in the same scope; double consumption, branch-split consumption, aliasing (`let s2 = s;`), use inside lambdas/loops, returning, passing to regular `fn`s, storing in containers (`Vec`, `Option`, tuples, structs), merging across `if`/`match`, crossing a `handle` boundary (body or handler arm), or passing `unfold`/`scan`/`scanb`/bound recipes as the inner operand of `cartesian` are all rejected with `E0208_INVALID_OPERATION`.
  - **Eager vs delayed evaluation:** Binding `let s = ...` eagerly evaluates runtime operands (`source`, `seed`, `init`, `count`, `step`) left-to-right into immutable locals while keeping `unfold`/`scan`/`scanb`/adapter callbacks delayed until consumption; an unconsumed recipe skips all delayed callbacks (and pure unconsumed recipes remain `is_pure_total()`).
  - Pipeline transforms (`map`, `filter`, `filter_map`, `flat_map`, `flatten`, `step_by`, `chain`, `zip_with_index`, `drop`, `drop_while`, `skip_while`) preserve `RangeFrom[...]` / `Unbounded` whenever any input (or inner `flat_map` stream) is unbounded, while `take` produces `Bounded` (`take_while` turns `Unbounded` into `MayTerminate`).
  - `zip(xs, ys)` produces bounded output whenever **at least one** of `xs` or `ys` is bounded (so `zip(0.., xs)` and `zip(xs, 0..)` terminate when `xs` ends), and preserves `Unbounded` only when **both** inputs are `Unbounded`.
- **Recursion totality:** Recursive functions without `with(Diverge)` are allowed (`E0212_NON_STRUCTURAL_RECURSION` otherwise) only when termination is statically proven via:
  1. **Structural recursion:** Direct or mutual recursion on strict subterms destructured by `match` (verified across all call cycles).
  2. **Guarded integer decrease (direct self-recursion):** Under path-sensitive guard analysis (`if`/`else` with `==`, `!=`, `>`, `>=`, `<`, `<=`, `&&`, `||`, `!`, and shadowing), a single parameter `p_i` strictly decreases consistently across all self-recursive calls along a well-founded measure via:
     - Constant division `p_i / C` (`C >= 2`, guarded by `p_i != 0`),
     - Constant right shift `p_i >> K` (`1 <= K < bit_width`, guarded by `p_i != 0` for unsigned or `p_i > 0` for signed),
     - Constant subtraction `p_i - C` (`C >= 1`, guarded by `p_i >= C` for unsigned or `p_i > 0` for signed), or
     - Euclidean remainder `pure_expr % p_i` (guarded by `p_i != 0`, with terminating `pure_expr`).
- Iterative convergence uses `converge(init, max_steps, |s| ...)`, and long-lived loops use `event_loop(init, |s| ...)` with `with(Diverge)`.
- `requires <bool>` and `ensures <bool>` (where `result` refers to the return value in postconditions) allow only pure `bool` expressions (`E0213_INVALID_CONTRACT` otherwise) and lower to contract checks in IR.

---

## 6. Inline Child Modules, Scope Inheritance, and Collision Semantics

- An inline `mod name { ... }` inside canonical module `M` defines child module `M::name` (and recursively `M::outer::inner`).
- **Lexical inheritance & shadowing:** Name resolution inside `M::name` walks from the innermost inline module outward to `M` before checking global Prelude bindings. Inner `use` declarations, module aliases, functions, types, and constants shadow outer bindings locally and never leak into `M` or sibling modules.
- **No false intra-file cycles:** Parent and child items in the same file are flattened prior to Pass 1a, so mutual non-recursive calls between `M` and `M::name` type-check without import-cycle errors (structural recursion is still verified by totality checking).
- **Orphan rules & symbol isolation:** Types and enums declared in `M::name` record `M::name` as their defining module (`struct_defining_module` / `enum_defining_module`), so sibling inline modules may declare distinct types with the same short name (e.g., `mod a { type Item = ...; impl Show for Item ... }` and `mod b { type Item = ...; impl Show for Item ... }`), each with distinct `TypeId`, ADL target module, and mangled backend symbols (`app__a__new__m<id>`, `__impl_app__a__Show_Item_show__m<id>`). An inline `mod inner { fn main() -> i64 { ... } }` is mangled to `app__inner__main__m<id>` and is never selected as the program entrypoint.
- **Bidirectional collision enforcement:** Collisions between inline `mod name` and external `<stem>/<name>.gob`, duplicate inline `mod name` declarations in the same parent, or inline `mod name` colliding with an explicit `use` binding named `name` are hard errors (`E0204_DUPLICATE_DEFINITION`), enforced both when compiling `M` directly and when an external consumer imports `use M::name;`.

---

## 7. Non-Capturing Local `fn` Declarations

- Blocks may declare local `fn name(params...) -> Ret with(...) { body }` items (`Stmt::Fn`; no `pub`, no local `type`/`enum`/`impl`/`mod`/`use`).
- **Permanently non-capturing:** Local `fn` bodies cannot reference enclosing local `let` bindings or function parameters (including same-block `let` bindings declared before the `fn`); doing so emits `E0208_INVALID_OPERATION` naming the variable with a hint to pass it as an explicit parameter. Module items, `use` imports, Prelude functions, constants, and other visible local `fn`s remain accessible.
- **Hoisting & recursion:** All local `fn` signatures in the same block are hoisted before body checking, supporting forward calls, self-recursion, and mutual recursion. Local `fn`s are subject to the same totality checking as top-level functions (guarded integer decrease for direct self-recursion, structural recursion on `match` subterms, or explicit `with(Diverge)`).
- **Effects & generics:** Local `fn`s are pure unless they explicitly declare `with(...)` (no implicit inheritance from enclosing functions or `Failed` capture scopes). Generic type parameters on local `fn`s are currently rejected (`E0208_INVALID_OPERATION`), and enclosing outer `[T]` type parameters are disallowed inside local `fn` signatures and bodies.
- **Scoping, shadowing & lowering:** Local `fn`s are visible only within their declaring block (and nested blocks), shadow module-level/imported functions during direct calls (and dot calls `x.helper(...)`), cannot be used as first-class values (`E0208_INVALID_OPERATION`), emit `E0204_DUPLICATE_DEFINITION` on duplicate names in the same block, and are mangled to `<enclosing>__local_<name>__<id>`. They are excluded from module exports and `gob doc`, pruned by reachability DCE when unused, and automatically eligible for `inlineable_fns` when pure and contract-free.

---

## 8. Module Constants (`const`), Case-Independent Resolution, `match` Rule M2 & Shadowing Policy

- **Module constants (`const`):** Replace top-level `let` (removed with `E0109_FORBIDDEN_CONSTRUCT`). `const NAME: Type = expr;` requires an explicit `: Type` annotation, accepts any pure expression (including pure calls/constructors like `const A: Path = path::new("a");`, no `const fn` required), rejects effects (`E0201_EFFECT_MISMATCH`), rejects direct/indirect cycles (`E0208_INVALID_OPERATION`), supports forward references via topological DFS checking, forbids duplicate names (`E0204_DUPLICATE_DEFINITION`), and is only valid at module scope / inside `mod { ... }` (local `const` inside blocks is `E0109_FORBIDDEN_CONSTRUCT`). Identifier casing is a style convention only.
- **Case-independent parsing & symbol-table dispatch:** `let` / parameter / closure-parameter / `match` patterns disambiguate strictly by lookahead (`.` / `(` vs bare identifier), not casing, so `let A: Path = path::new("a");` and `A.join("b")` parse uniformly and resolve LHS via the symbol table (value binding `let`/`param`/`const` -> dot call or field access; module/type/trait/effect -> qualified access; chained `math::PI.floor()` works once `floor` is in scope).
- **`match` Rule M2 (guard-required mode):** `match_arm = pattern [ 'if' expr ] '->' expr`. Qualified variants and constructor calls match enum variants. Bare identifiers: (1) if an in-scope unit enum variant (e.g., `None`), match that variant; (2) if colliding with an in-scope `const`, type, trait, or effect, report `E0204_DUPLICATE_DEFINITION` (for `const`, hinting ``v if v == <NAME> -> ...``); (3) otherwise bind a variable regardless of case (allowing local-to-local rebinding). Guarded arms do not count as irrefutable for exhaustiveness.
- **Forbidden shadowing (`E0204_DUPLICATE_DEFINITION`):** `const`, local `let`, `fn` params, closure params, local `fn`, and `match` bindings may NOT shadow types (built-in or declared), traits, effects/effect aliases, `const` declarations, or in-scope enum variants. Local `let`-to-local-`let`/param rebinding (including uppercase names like `let A = 1; let A = A + 1;`) and disjoint sibling scopes remain allowed; lowercase module names remain shadowable by local values (value wins on LHS of `.`; use `expr.(mod::fn)(args)` to disambiguate).

---

## 9. Capturing Lambdas (Tier 1 Fast Path & Tier 2 Fat Closures)

- **Capture semantics:** Lambdas (`|...| ...`) may capture immutable enclosing local bindings and parameters (including transitive captures across nested lambdas) in deterministic first-appearance AST order. Module `const`s and global/local functions are referenced directly (not captured). Named `fn` items (top-level and local `fn`) remain strictly non-capturing (`E0208_INVALID_OPERATION`).
- **Tier 1 (non-escaping fast path):** Capturing lambdas stay unboxed unique nominal types `ClosureEnv#<id>[fn(...) -> ...]` backed by an internal environment struct (`__ClosureEnv_<id>`) and a static IR function taking `(env, user_params...) -> ret` when used at local direct-call sites, immediate calls, fused loop builtins/combinators, or specializable HOFs (depth `8`, count `64`). Specializable HOF calls and local `ClosureCall`s lower directly to `IrInst::Call` (zero `CallIndirect`), feeding Phase 1 inlining/const-fold and Phase 2 SROA (erasing env `StructNew` and updating `FnEffectFlags`).
- **Tier 2 (2-word fat closures on escape):** At erasure boundaries (returning from `fn`, storing in `Vec`/array/tuple/`Option`/`Result`/struct/enum, merging distinct capturing lambdas or capturing + non-capturing across `if`/`match`, assigning to a `fn(...)` slot, or passing to recursive/unspecializable/escaping HOFs), a capturing lambda boxes into a 2-word fat pointer `IrType::FnPtr`:
  - Core Wasm (`wasm32`): packed `i64` with `code: u32` (low 32 bits, `funcref` table slot; slot `0` permanently reserved) and `env_ptr: u32` (high 32 bits; `0` = non-capturing, zero heap allocation).
  - Native LLVM (64-bit): `{ ptr, ptr }` with `code` and `env_ptr` (`null` = non-capturing, zero heap allocation).
  - Indirect calls use the uniform ABI `(env_ptr, args...) -> ret` with zero branch on `env_ptr == 0`. Non-capturing functions erased to `Ty::Fn` get lazy, deduplicated thunks `(env_ptr, args...) -> ret` using regular `call`.
  - Pure `fn(...)` slots scope effect checking to the expected type's declared effect set (`E0201_EFFECT_MISMATCH`). `Option[fn(A) -> B]` remains a normal tagged enum (no niche packing).
- **Perceus RC & `env_drop` contract (`RcKind::ClosureEnv`, code `9`):** Closure environment structs reuse the existing `+4` (Wasm) / `+8` (native) header word to store a `drop_fn` table slot/pointer (`0`/`null` for primitive-only envs, adding 0 bytes to any heap header). On `rc` transition `1 -> 0`, `drop_fn(ptr)` drops all captured RC fields (including nested `FnPtr`s via `env_ptr` at `+4`/`+8`) strictly before freeing `ptr`. `env` (param `0`) of Tier 2 closure bodies remains `Ownership::Borrowed`, while user params `1..` are `Ownership::Owned` to match the uniform `CallIndirect` ABI. `FnPtr` `RcInc`/`RcDec` guard on `env_ptr != 0`. `Vec[FnPtr]` tags elements with `9` (Wasm `[vec + 20]`, native `16 | ((9 + 1) << 32)`) so CoW clones `RcInc` and drops `RcDec` every element's `env_ptr`.
- **FFI boundary:** `extern "C"` callbacks remain permanently non-capturing (`E0214_INVALID_FFI`).
