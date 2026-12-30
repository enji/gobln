//! Declarative registry of public compiler builtins and default Prelude bindings.
//!
//! The typing rules for these builtins live in the intrinsic dispatcher (`checker.rs` /
//! `traits.rs`). This module is the single compiler-side table that `stdlib/*.gob`
//! `builtin fn` stubs must stay synchronized with (see `spec/docgen.md`, Section 2):
//! `gob doc --check` and `cargo test` parse every stub and compare it against
//! [`BUILTIN_FNS`] (generic count and bounds, parameter types, return type, effects).

/// A public builtin function implemented by the compiler or runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinFnSpec {
    /// Canonical stdlib module path declaring the stub (e.g. `std.iter`).
    pub module: &'static str,
    /// Function name as written in user code.
    pub name: &'static str,
    /// Canonical Gobln signature, written exactly like the `builtin fn` stub without the
    /// leading `builtin` keyword and trailing `;` (e.g. `len[C](xs: C) -> usize`).
    pub signature: &'static str,
}

const fn spec(module: &'static str, name: &'static str, signature: &'static str) -> BuiltinFnSpec {
    BuiltinFnSpec {
        module,
        name,
        signature,
    }
}

/// Every public free-function builtin known to `gobln-typeck`.
///
/// Qualified intrinsics (`Vec.push`, `String.concat`, `Failed.raise`, `Async.all`, `Ffi.*`, ...)
/// and block-syntax forms (`context(...) { ... }`, `catch { ... }`) are not yet expressible as
/// `builtin fn` stubs and are tracked as a planned rollout in `spec/docgen.md`.
pub const BUILTIN_FNS: &[BuiltinFnSpec] = &[
    // Length & arithmetic helpers (type-directed static dispatch).
    spec("std::iter", "len", "len[C](xs: C) -> usize"),
    spec("std::iter", "is_empty", "is_empty[C](xs: C) -> bool"),
    spec(
        "std::iter",
        "saturating_sub",
        "saturating_sub[T: Numeric](a: T, b: T) -> T",
    ),
    // Fusible transformers (type-directed static dispatch over built-in iterables).
    spec(
        "std::iter",
        "map",
        "map[T, U, C](xs: C, f: fn(T) -> U) -> Vec[U]",
    ),
    spec(
        "std::iter",
        "filter",
        "filter[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]",
    ),
    spec(
        "std::iter",
        "filter_map",
        "filter_map[T, U, C](xs: C, f: fn(T) -> Option[U]) -> Vec[U]",
    ),
    spec(
        "std::iter",
        "flat_map",
        "flat_map[T, U, C, I](xs: C, f: fn(T) -> I) -> Vec[U]",
    ),
    spec("std::iter", "flatten", "flatten[T, C](xs: C) -> Vec[T]"),
    spec(
        "std::iter",
        "step_by",
        "step_by[T, C](xs: C, step: usize) -> Vec[T]",
    ),
    spec(
        "std::iter",
        "chain",
        "chain[T, C1, C2](xs: C1, ys: C2) -> Vec[T]",
    ),
    spec(
        "std::iter",
        "zip",
        "zip[T, U, C1, C2](xs: C1, ys: C2) -> Vec[(T, U)]",
    ),
    spec(
        "std::iter",
        "cartesian",
        "cartesian[T, U, C1, C2](xs: C1, ys: C2) -> Vec[(T, U)]",
    ),
    spec(
        "std::iter",
        "zip_with_index",
        "zip_with_index[T, C](xs: C) -> Vec[(T, usize)]",
    ),
    spec(
        "std::iter",
        "windows",
        "windows[T, C](xs: C, size: usize) -> Vec[Slice[T]]",
    ),
    spec(
        "std::iter",
        "chunks",
        "chunks[T, C](xs: C, size: usize) -> Vec[Slice[T]]",
    ),
    spec("std::iter", "take", "take[T, C](xs: C, n: usize) -> Vec[T]"),
    spec("std::iter", "drop", "drop[T, C](xs: C, n: usize) -> Vec[T]"),
    spec(
        "std::iter",
        "take_while",
        "take_while[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]",
    ),
    spec(
        "std::iter",
        "drop_while",
        "drop_while[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]",
    ),
    spec(
        "std::iter",
        "skip_while",
        "skip_while[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]",
    ),
    spec("std::iter", "rev", "rev[T, C](xs: C) -> Vec[T]"),
    // Bounded consumers (type-directed static dispatch over built-in iterables).
    spec("std::iter", "each", "each[T, C](xs: C, f: fn(T) -> ())"),
    spec(
        "std::iter",
        "eachb",
        "eachb[T, C](xs: C, f: fn(T) -> Step[()])",
    ),
    spec(
        "std::iter",
        "fold",
        "fold[T, A, C](xs: C, init: A, f: fn(A, T) -> A) -> A",
    ),
    spec(
        "std::iter",
        "foldb",
        "foldb[T, A, C](xs: C, init: A, f: fn(A, T) -> Step[A]) -> A",
    ),
    spec(
        "std::iter",
        "unfold",
        "unfold[S, T](seed: S, step: fn(S) -> Option[(T, S)]) -> Vec[T]",
    ),
    spec(
        "std::iter",
        "scan",
        "scan[T, S, C](xs: C, init: S, f: fn(S, T) -> S) -> Vec[S]",
    ),
    spec(
        "std::iter",
        "scanb",
        "scanb[T, S, C](xs: C, init: S, f: fn(S, T) -> Step[S]) -> Vec[S]",
    ),
    spec("std::iter", "collect", "collect[T, C](xs: C) -> Vec[T]"),
    spec("std::iter", "sum", "sum[T: Numeric, C](xs: C) -> T"),
    spec("std::iter", "product", "product[T: Numeric, C](xs: C) -> T"),
    spec("std::iter", "max", "max[T: Ord, C](xs: C) -> Option[T]"),
    spec("std::iter", "min", "min[T: Ord, C](xs: C) -> Option[T]"),
    spec("std::iter", "count", "count[T, C](xs: C) -> usize"),
    spec(
        "std::iter",
        "find",
        "find[T, C](xs: C, pred: fn(T) -> bool) -> Option[T]",
    ),
    spec(
        "std::iter",
        "find_map",
        "find_map[T, U, C](xs: C, f: fn(T) -> Option[U]) -> Option[U]",
    ),
    spec(
        "std::iter",
        "position",
        "position[T, C](xs: C, pred: fn(T) -> bool) -> Option[usize]",
    ),
    spec(
        "std::iter",
        "nth",
        "nth[T, C](xs: C, n: usize) -> Option[T]",
    ),
    spec(
        "std::iter",
        "any",
        "any[T, C](xs: C, pred: fn(T) -> bool) -> bool",
    ),
    spec(
        "std::iter",
        "all",
        "all[T, C](xs: C, pred: fn(T) -> bool) -> bool",
    ),
    // Bounded fixpoint & explicit divergence.
    spec(
        "std::iter",
        "converge",
        "converge[S](init: S, max_steps: i64, f: fn(S) -> Step[S]) -> Option[S]",
    ),
    spec(
        "std::iter",
        "event_loop",
        "event_loop[S](init: S, f: fn(S) -> Step[S]) -> S with(Diverge)",
    ),
    // Option / Result fallback & chaining (prelude type-directed static dispatch).
    spec(
        "std::error",
        "get_or",
        "get_or[C, T](x: C, default: T) -> T",
    ),
    spec(
        "std::error",
        "get_or_else",
        "get_or_else[C, F, T](x: C, fallback: F) -> T",
    ),
    spec(
        "std::error",
        "and_then",
        "and_then[C, F, R](x: C, f: F) -> R",
    ),
    spec(
        "std::error",
        "map_err",
        "map_err[T, E, F](res: Result[T, E], f: fn(E) -> F) -> Result[T, F]",
    ),
    spec(
        "std::error",
        "or_else",
        "or_else[C, F, R](x: C, fallback: F) -> R",
    ),
    spec(
        "std::error",
        "ok",
        "ok[T, E](res: Result[T, E]) -> Option[T]",
    ),
    spec(
        "std::error",
        "err",
        "err[T, E](res: Result[T, E]) -> Option[E]",
    ),
    spec(
        "std::error",
        "is_some",
        "is_some[T](opt: Option[T]) -> bool",
    ),
    spec(
        "std::error",
        "is_none",
        "is_none[T](opt: Option[T]) -> bool",
    ),
    spec(
        "std::error",
        "is_ok",
        "is_ok[T, E](res: Result[T, E]) -> bool",
    ),
    spec(
        "std::error",
        "is_err",
        "is_err[T, E](res: Result[T, E]) -> bool",
    ),
    // Formatting & string primitives (`to_string` in Prelude; other `std.string` builtins are
    // accessible via `String.<op>`, Controlled First-Argument ADL, or `use std.string.<op>`).
    spec(
        "std::string",
        "to_string",
        "to_string[T: Show](x: T) -> String",
    ),
    spec(
        "std::string",
        "parse",
        "parse[T: Parse](s: String) -> Result[T, ParseError]",
    ),
    spec(
        "std::string",
        "parse_radix",
        "parse_radix[T: ParseRadix](s: String, radix: u32) -> Result[T, ParseError]",
    ),
    spec(
        "std::string",
        "with_capacity",
        "with_capacity(cap: usize) -> String",
    ),
    spec(
        "std::string",
        "append",
        "append(s: String, other: String) -> String",
    ),
    spec(
        "std::string",
        "push_char",
        "push_char(s: String, c: char) -> String",
    ),
    spec(
        "std::string",
        "from_bytes",
        "from_bytes(bs: Vec[u8]) -> Result[String, ParseError]",
    ),
    spec(
        "std::string",
        "from_chars",
        "from_chars(cs: Vec[char]) -> String",
    ),
    spec("std::string", "bytes", "bytes(s: String) -> Vec[u8]"),
    spec("std::string", "chars", "chars(s: String) -> Vec[char]"),
    spec(
        "std::string",
        "contains",
        "contains(s: String, pat: String) -> bool",
    ),
    spec(
        "std::string",
        "starts_with",
        "starts_with(s: String, prefix: String) -> bool",
    ),
    spec(
        "std::string",
        "ends_with",
        "ends_with(s: String, suffix: String) -> bool",
    ),
    spec(
        "std::string",
        "replace",
        "replace(s: String, from: String, to: String) -> String",
    ),
    spec("std::string", "len", "len(s: String) -> usize"),
    spec(
        "std::string",
        "concat",
        "concat(a: String, b: String) -> String",
    ),
    spec("std::string", "eq", "eq(a: String, b: String) -> bool"),
    spec(
        "std::string",
        "split_once",
        "split_once(s: String, sep: String) -> Option[(String, String)]",
    ),
    spec(
        "std::string",
        "strip_prefix",
        "strip_prefix(s: String, prefix: String) -> Option[String]",
    ),
    spec(
        "std::string",
        "strip_suffix",
        "strip_suffix(s: String, suffix: String) -> Option[String]",
    ),
    // Module-qualified error constructors (`std.error`, not in Prelude).
    spec(
        "std::error",
        "new",
        "new(kind: ErrorKind, message: String) -> Error",
    ),
    spec("std::error", "other", "other(message: String) -> Error"),
    // Explicit IEEE 754 floating-point intrinsics (`std.float`, overloaded on `f32`/`f64`, not in Prelude).
    spec("std::float", "is_nan", "is_nan(x: f32) -> bool"),
    spec("std::float", "is_nan", "is_nan(x: f64) -> bool"),
    spec("std::float", "is_finite", "is_finite(x: f32) -> bool"),
    spec("std::float", "is_finite", "is_finite(x: f64) -> bool"),
    spec("std::float", "ieee_eq", "ieee_eq(a: f32, b: f32) -> bool"),
    spec("std::float", "ieee_eq", "ieee_eq(a: f64, b: f64) -> bool"),
    spec("std::float", "minimum", "minimum(a: f32, b: f32) -> f32"),
    spec("std::float", "minimum", "minimum(a: f64, b: f64) -> f64"),
    spec("std::float", "maximum", "maximum(a: f32, b: f32) -> f32"),
    spec("std::float", "maximum", "maximum(a: f64, b: f64) -> f64"),
    spec(
        "std::float",
        "clamp",
        "clamp(x: f32, lo: f32, hi: f32) -> f32",
    ),
    spec(
        "std::float",
        "clamp",
        "clamp(x: f64, lo: f64, hi: f64) -> f64",
    ),
    spec(
        "std::float",
        "format_fixed",
        "format_fixed(x: f32, digits: usize) -> String",
    ),
    spec(
        "std::float",
        "format_fixed",
        "format_fixed(x: f64, digits: usize) -> String",
    ),
    // Collection intrinsics (`std.collections.*`, module-qualified; not added as Prelude free functions).
    // `std.collections.vec`:
    spec("std::collections::vec", "new", "new[T]() -> Vec[T]"),
    spec(
        "std::collections::vec",
        "with_capacity",
        "with_capacity[T](cap: usize) -> Vec[T]",
    ),
    spec(
        "std::collections::vec",
        "repeat",
        "repeat[T](val: T, count: usize) -> Vec[T]",
    ),
    spec(
        "std::collections::vec",
        "from_array",
        "from_array[T, N](arr: Array[T, N]) -> Vec[T]",
    ),
    spec(
        "std::collections::vec",
        "len",
        "len[T](xs: Vec[T]) -> usize",
    ),
    spec(
        "std::collections::vec",
        "get",
        "get[T](xs: Vec[T], idx: usize) -> Option[T]",
    ),
    spec(
        "std::collections::vec",
        "push",
        "push[T](xs: Vec[T], elem: T) -> Vec[T]",
    ),
    spec(
        "std::collections::vec",
        "set",
        "set[T](xs: Vec[T], idx: usize, elem: T) -> Vec[T]",
    ),
    spec(
        "std::collections::vec",
        "pop",
        "pop[T](xs: Vec[T]) -> (Vec[T], Option[T])",
    ),
    spec(
        "std::collections::vec",
        "update",
        "update[T](xs: Vec[T], idx: usize, f: fn(T) -> T) -> Vec[T]",
    ),
    spec(
        "std::collections::vec",
        "swap",
        "swap[T](xs: Vec[T], i: usize, j: usize) -> Vec[T]",
    ),
    spec(
        "std::collections::vec",
        "append",
        "append[T](xs: Vec[T], ys: Vec[T]) -> Vec[T]",
    ),
    spec(
        "std::collections::vec",
        "reverse",
        "reverse[T](xs: Vec[T]) -> Vec[T]",
    ),
    spec(
        "std::collections::vec",
        "sort_by_key",
        "sort_by_key[T, K: Ord](xs: Vec[T], key: fn(T) -> K) -> Vec[T]",
    ),
    spec(
        "std::collections::vec",
        "dedup",
        "dedup[T: Eq](xs: Vec[T]) -> Vec[T]",
    ),
    spec(
        "std::collections::vec",
        "binary_search",
        "binary_search[T: Ord](xs: Vec[T], target: T) -> Result[usize, usize]",
    ),
    spec(
        "std::collections::vec",
        "permutations",
        "permutations[T](xs: Vec[T]) -> Vec[Vec[T]]",
    ),
    spec(
        "std::collections::vec",
        "combinations",
        "combinations[T](xs: Vec[T], k: usize) -> Vec[Vec[T]]",
    ),
    spec(
        "std::collections::vec",
        "next_permutation",
        "next_permutation[T: Ord](xs: Vec[T]) -> Option[Vec[T]]",
    ),
    spec(
        "std::collections::vec",
        "slice",
        "slice[T](xs: Vec[T], start: usize, end: usize) -> Slice[T]",
    ),
    // `std.collections.slice`:
    spec(
        "std::collections::slice",
        "len",
        "len[T](s: Slice[T]) -> usize",
    ),
    spec(
        "std::collections::slice",
        "is_empty",
        "is_empty[T](s: Slice[T]) -> bool",
    ),
    spec(
        "std::collections::slice",
        "get",
        "get[T](s: Slice[T], idx: usize) -> Option[T]",
    ),
    spec(
        "std::collections::slice",
        "slice",
        "slice[T](s: Slice[T], start: usize, end: usize) -> Slice[T]",
    ),
    spec(
        "std::collections::slice",
        "to_vec",
        "to_vec[T](s: Slice[T]) -> Vec[T]",
    ),
    // `std.collections.array`:
    spec(
        "std::collections::array",
        "len",
        "len[T, N](arr: Array[T, N]) -> usize",
    ),
    spec(
        "std::collections::array",
        "get",
        "get[T, N](arr: Array[T, N], idx: usize) -> T",
    ),
    spec(
        "std::collections::array",
        "set",
        "set[T, N](arr: Array[T, N], idx: usize, val: T) -> Array[T, N]",
    ),
    spec(
        "std::collections::array",
        "from_vec",
        "from_vec[T, N](xs: Vec[T]) -> Option[Array[T, N]]",
    ),
    // `std.collections.map`:
    spec(
        "std::collections::map",
        "new",
        "new[K: Eq + Hash, V]() -> Map[K, V]",
    ),
    spec(
        "std::collections::map",
        "len",
        "len[K, V](m: Map[K, V]) -> usize",
    ),
    spec(
        "std::collections::map",
        "insert",
        "insert[K: Eq + Hash, V](m: Map[K, V], k: K, v: V) -> Map[K, V]",
    ),
    spec(
        "std::collections::map",
        "get",
        "get[K, V](m: Map[K, V], k: K) -> Option[V]",
    ),
    spec(
        "std::collections::map",
        "contains",
        "contains[K, V](m: Map[K, V], k: K) -> bool",
    ),
    spec(
        "std::collections::map",
        "remove",
        "remove[K, V](m: Map[K, V], k: K) -> Map[K, V]",
    ),
    spec(
        "std::collections::map",
        "keys",
        "keys[K, V](m: Map[K, V]) -> Vec[K]",
    ),
    spec(
        "std::collections::map",
        "values",
        "values[K, V](m: Map[K, V]) -> Vec[V]",
    ),
    spec(
        "std::collections::map",
        "update",
        "update[K: Eq + Hash, V](m: Map[K, V], k: K, default: V, f: fn(V) -> V) -> Map[K, V]",
    ),
    // `std.collections.set`:
    spec(
        "std::collections::set",
        "new",
        "new[T: Eq + Hash]() -> Set[T]",
    ),
    spec("std::collections::set", "len", "len[T](s: Set[T]) -> usize"),
    spec(
        "std::collections::set",
        "insert",
        "insert[T: Eq + Hash](s: Set[T], x: T) -> Set[T]",
    ),
    spec(
        "std::collections::set",
        "contains",
        "contains[T](s: Set[T], x: T) -> bool",
    ),
    spec(
        "std::collections::set",
        "remove",
        "remove[T](s: Set[T], x: T) -> Set[T]",
    ),
    spec(
        "std::collections::set",
        "to_vec",
        "to_vec[T](s: Set[T]) -> Vec[T]",
    ),
    spec(
        "std::collections::set",
        "union",
        "union[T: Eq + Hash](a: Set[T], b: Set[T]) -> Set[T]",
    ),
    spec(
        "std::collections::set",
        "intersection",
        "intersection[T: Eq + Hash](a: Set[T], b: Set[T]) -> Set[T]",
    ),
    spec(
        "std::collections::set",
        "difference",
        "difference[T: Eq + Hash](a: Set[T], b: Set[T]) -> Set[T]",
    ),
    // `std.collections.sorted_map`:
    spec(
        "std::collections::sorted_map",
        "new",
        "new[K: Ord, V]() -> SortedMap[K, V]",
    ),
    spec(
        "std::collections::sorted_map",
        "len",
        "len[K, V](m: SortedMap[K, V]) -> usize",
    ),
    spec(
        "std::collections::sorted_map",
        "insert",
        "insert[K, V](m: SortedMap[K, V], k: K, v: V) -> SortedMap[K, V]",
    ),
    spec(
        "std::collections::sorted_map",
        "get",
        "get[K, V](m: SortedMap[K, V], k: K) -> Option[V]",
    ),
    spec(
        "std::collections::sorted_map",
        "min_key",
        "min_key[K, V](m: SortedMap[K, V]) -> Option[K]",
    ),
    spec(
        "std::collections::sorted_map",
        "keys",
        "keys[K, V](m: SortedMap[K, V]) -> Vec[K]",
    ),
    // `std.collections.deque`:
    spec("std::collections::deque", "new", "new[T]() -> Deque[T]"),
    spec(
        "std::collections::deque",
        "len",
        "len[T](dq: Deque[T]) -> usize",
    ),
    spec(
        "std::collections::deque",
        "push_back",
        "push_back[T](dq: Deque[T], val: T) -> Deque[T]",
    ),
    spec(
        "std::collections::deque",
        "push_front",
        "push_front[T](dq: Deque[T], val: T) -> Deque[T]",
    ),
    spec(
        "std::collections::deque",
        "pop_front",
        "pop_front[T](dq: Deque[T]) -> (Deque[T], Option[T])",
    ),
    spec(
        "std::collections::deque",
        "pop_back",
        "pop_back[T](dq: Deque[T]) -> (Deque[T], Option[T])",
    ),
    spec(
        "std::collections::deque",
        "get",
        "get[T](dq: Deque[T], idx: usize) -> Option[T]",
    ),
    // `std.collections.heap`:
    spec("std::collections::heap", "new", "new[T: Ord]() -> Heap[T]"),
    spec(
        "std::collections::heap",
        "len",
        "len[T](h: Heap[T]) -> usize",
    ),
    spec(
        "std::collections::heap",
        "push",
        "push[T](h: Heap[T], val: T) -> Heap[T]",
    ),
    spec(
        "std::collections::heap",
        "peek",
        "peek[T](h: Heap[T]) -> Option[T]",
    ),
    spec(
        "std::collections::heap",
        "pop",
        "pop[T](h: Heap[T]) -> (Heap[T], Option[T])",
    ),
    // `std.collections.grid`:
    spec(
        "std::collections::grid",
        "new",
        "new[T](width: usize, height: usize, fill: T) -> Grid[T]",
    ),
    spec(
        "std::collections::grid",
        "width",
        "width[T](g: Grid[T]) -> usize",
    ),
    spec(
        "std::collections::grid",
        "height",
        "height[T](g: Grid[T]) -> usize",
    ),
    spec(
        "std::collections::grid",
        "get",
        "get[T](g: Grid[T], x: usize, y: usize) -> Option[T]",
    ),
    spec(
        "std::collections::grid",
        "set",
        "set[T](g: Grid[T], x: usize, y: usize, val: T) -> Grid[T]",
    ),
    spec(
        "std::collections::grid",
        "coords",
        "coords[T](g: Grid[T]) -> Vec[(usize, usize)]",
    ),
    spec(
        "std::collections::grid",
        "entries",
        "entries[T](g: Grid[T]) -> Vec[(usize, usize, T)]",
    ),
    // `std.collections.arena`:
    spec("std::collections::arena", "new", "new[T]() -> Arena[T]"),
    spec(
        "std::collections::arena",
        "len",
        "len[T](a: Arena[T]) -> usize",
    ),
    spec(
        "std::collections::arena",
        "alloc",
        "alloc[T](a: Arena[T], val: T) -> (Arena[T], Id[T])",
    ),
    spec(
        "std::collections::arena",
        "get",
        "get[T](a: Arena[T], id: Id[T]) -> T",
    ),
    spec(
        "std::collections::arena",
        "set",
        "set[T](a: Arena[T], id: Id[T], val: T) -> Arena[T]",
    ),
    // `std.collections.nonempty`:
    spec(
        "std::collections::nonempty",
        "new",
        "new[T](head: T, tail: Vec[T]) -> NonEmpty[T]",
    ),
    spec(
        "std::collections::nonempty",
        "from_vec",
        "from_vec[T](xs: Vec[T]) -> Option[NonEmpty[T]]",
    ),
    spec(
        "std::collections::nonempty",
        "head",
        "head[T](ne: NonEmpty[T]) -> T",
    ),
    spec(
        "std::collections::nonempty",
        "len",
        "len[T](ne: NonEmpty[T]) -> usize",
    ),
    spec(
        "std::collections::nonempty",
        "push",
        "push[T](ne: NonEmpty[T], val: T) -> NonEmpty[T]",
    ),
    spec(
        "std::collections::nonempty",
        "get",
        "get[T](ne: NonEmpty[T], idx: usize) -> Option[T]",
    ),
    // HTML DSL element builders (imported via `use std.html.{...}`, not in Prelude).
    spec(
        "std::html",
        "div",
        "div[C](attrs: C, children: fn() -> () with(Html)) with(Html)",
    ),
    spec(
        "std::html",
        "h1",
        "h1[C](attrs: C, children: fn() -> () with(Html)) with(Html)",
    ),
    spec(
        "std::html",
        "h2",
        "h2[C](attrs: C, children: fn() -> () with(Html)) with(Html)",
    ),
    spec(
        "std::html",
        "p",
        "p[C](attrs: C, children: fn() -> () with(Html)) with(Html)",
    ),
    spec(
        "std::html",
        "span",
        "span[C](attrs: C, children: fn() -> () with(Html)) with(Html)",
    ),
    spec(
        "std::html",
        "button",
        "button[C](attrs: C, children: fn() -> () with(Html)) with(Html)",
    ),
    spec(
        "std::html",
        "a",
        "a[C](attrs: C, children: fn() -> () with(Html)) with(Html)",
    ),
    spec(
        "std::html",
        "ul",
        "ul[C](attrs: C, children: fn() -> () with(Html)) with(Html)",
    ),
    spec(
        "std::html",
        "li",
        "li[C](attrs: C, children: fn() -> () with(Html)) with(Html)",
    ),
    spec("std::html", "text", "text(content: String) with(Html)"),
    // Opt-in hardware bit intrinsics & IEEE 754 `f64` math primitives (`std.math`, not in Prelude).
    spec("std::math", "popcount", "popcount(x: u32) -> u32"),
    spec("std::math", "popcount", "popcount(x: u64) -> u32"),
    spec("std::math", "popcount", "popcount(x: usize) -> u32"),
    spec("std::math", "leading_zeros", "leading_zeros(x: u32) -> u32"),
    spec("std::math", "leading_zeros", "leading_zeros(x: u64) -> u32"),
    spec(
        "std::math",
        "leading_zeros",
        "leading_zeros(x: usize) -> u32",
    ),
    spec(
        "std::math",
        "trailing_zeros",
        "trailing_zeros(x: u32) -> u32",
    ),
    spec(
        "std::math",
        "trailing_zeros",
        "trailing_zeros(x: u64) -> u32",
    ),
    spec(
        "std::math",
        "trailing_zeros",
        "trailing_zeros(x: usize) -> u32",
    ),
    spec("std::math", "sqrt", "sqrt(x: f64) -> f64"),
    spec("std::math", "cbrt", "cbrt(x: f64) -> f64"),
    spec("std::math", "hypot", "hypot(x: f64, y: f64) -> f64"),
    spec("std::math", "floor", "floor(x: f64) -> f64"),
    spec("std::math", "ceil", "ceil(x: f64) -> f64"),
    spec("std::math", "round", "round(x: f64) -> f64"),
    spec("std::math", "abs", "abs(x: f64) -> f64"),
    spec("std::math", "ln", "ln(x: f64) -> f64"),
    spec("std::math", "log2", "log2(x: f64) -> f64"),
    spec("std::math", "log10", "log10(x: f64) -> f64"),
    spec("std::math", "exp", "exp(x: f64) -> f64"),
    spec("std::math", "sin", "sin(x: f64) -> f64"),
    spec("std::math", "cos", "cos(x: f64) -> f64"),
    spec("std::math", "tan", "tan(x: f64) -> f64"),
    spec("std::math", "atan2", "atan2(y: f64, x: f64) -> f64"),
    // Opt-in arbitrary-precision integer primitives (`bigint`, not in Prelude; runtime feature `"bigint"`).
    spec("bigint", "from_i64", "from_i64(n: i64) -> BigInt"),
    spec("bigint", "from_u64", "from_u64(n: u64) -> BigInt"),
    spec("bigint", "to_i64", "to_i64(n: BigInt) -> Option[i64]"),
    spec("bigint", "to_u64", "to_u64(n: BigInt) -> Option[u64]"),
    spec("bigint", "to_f64", "to_f64(n: BigInt) -> f64"),
    spec("bigint", "add", "add(a: BigInt, b: BigInt) -> BigInt"),
    spec("bigint", "sub", "sub(a: BigInt, b: BigInt) -> BigInt"),
    spec("bigint", "mul", "mul(a: BigInt, b: BigInt) -> BigInt"),
    spec("bigint", "div", "div(a: BigInt, b: BigInt) -> BigInt"),
    spec("bigint", "rem", "rem(a: BigInt, b: BigInt) -> BigInt"),
    spec("bigint", "neg", "neg(a: BigInt) -> BigInt"),
    spec("bigint", "abs", "abs(a: BigInt) -> BigInt"),
    spec("bigint", "pow", "pow(base: BigInt, exp: u32) -> BigInt"),
    spec("bigint", "gcd", "gcd(a: BigInt, b: BigInt) -> BigInt"),
    spec(
        "bigint",
        "mod_pow",
        "mod_pow(base: BigInt, exp: BigInt, modulus: BigInt) -> BigInt",
    ),
    spec("bigint", "bit_len", "bit_len(n: BigInt) -> u64"),
    spec("bigint", "signum", "signum(n: BigInt) -> i32"),
    spec("bigint", "is_zero", "is_zero(n: BigInt) -> bool"),
    // Opt-in linear-time UTF-8 regular expressions (`regex`, not in Prelude; runtime feature `"regex"`).
    spec(
        "regex",
        "compile",
        "compile(pattern: String) -> Result[Regex, RegexError]",
    ),
    spec("regex", "is_match", "is_match(re: Regex, text: String) -> bool"),
    spec("regex", "find", "find(re: Regex, text: String) -> Option[Match]"),
    spec(
        "regex",
        "find_all",
        "find_all(re: Regex, text: String) -> Vec[Match]",
    ),
    spec(
        "regex",
        "captures",
        "captures(re: Regex, text: String) -> Option[Vec[Option[String]]]",
    ),
    spec(
        "regex",
        "captures_all",
        "captures_all(re: Regex, text: String) -> Vec[Vec[Option[String]]]",
    ),
    spec(
        "regex",
        "replace",
        "replace(re: Regex, text: String, rep: String) -> String",
    ),
    spec(
        "regex",
        "replace_all",
        "replace_all(re: Regex, text: String, rep: String) -> String",
    ),
    spec(
        "regex",
        "split",
        "split(re: Regex, text: String) -> Vec[String]",
    ),
    spec("regex", "escape", "escape(text: String) -> String"),
    // Opt-in parameterized-query-only SQLite client (`sqlite`, not in Prelude; runtime feature `"sqlite"`).
    spec(
        "sqlite",
        "open_in_memory",
        "open_in_memory() -> Result[SqliteDb, String]",
    ),
    spec("sqlite", "open", "open(path: String) -> Result[SqliteDb, String]"),
    spec(
        "sqlite",
        "open_cached",
        "open_cached(path: String) -> Result[SqliteDb, String]",
    ),
    spec(
        "sqlite",
        "execute",
        "execute(db: SqliteDb, sql: String, params: Vec[String]) -> Result[i64, String]",
    ),
    spec(
        "sqlite",
        "query",
        "query(db: SqliteDb, sql: String, params: Vec[String]) -> Result[Vec[Vec[String]], String]",
    ),
    spec("sqlite", "begin", "begin(db: SqliteDb) -> Result[(), String]"),
    spec("sqlite", "commit", "commit(db: SqliteDb) -> Result[(), String]"),
    spec(
        "sqlite",
        "rollback",
        "rollback(db: SqliteDb) -> Result[(), String]",
    ),
    spec("sqlite", "close", "close(db: SqliteDb)"),
    // Opt-in parameterized-query-only PostgreSQL client (`postgres`, not in Prelude; runtime feature `"postgres"`).
    spec(
        "postgres",
        "connect",
        "connect(dsn: String) -> Result[PgClient, String]",
    ),
    spec(
        "postgres",
        "connect_cached",
        "connect_cached(dsn: String) -> Result[PgClient, String]",
    ),
    spec(
        "postgres",
        "execute",
        "execute(db: PgClient, sql: String, params: Vec[String]) -> Result[i64, String]",
    ),
    spec(
        "postgres",
        "query",
        "query(db: PgClient, sql: String, params: Vec[String]) -> Result[Vec[Vec[String]], String]",
    ),
    spec("postgres", "begin", "begin(db: PgClient) -> Result[(), String]"),
    spec(
        "postgres",
        "commit",
        "commit(db: PgClient) -> Result[(), String]",
    ),
    spec(
        "postgres",
        "rollback",
        "rollback(db: PgClient) -> Result[(), String]",
    ),
    spec("postgres", "close", "close(db: PgClient)"),
    // Opt-in native hob UI backend (`hob`, not in Prelude; runtime feature `"hob"`).
    spec(
        "hob",
        "_backend_create",
        "_backend_create(cfg: Vec[u8]) -> Result[HobHandle, String]",
    ),
    spec("hob", "_backend_destroy", "_backend_destroy(h: HobHandle)"),
    spec(
        "hob",
        "_backend_poll_event",
        "_backend_poll_event(h: HobHandle, timeout_ms: i64) -> Result[Vec[u8], String]",
    ),
    spec(
        "hob",
        "_backend_submit_frame",
        "_backend_submit_frame(h: HobHandle, frame: Vec[u8]) -> Result[(), String]",
    ),
    spec(
        "hob",
        "_backend_measure_text",
        "_backend_measure_text(h: HobHandle, text: String, font_size: f64) -> Result[Vec[u8], String]",
    ),
    spec(
        "hob",
        "_backend_wake",
        "_backend_wake(h: HobHandle) -> Result[(), String]",
    ),
    // Streaming Hasher (`std.hasher`).
    spec("std::hasher", "new", "new() -> Hasher"),
    spec(
        "std::hasher",
        "new_seeded",
        "new_seeded(seed: u64) -> Hasher",
    ),
    spec(
        "std::hasher",
        "write_bool",
        "write_bool(h: Hasher, v: bool) -> Hasher",
    ),
    spec(
        "std::hasher",
        "write_char",
        "write_char(h: Hasher, v: char) -> Hasher",
    ),
    spec(
        "std::hasher",
        "write_i32",
        "write_i32(h: Hasher, v: i32) -> Hasher",
    ),
    spec(
        "std::hasher",
        "write_i64",
        "write_i64(h: Hasher, v: i64) -> Hasher",
    ),
    spec(
        "std::hasher",
        "write_u8",
        "write_u8(h: Hasher, v: u8) -> Hasher",
    ),
    spec(
        "std::hasher",
        "write_u16",
        "write_u16(h: Hasher, v: u16) -> Hasher",
    ),
    spec(
        "std::hasher",
        "write_u32",
        "write_u32(h: Hasher, v: u32) -> Hasher",
    ),
    spec(
        "std::hasher",
        "write_u64",
        "write_u64(h: Hasher, v: u64) -> Hasher",
    ),
    spec(
        "std::hasher",
        "write_usize",
        "write_usize(h: Hasher, v: usize) -> Hasher",
    ),
    spec(
        "std::hasher",
        "write_f32",
        "write_f32(h: Hasher, v: f32) -> Hasher",
    ),
    spec(
        "std::hasher",
        "write_f64",
        "write_f64(h: Hasher, v: f64) -> Hasher",
    ),
    spec(
        "std::hasher",
        "write_string",
        "write_string(h: Hasher, s: String) -> Hasher",
    ),
    spec("std::hasher", "finish", "finish(h: Hasher) -> u64"),
    // Test assertions.
    spec("std::testing", "assert", "assert(cond: bool)"),
    spec(
        "std::testing",
        "assert_eq",
        "assert_eq[T: Eq + Show](actual: T, expected: T)",
    ),
];

/// Category of a default Prelude binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreludeKind {
    /// Free function (`fn` or `builtin fn`).
    Fn,
    /// Nominal `type` / `enum`.
    Type,
    /// `effect` or effect alias.
    Effect,
}

/// A symbol the compiler brings into scope for every module without a `use` declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreludeSymbol {
    pub module: &'static str,
    pub name: &'static str,
    pub kind: PreludeKind,
}

const fn prelude(module: &'static str, name: &'static str, kind: PreludeKind) -> PreludeSymbol {
    PreludeSymbol { module, name, kind }
}

/// Default Prelude bindings declared under `stdlib/` (mirrors `TypeChecker::resolve_imports`
/// plus the always-available builtins in [`BUILTIN_FNS`]). Compiler-intrinsic types with no
/// stdlib declaration (`Option`, `Result`, `Vec`, `String`, ...) are not listed here.
///
/// `stdlib/prelude.gob` must list exactly these symbols.
pub const PRELUDE_SYMBOLS: &[PreludeSymbol] = &[
    prelude("std::error", "Error", PreludeKind::Type),
    prelude("std::error", "ErrorKind", PreludeKind::Type),
    prelude("std::path", "Path", PreludeKind::Type),
    prelude("std::io", "print", PreludeKind::Fn),
    prelude("std::io", "println", PreludeKind::Fn),
    prelude("std::io", "eprint", PreludeKind::Fn),
    prelude("std::io", "eprintln", PreludeKind::Fn),
    prelude("std::io", "Console", PreludeKind::Effect),
    prelude("std::io", "Fs", PreludeKind::Effect),
    prelude("std::io", "Io", PreludeKind::Effect),
    prelude("std::iter", "Ordering", PreludeKind::Type),
    prelude("std::string", "ParseError", PreludeKind::Type),
    prelude("std::shell", "Shell", PreludeKind::Effect),
    prelude("std::async", "Async", PreludeKind::Effect),
];

/// Returns every Prelude symbol: [`PRELUDE_SYMBOLS`] plus all prelude [`BUILTIN_FNS`]
/// (free builtins outside opt-in modules like `std.html`), sorted by `(module, name)`.
pub fn prelude_symbols() -> Vec<PreludeSymbol> {
    let mut all: Vec<PreludeSymbol> = PRELUDE_SYMBOLS.to_vec();
    all.extend(
        BUILTIN_FNS
            .iter()
            .filter(|b| {
                b.module != "std::html"
                    && b.module != "std::math"
                    && b.module != "bigint"
                    && b.module != "regex"
                    && b.module != "sqlite"
                    && b.module != "postgres"
                    && b.module != "hob"
                    && b.module != "std::hasher"
                    && b.module != "std::float"
                    && !b.module.starts_with("std::collections::")
                    && !(b.module == "std::string" && b.name != "to_string")
                    && !(b.module == "std::error" && matches!(b.name, "new" | "other"))
            })
            .map(|b| prelude(b.module, b.name, PreludeKind::Fn)),
    );
    all.sort_by(|a, b| (a.module, a.name).cmp(&(b.module, b.name)));
    all
}

/// Looks up a registered builtin by name.
pub fn find_builtin_fn(name: &str) -> Option<&'static BuiltinFnSpec> {
    BUILTIN_FNS.iter().find(|b| b.name == name)
}

#[cfg(test)]
mod tests {
    use gobln_syntax::diagnostic::E0203_UNDEFINED_SYMBOL;
    use gobln_syntax::parse_source;

    use super::*;
    use crate::check_program;

    fn undefined_symbol_diags(src: &str) -> Vec<String> {
        let ast = parse_source("probe.gob", src)
            .unwrap_or_else(|e| panic!("probe must parse: {src}\n{e:?}"));
        match check_program("probe.gob", src, &ast) {
            Ok(_) => Vec::new(),
            Err(diags) => diags
                .into_iter()
                .filter(|d| d.error_code == E0203_UNDEFINED_SYMBOL)
                .map(|d| d.message)
                .collect(),
        }
    }

    #[test]
    fn registry_names_are_unique_and_signatures_start_with_name() {
        let mut seen = std::collections::HashSet::new();
        for b in BUILTIN_FNS {
            assert!(
                seen.insert((b.module, b.name, b.signature)),
                "duplicate builtin `{}::{}` (`{}`) in BUILTIN_FNS",
                b.module,
                b.name,
                b.signature
            );
            assert!(
                b.signature.starts_with(b.name)
                    && matches!(
                        b.signature.as_bytes().get(b.name.len()),
                        Some(b'[') | Some(b'(')
                    ),
                "signature of `{}` must start with its name: `{}`",
                b.name,
                b.signature
            );
        }
    }

    #[test]
    fn every_registered_builtin_is_dispatched_by_the_checker() {
        // A zero-argument call to a dispatched builtin yields an arity/type error, never E0203.
        for b in BUILTIN_FNS {
            let src = if b.module == "std::html" {
                format!(
                    "use std::html::{{Html, {}}};\nfn probe() with(Diverge, Html) {{\n  let _x = {}();\n}}\n",
                    b.name, b.name
                )
            } else if b.module == "std::math" {
                format!(
                    "use std::math::{};\nfn probe() {{\n  let _x = {}();\n}}\n",
                    b.name, b.name
                )
            } else if b.module == "bigint" {
                format!(
                    "use bigint::{{BigInt, {}}};\nfn probe() {{\n  let _x = {}();\n}}\n",
                    b.name, b.name
                )
            } else if b.module == "regex" {
                format!(
                    "use regex::{{Regex, {}}};\nfn probe() {{\n  let _x = {}();\n}}\n",
                    b.name, b.name
                )
            } else if b.module == "sqlite" {
                format!(
                    "use sqlite::{{SqliteDb, {}}};\nfn probe() {{\n  let _x = {}();\n}}\n",
                    b.name, b.name
                )
            } else if b.module == "postgres" {
                format!(
                    "use postgres::{{PgClient, {}}};\nfn probe() {{\n  let _x = {}();\n}}\n",
                    b.name, b.name
                )
            } else if b.module == "hob" {
                format!(
                    "use hob::{{HobHandle, {}}};\nfn probe() {{\n  let _x = {}();\n}}\n",
                    b.name, b.name
                )
            } else if b.module == "std::hasher" {
                format!("fn probe() {{\n  let _x = hasher::{}();\n}}\n", b.name)
            } else if b.module == "std::float" {
                format!(
                    "use std::float;\nfn probe() {{\n  let _x = float::{}();\n}}\n",
                    b.name
                )
            } else if b.module == "std::error" && matches!(b.name, "new" | "other") {
                format!(
                    "use std::error;\nfn probe() {{\n  let _x = error::{}();\n}}\n",
                    b.name
                )
            } else if b.module == "std::string" && b.name != "to_string" {
                if matches!(b.name, "len" | "concat" | "eq") {
                    format!(
                        "use std::string;\nfn probe() {{\n  let _x = string::{}();\n}}\n",
                        b.name
                    )
                } else {
                    format!(
                        "use std::string::{};\nfn probe() {{\n  let _x = {}();\n}}\n",
                        b.name, b.name
                    )
                }
            } else if let Some(sub) = b.module.strip_prefix("std::collections::") {
                format!(
                    "use {};\nfn probe() {{\n  let _x = {sub}::{}();\n}}\n",
                    b.module, b.name
                )
            } else {
                format!(
                    "fn probe() with(Diverge) {{\n  let _x = {}();\n}}\n",
                    b.name
                )
            };
            let undefined: Vec<_> = undefined_symbol_diags(&src)
                .into_iter()
                .filter(|m| m.contains(&format!("`{}`", b.name)))
                .collect();
            assert!(
                undefined.is_empty(),
                "builtin `{}` is registered in BUILTIN_FNS but not dispatched by gobln-typeck: {undefined:?}",
                b.name
            );
        }
    }

    #[test]
    fn every_prelude_symbol_resolves_without_use() {
        for sym in PRELUDE_SYMBOLS {
            let src = match sym.kind {
                PreludeKind::Type => format!("fn probe(_x: {}) {{\n  ()\n}}\n", sym.name),
                PreludeKind::Effect => format!("fn probe() with({}) {{\n  ()\n}}\n", sym.name),
                PreludeKind::Fn => format!(
                    "fn probe(s: String) with(Console) {{\n  {}(s);\n}}\n",
                    sym.name
                ),
            };
            let undefined = undefined_symbol_diags(&src);
            assert!(
                undefined.is_empty(),
                "prelude symbol `{}::{}` does not resolve without `use`: {undefined:?}",
                sym.module,
                sym.name
            );
        }
    }
}
