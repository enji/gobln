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
  BuiltinFnSpec { module, name, signature }
}

/// Every public free-function builtin known to `gobln-typeck`.
///
/// Qualified intrinsics (`Vec.push`, `String.concat`, `Failed.raise`, `Async.all`, `Ffi.*`, ...)
/// and block-syntax forms (`context(...) { ... }`, `catch { ... }`) are not yet expressible as
/// `builtin fn` stubs and are tracked as a planned rollout in `spec/docgen.md`.
pub const BUILTIN_FNS: &[BuiltinFnSpec] = &[
  // Length & arithmetic helpers (type-directed static dispatch).
  spec("std.iter", "len", "len[C](xs: C) -> usize"),
  spec("std.iter", "is_empty", "is_empty[C](xs: C) -> bool"),
  spec("std.iter", "saturating_sub", "saturating_sub[T: Numeric](a: T, b: T) -> T"),
  // Fusible transformers (type-directed static dispatch over built-in iterables).
  spec("std.iter", "map", "map[T, U, C](xs: C, f: fn(T) -> U) -> Vec[U]"),
  spec("std.iter", "filter", "filter[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]"),
  spec(
    "std.iter",
    "filter_map",
    "filter_map[T, U, C](xs: C, f: fn(T) -> Option[U]) -> Vec[U]",
  ),
  spec("std.iter", "flat_map", "flat_map[T, U, C, I](xs: C, f: fn(T) -> I) -> Vec[U]"),
  spec("std.iter", "flatten", "flatten[T, C](xs: C) -> Vec[T]"),
  spec("std.iter", "step_by", "step_by[T, C](xs: C, step: usize) -> Vec[T]"),
  spec("std.iter", "chain", "chain[T, C1, C2](xs: C1, ys: C2) -> Vec[T]"),
  spec("std.iter", "zip", "zip[T, U, C1, C2](xs: C1, ys: C2) -> Vec[(T, U)]"),
  spec("std.iter", "cartesian", "cartesian[T, U, C1, C2](xs: C1, ys: C2) -> Vec[(T, U)]"),
  spec("std.iter", "zip_with_index", "zip_with_index[T, C](xs: C) -> Vec[(T, usize)]"),
  spec("std.iter", "windows", "windows[T, C](xs: C, size: usize) -> Vec[Slice[T]]"),
  spec("std.iter", "chunks", "chunks[T, C](xs: C, size: usize) -> Vec[Slice[T]]"),
  spec("std.iter", "take", "take[T, C](xs: C, n: usize) -> Vec[T]"),
  spec("std.iter", "drop", "drop[T, C](xs: C, n: usize) -> Vec[T]"),
  spec("std.iter", "take_while", "take_while[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]"),
  spec("std.iter", "drop_while", "drop_while[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]"),
  spec("std.iter", "skip_while", "skip_while[T, C](xs: C, pred: fn(T) -> bool) -> Vec[T]"),
  spec("std.iter", "rev", "rev[T, C](xs: C) -> Vec[T]"),
  // Bounded consumers (type-directed static dispatch over built-in iterables).
  spec("std.iter", "each", "each[T, C](xs: C, f: fn(T) -> ())"),
  spec("std.iter", "eachb", "eachb[T, C](xs: C, f: fn(T) -> Step[()])"),
  spec("std.iter", "fold", "fold[T, A, C](xs: C, init: A, f: fn(A, T) -> A) -> A"),
  spec("std.iter", "foldb", "foldb[T, A, C](xs: C, init: A, f: fn(A, T) -> Step[A]) -> A"),
  spec("std.iter", "unfold", "unfold[S, T](seed: S, step: fn(S) -> Option[(T, S)]) -> Vec[T]"),
  spec("std.iter", "scan", "scan[T, S, C](xs: C, init: S, f: fn(S, T) -> S) -> Vec[S]"),
  spec(
    "std.iter",
    "scanb",
    "scanb[T, S, C](xs: C, init: S, f: fn(S, T) -> Step[S]) -> Vec[S]",
  ),
  spec("std.iter", "collect", "collect[T, C](xs: C) -> Vec[T]"),
  spec("std.iter", "sum", "sum[T: Numeric, C](xs: C) -> T"),
  spec("std.iter", "product", "product[T: Numeric, C](xs: C) -> T"),
  spec("std.iter", "max", "max[T: Ord, C](xs: C) -> Option[T]"),
  spec("std.iter", "min", "min[T: Ord, C](xs: C) -> Option[T]"),
  spec("std.iter", "count", "count[T, C](xs: C) -> usize"),
  spec("std.iter", "find", "find[T, C](xs: C, pred: fn(T) -> bool) -> Option[T]"),
  spec(
    "std.iter",
    "find_map",
    "find_map[T, U, C](xs: C, f: fn(T) -> Option[U]) -> Option[U]",
  ),
  spec("std.iter", "position", "position[T, C](xs: C, pred: fn(T) -> bool) -> Option[usize]"),
  spec("std.iter", "nth", "nth[T, C](xs: C, n: usize) -> Option[T]"),
  spec("std.iter", "any", "any[T, C](xs: C, pred: fn(T) -> bool) -> bool"),
  spec("std.iter", "all", "all[T, C](xs: C, pred: fn(T) -> bool) -> bool"),
  // Bounded fixpoint & explicit divergence.
  spec("std.iter", "converge", "converge[S](init: S, max_steps: i64, f: fn(S) -> Step[S]) -> Option[S]"),
  spec("std.iter", "event_loop", "event_loop[S](init: S, f: fn(S) -> Step[S]) -> S with(Diverge)"),
  // Option / Result fallback & chaining (prelude type-directed static dispatch).
  spec("std.error", "get_or", "get_or[C, T](x: C, default: T) -> T"),
  spec("std.error", "get_or_else", "get_or_else[C, F, T](x: C, fallback: F) -> T"),
  spec("std.error", "and_then", "and_then[C, F, R](x: C, f: F) -> R"),
  // Formatting & string primitives (`to_string` in Prelude; other `std.string` builtins are
  // accessible via `String.<op>`, Controlled First-Argument ADL, or `use std.string.<op>`).
  spec("std.string", "to_string", "to_string[T: Show](x: T) -> String"),
  spec("std.string", "parse", "parse[T: Parse](s: String) -> Result[T, ParseError]"),
  spec("std.string", "parse_radix", "parse_radix[T: ParseRadix](s: String, radix: u32) -> Result[T, ParseError]"),
  spec("std.string", "with_capacity", "with_capacity(cap: usize) -> String"),
  spec("std.string", "append", "append(s: String, other: String) -> String"),
  spec("std.string", "push_char", "push_char(s: String, c: char) -> String"),
  spec("std.string", "from_bytes", "from_bytes(bs: Vec[u8]) -> Result[String, ParseError]"),
  spec("std.string", "from_chars", "from_chars(cs: Vec[char]) -> String"),
  spec("std.string", "bytes", "bytes(s: String) -> Vec[u8]"),
  spec("std.string", "chars", "chars(s: String) -> Vec[char]"),
  spec("std.string", "contains", "contains(s: String, pat: String) -> bool"),
  spec("std.string", "starts_with", "starts_with(s: String, prefix: String) -> bool"),
  spec("std.string", "ends_with", "ends_with(s: String, suffix: String) -> bool"),
  spec("std.string", "replace", "replace(s: String, from: String, to: String) -> String"),
  spec(
    "std.string",
    "split_once",
    "split_once(s: String, sep: String) -> Option[(String, String)]",
  ),
  spec("std.string", "strip_prefix", "strip_prefix(s: String, prefix: String) -> Option[String]"),
  spec("std.string", "strip_suffix", "strip_suffix(s: String, suffix: String) -> Option[String]"),
  // HTML DSL element builders (imported via `use std.html.{...}`, not in Prelude).
  spec("std.html", "div", "div[C](attrs: C, children: fn() -> () with(Html)) with(Html)"),
  spec("std.html", "h1", "h1[C](attrs: C, children: fn() -> () with(Html)) with(Html)"),
  spec("std.html", "h2", "h2[C](attrs: C, children: fn() -> () with(Html)) with(Html)"),
  spec("std.html", "p", "p[C](attrs: C, children: fn() -> () with(Html)) with(Html)"),
  spec("std.html", "span", "span[C](attrs: C, children: fn() -> () with(Html)) with(Html)"),
  spec("std.html", "button", "button[C](attrs: C, children: fn() -> () with(Html)) with(Html)"),
  spec("std.html", "a", "a[C](attrs: C, children: fn() -> () with(Html)) with(Html)"),
  spec("std.html", "ul", "ul[C](attrs: C, children: fn() -> () with(Html)) with(Html)"),
  spec("std.html", "li", "li[C](attrs: C, children: fn() -> () with(Html)) with(Html)"),
  spec("std.html", "text", "text(content: String) with(Html)"),
  // Opt-in hardware bit intrinsics & IEEE 754 `f64` math primitives (`std.math`, not in Prelude).
  spec("std.math", "popcount", "popcount(x: u32) -> u32"),
  spec("std.math", "popcount", "popcount(x: u64) -> u32"),
  spec("std.math", "popcount", "popcount(x: usize) -> u32"),
  spec("std.math", "leading_zeros", "leading_zeros(x: u32) -> u32"),
  spec("std.math", "leading_zeros", "leading_zeros(x: u64) -> u32"),
  spec("std.math", "leading_zeros", "leading_zeros(x: usize) -> u32"),
  spec("std.math", "trailing_zeros", "trailing_zeros(x: u32) -> u32"),
  spec("std.math", "trailing_zeros", "trailing_zeros(x: u64) -> u32"),
  spec("std.math", "trailing_zeros", "trailing_zeros(x: usize) -> u32"),
  spec("std.math", "sqrt", "sqrt(x: f64) -> f64"),
  spec("std.math", "cbrt", "cbrt(x: f64) -> f64"),
  spec("std.math", "hypot", "hypot(x: f64, y: f64) -> f64"),
  spec("std.math", "floor", "floor(x: f64) -> f64"),
  spec("std.math", "ceil", "ceil(x: f64) -> f64"),
  spec("std.math", "round", "round(x: f64) -> f64"),
  spec("std.math", "abs", "abs(x: f64) -> f64"),
  spec("std.math", "ln", "ln(x: f64) -> f64"),
  spec("std.math", "log2", "log2(x: f64) -> f64"),
  spec("std.math", "log10", "log10(x: f64) -> f64"),
  spec("std.math", "exp", "exp(x: f64) -> f64"),
  spec("std.math", "sin", "sin(x: f64) -> f64"),
  spec("std.math", "cos", "cos(x: f64) -> f64"),
  spec("std.math", "tan", "tan(x: f64) -> f64"),
  spec("std.math", "atan2", "atan2(y: f64, x: f64) -> f64"),
  // Opt-in arbitrary-precision integer primitives (`std.bigint`, not in Prelude; runtime feature `"bigint"`).
  spec("std.bigint", "from_i64", "from_i64(n: i64) -> BigInt"),
  spec("std.bigint", "from_u64", "from_u64(n: u64) -> BigInt"),
  spec("std.bigint", "to_i64", "to_i64(n: BigInt) -> Option[i64]"),
  spec("std.bigint", "to_u64", "to_u64(n: BigInt) -> Option[u64]"),
  spec("std.bigint", "to_f64", "to_f64(n: BigInt) -> f64"),
  spec("std.bigint", "add", "add(a: BigInt, b: BigInt) -> BigInt"),
  spec("std.bigint", "sub", "sub(a: BigInt, b: BigInt) -> BigInt"),
  spec("std.bigint", "mul", "mul(a: BigInt, b: BigInt) -> BigInt"),
  spec("std.bigint", "div", "div(a: BigInt, b: BigInt) -> BigInt"),
  spec("std.bigint", "rem", "rem(a: BigInt, b: BigInt) -> BigInt"),
  spec("std.bigint", "neg", "neg(a: BigInt) -> BigInt"),
  spec("std.bigint", "abs", "abs(a: BigInt) -> BigInt"),
  spec("std.bigint", "pow", "pow(base: BigInt, exp: u32) -> BigInt"),
  spec("std.bigint", "gcd", "gcd(a: BigInt, b: BigInt) -> BigInt"),
  spec("std.bigint", "mod_pow", "mod_pow(base: BigInt, exp: BigInt, modulus: BigInt) -> BigInt"),
  spec("std.bigint", "bit_len", "bit_len(n: BigInt) -> u64"),
  spec("std.bigint", "signum", "signum(n: BigInt) -> i32"),
  spec("std.bigint", "is_zero", "is_zero(n: BigInt) -> bool"),
  // Streaming Hasher (`std.hasher`).
  spec("std.hasher", "new", "new() -> Hasher"),
  spec("std.hasher", "new_seeded", "new_seeded(seed: u64) -> Hasher"),
  spec("std.hasher", "write_bool", "write_bool(h: Hasher, v: bool) -> Hasher"),
  spec("std.hasher", "write_char", "write_char(h: Hasher, v: char) -> Hasher"),
  spec("std.hasher", "write_i32", "write_i32(h: Hasher, v: i32) -> Hasher"),
  spec("std.hasher", "write_i64", "write_i64(h: Hasher, v: i64) -> Hasher"),
  spec("std.hasher", "write_u8", "write_u8(h: Hasher, v: u8) -> Hasher"),
  spec("std.hasher", "write_u16", "write_u16(h: Hasher, v: u16) -> Hasher"),
  spec("std.hasher", "write_u32", "write_u32(h: Hasher, v: u32) -> Hasher"),
  spec("std.hasher", "write_u64", "write_u64(h: Hasher, v: u64) -> Hasher"),
  spec("std.hasher", "write_usize", "write_usize(h: Hasher, v: usize) -> Hasher"),
  spec("std.hasher", "write_f32", "write_f32(h: Hasher, v: f32) -> Hasher"),
  spec("std.hasher", "write_f64", "write_f64(h: Hasher, v: f64) -> Hasher"),
  spec("std.hasher", "write_string", "write_string(h: Hasher, s: String) -> Hasher"),
  spec("std.hasher", "finish", "finish(h: Hasher) -> u64"),
  // Test assertions.
  spec("std.testing", "assert", "assert(cond: bool)"),
  spec("std.testing", "assert_eq", "assert_eq[T: Eq + Show](actual: T, expected: T)"),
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
  prelude("std.error", "Error", PreludeKind::Type),
  prelude("std.error", "ErrorKind", PreludeKind::Type),
  prelude("std.path", "Path", PreludeKind::Type),
  prelude("std.io", "IoError", PreludeKind::Type),
  prelude("std.io", "DirEntry", PreludeKind::Type),
  prelude("std.io", "path", PreludeKind::Fn),
  prelude("std.io", "file_name", PreludeKind::Fn),
  prelude("std.io", "print", PreludeKind::Fn),
  prelude("std.io", "println", PreludeKind::Fn),
  prelude("std.io", "eprint", PreludeKind::Fn),
  prelude("std.io", "eprintln", PreludeKind::Fn),
  prelude("std.io", "Console", PreludeKind::Effect),
  prelude("std.io", "Fs", PreludeKind::Effect),
  prelude("std.io", "Clock", PreludeKind::Effect),
  prelude("std.io", "Io", PreludeKind::Effect),
  prelude("std.iter", "Ordering", PreludeKind::Type),
  prelude("std.string", "ParseError", PreludeKind::Type),
  prelude("std.shell", "Shell", PreludeKind::Effect),
  prelude("std.async", "Async", PreludeKind::Effect),
];

/// Returns every Prelude symbol: [`PRELUDE_SYMBOLS`] plus all prelude [`BUILTIN_FNS`]
/// (free builtins outside opt-in modules like `std.html`), sorted by `(module, name)`.
pub fn prelude_symbols() -> Vec<PreludeSymbol> {
  let mut all: Vec<PreludeSymbol> = PRELUDE_SYMBOLS.to_vec();
  all.extend(
    BUILTIN_FNS
      .iter()
      .filter(|b| {
        b.module != "std.html"
          && b.module != "std.math"
          && b.module != "std.bigint"
          && b.module != "std.hasher"
          && !(b.module == "std.string" && b.name != "to_string")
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
    let ast = parse_source("probe.gob", src).unwrap_or_else(|e| panic!("probe must parse: {src}\n{e:?}"));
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
        "duplicate builtin `{}.{}` (`{}`) in BUILTIN_FNS",
        b.module,
        b.name,
        b.signature
      );
      assert!(
        b.signature.starts_with(b.name)
          && matches!(b.signature.as_bytes().get(b.name.len()), Some(b'[') | Some(b'(')),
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
      let src = if b.module == "std.html" {
        format!(
          "use std.html.{{Html, {}}};\nfn probe() with(Diverge, Html) {{\n  let _x = {}();\n}}\n",
          b.name, b.name
        )
      } else if b.module == "std.math" {
        format!("use std.math.{};\nfn probe() {{\n  let _x = {}();\n}}\n", b.name, b.name)
      } else if b.module == "std.bigint" {
        format!("use std.bigint.{{BigInt, {}}};\nfn probe() {{\n  let _x = {}();\n}}\n", b.name, b.name)
      } else if b.module == "std.hasher" {
        format!("fn probe() {{\n  let _x = hasher.{}();\n}}\n", b.name)
      } else if b.module == "std.string" && b.name != "to_string" {
        format!("use std.string.{};\nfn probe() {{\n  let _x = {}();\n}}\n", b.name, b.name)
      } else {
        format!("fn probe() with(Diverge) {{\n  let _x = {}();\n}}\n", b.name)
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
        PreludeKind::Fn => format!("fn probe(e: DirEntry) -> String {{\n  {}(e)\n}}\n", sym.name),
      };
      let undefined = undefined_symbol_diags(&src);
      assert!(
        undefined.is_empty(),
        "prelude symbol `{}.{}` does not resolve without `use`: {undefined:?}",
        sym.module,
        sym.name
      );
    }
  }
}
