# gobln Idioms & Compilable Examples (AI Edition)

Every code block below is a complete, self-contained `.gob` program verified by `gob check`.

## 1. Stateful Early-Exit Iteration (`(0..).foldb(...)` with `Continue` / `Stop`)

Find the Nth prime without `while`, `mut`, or `with(Diverge)` using unbounded `2..` and `foldb`:

```gobln
fn is_prime(n: i64, primes: Vec[i64]) -> bool {
  primes
    .foldb(true, |_, p| {
      if p * p > n {
        Stop(true)
      } else if n % p == 0 {
        Stop(false)
      } else {
        Continue(true)
      }
    })
}

fn nth_prime(target: usize) -> i64 {
  let (last, _) = (2..)
    .foldb((2, []), |(last, primes), n| {
      if is_prime(n, primes) {
        let next_primes = vec::push(primes, n);
        if len(next_primes) == target {
          Stop((n, next_primes))
        } else {
          Continue((n, next_primes))
        }
      } else {
        Continue((last, primes))
      }
    });
  last
}

fn main() with(Io) {
  let p = nth_prime(10);
  Console::println("10th prime = {p}");
}
```

## 2. Empty Vectors (`[]` and Typed `let` Bindings) + Fused Pipelines

Use bare `[]` whenever `Vec[T]` is inferred from context (such as `foldb` accumulators, return values, or arguments), and prefer `let xs: Vec[T] = [];` when a `let` binding needs an explicit element type:

```gobln
use std::collections::deque::Deque;

fn collect_even_squares(limit: i64) -> Vec[i64] {
  if limit <= 0 {
    []
  } else {
    let init: Vec[i64] = [];
    (1..=limit)
      .foldb(init, |acc, x| {
        let next = if x % 2 == 0 { vec::push(acc, x * x) } else { acc };
        if len(next) >= 5 {
          Stop(next)
        } else {
          Continue(next)
        }
      })
  }
}

fn queue_round_trip() -> i64 {
  let dq = deque::new[i64]()
    .(deque::push_back)(10)
    .(deque::push_back)(20);

  let (_, first) = deque::pop_front(dq);
  match first {
    Some(v) -> v,
    None -> 0,
  }
}

fn main() with(Console) {
  let evens = collect_even_squares(20);
  let total = evens.sum();
  let head = queue_round_trip();
  Console::println("total={total} head={head}");
}
```

## 3. File I/O with `Fs`, Postfix `?`, `with(Io, Failed[IoError])`, and Multi-Line Strings

Combine `Fs` operations, `?` error propagation, `with(Io)` effect composition, and Swift/C# 11 dedented `""" ... """` literals:

```gobln
fn write_and_count_lines(file_path: String) -> usize with(Io, Failed[IoError]) {
  let payload = """
      alpha
      beta
      gamma
      """;
  Fs::write_string(file_path, payload)?;
  let lines = Fs::read_to_string(file_path)?.(string::lines)();
  Fs::remove_file(file_path)?;
  Console::println("Read {len(lines)} lines from {file_path}");
  len(lines)
}

fn main() with(Io, Failed[IoError]) {
  let count = write_and_count_lines("/tmp/gobln_idiom_demo.txt");
  Console::println("Done: {count}");
}
```

## 4. Byte Parsing, `Slice[T]`, Sliding `windows`, `zip_with_index`, and Aggregations

Parse ASCII digits with `string::bytes` and `b'0'`, decode UTF-8 scalars with `string::chars`, slice vectors with `vec::slice`, compute sliding-window products with zero heap allocation per window, and index items with `zip_with_index` (yielding `(item, index)`):

```gobln
fn max_adjacent_product(input: String, width: usize) -> u64 {
  input
    .(string::bytes)()
    .filter(|b| b'0' <= b && b <= b'9')
    .map(|b| widen[u64](b - b'0'))
    .collect()
    .windows(width)
    .map(|win| win.product())
    .max()
    .get_or(0)
}

fn slice_weighted_sum(xs: Vec[i64]) -> i64 {
  let mid: Slice[i64] = vec::slice(xs, 1, len(xs));
  mid
    .zip_with_index()
    .map(|(val, idx)| {
      let i = narrow[i64](widen[u64](idx)).get_or(0);
      val * (i + 1)
    })
    .sum()
}

fn main() with(Console) {
  let best = max_adjacent_product("73167176531330624919225119674426574742355349194934", 4);
  let score = slice_weighted_sum([5, 10, 20, 30]);
  let chars = "aéあ🦀".(string::chars)().count();
  let top = Ord::max(score, 100);
  Console::println("best={best} score={score} chars={chars} top={top}");
}
```

## 5. Same-Width `bitcast` and Zero-Cost Phantom `retag`

Use `bitcast[T]` for same-bit-width primitive bit inspection and `retag[T]` for zero-cost nominal or phantom-type tag changes (such as promoting `Id[User]` to `Id[Admin]`):

```gobln
use std::collections::arena::{Arena, Id};

type User = (name: String);
type Admin = (name: String);
type Point = (x: i64, y: i64);
type Velocity = (dx: i64, dy: i64);

fn main() with(Console) {
  let bits: u32 = 1.0f32.bitcast[u32]();
  let v: Velocity = (3, 4).retag[Velocity]();
  let a: Arena[User] = arena::new[User]();
  let (_, user_id) = a.alloc(User(name: "alice"));
  let admin_id: Id[Admin] = user_id.retag[Id[Admin]]();
  let back: Id[User] = retag[Id[User]](admin_id);
  Console::println("bits={bits} vx={v.dx} same={back == user_id}");
}
```

## 6. Closed Built-in Traits (`derive`), Generic Bounds, and Type-Directed Pipelines

Gobln forbids user-defined `trait` declarations and inherent `impl MyType { ... }` blocks, while allowing custom `impl` strictly for the closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath` — excluding built-in-only `AsPath`) on user-defined nominal types (same-module, pure, no duplicates). Derive `Eq`, `Ord`, `Hash`, `Show`, bound generic functions by closed traits (`[T: Eq]`, `[T: Show]`, `[P: AsPath]`), and compose domain functions with dot-call chaining, `and_then`, `get_or`, `to_string`, and type-directed `collect`:

```gobln
use std::collections::map::Map;
use std::collections::set::Set;

type Point = (x: i64, y: i64) derive(Eq, Ord, Hash, Show);

fn contains[T: Eq](xs: Vec[T], target: T) -> bool {
  xs.any(|x| x == target)
}

fn format_all[T: Show](xs: Vec[T], sep: String) -> String {
  xs.map(|x| to_string(x)).(string::join)(sep)
}

fn parse_pos(n: i64) -> Option[i64] {
  if n > 0 { Some(n) } else { None }
}

fn main() with(Console) {
  let pts: Vec[Point] = [(1, 2), (3, 4)];
  let has_target = contains(pts, (3, 4));
  let uniq: Set[Point] = pts.collect();
  let labels: Map[Point, String] = pts.map(|p| (p, to_string(p))).collect();
  let v = parse_pos(5).and_then(|n| parse_pos(n * 2)).get_or(0);
  let summary = format_all(pts, "; ");
  Console::println("has={has_target} uniq={len(uniq)} map={len(labels)} v={v} pts={summary}");
}
```

## 7. Nominal Record Constructors, First-Argument Overload Dispatch, `std::html`, and Float Total Order

Construct nominal `type` records positionally or by declaration-order field labels, overload helper functions by distinct first-argument types in dot-call chains, render `std::html` with non-escaping stack-allocated `Array[Attr, N]`, and compare floats with unified total order (`Ordering` / `float::ieee_eq`):

```gobln
use std::float;
use std::html::{Attr, Class, Data, Html, div, h2, text};

type Vec3 = (x: f64, y: f64, z: f64) derive(Eq, Show);
type Vec2 = (x: f64, y: f64) derive(Eq, Show);
type OptSpec = (short: Option[char] = None, help: String = "") derive(Eq, Show);

fn scale(v: Vec3, s: f64) -> Vec3 { Vec3(v.x * s, v.y * s, v.z * s) }
fn scale(v: Vec2, s: f64) -> Vec2 { Vec2(v.x * s, v.y * s) }
fn add(a: Vec3, b: Vec3) -> Vec3 { Vec3(a.x + b.x, a.y + b.y, a.z + b.z) }
fn add(a: Vec2, b: Vec2) -> Vec2 { Vec2(a.x + b.x, a.y + b.y) }

fn card(title: String) with(Html) {
  div([Class("card"), Data("id", "1")], || {
    h2([], || text(title))
  })
}

fn main() with(Console) {
  let v3 = Vec3(1.0, 2.0, 3.0).scale(2.0).add(Vec3(x: 0.0, y: 1.0, z: 0.0));
  let v2 = Vec2(1.0, 2.0).scale(3.0);
  let opt = OptSpec(help: "version");
  let nz: f64 = bitcast[f64](0x8000_0000_0000_0000u64);
  let eq_zero = Ord::cmp(nz, 0.0) == Ordering::Equal && float::ieee_eq(nz, 0.0);
  handle { card("Hi") } {
    Html::open_tag(_) -> resume(()),
    Html::attr(_) -> resume(()),
    Html::close_tag(_) -> resume(()),
    Html::text(s) -> {
      Console::println("{s}:{v3}:{v2}:{opt.help}:{eq_zero}");
      resume(())
    },
  };
}
```

## 8. Short-Circuit Consumers (`find_map`, `position`, `nth`) and Fused Pipeline Combinators

Compose `flat_map`, `flatten`, `step_by`, `chain`, `zip`, `chunks`, and short-circuit consumers (`find_map`, `position`, `nth`) in zero-allocation single-pass pipelines over both bounded collections and unbounded `0..` ranges:

```gobln
fn main() with(Console) {
  let first_sq = (0..).find_map(|n| if n * n > 20 { Some(n * n) } else { None }).get_or(0);
  let pos = (10..).filter(|x| x % 3 == 0).position(|x| x == 21).get_or(0usize);
  let tenth = (0..).step_by(2usize).nth(5usize).get_or(0);

  let tri = (1..=4).flat_map(|n| 0..n).sum();
  let nested: Vec[Vec[i64]] = [[1, 2], [], [3, 4]];
  let flat = nested.flatten().sum();
  let joined = chain(0..3, 10..12).sum();
  let labeled = zip(0.., ["a", "b", "c"]).map(|(i, s)| "{i}:{s}").join(",");

  let xs: Vec[i64] = [1, 2, 3, 4, 5];
  let chunk_sums = xs.chunks(2usize).map(|c| c.sum()).collect();
  Console::println("sq={first_sq} pos={pos} tenth={tenth} tri={tri} flat={flat} joined={joined} labeled={labeled} chunks={len(chunk_sums)}");
}
```

## 9. `std::collections::vec` & `std::collections::slice` FBIP Mutations, Sorting, Binary Search & Combinatorics

Use `vec::with_capacity`, `vec::repeat`, `vec::update`, `vec::swap`, `vec::append`, `vec::reverse`, `vec::sort_by_key`, `vec::dedup`, `vec::binary_search`, `vec::permutations`, `vec::combinations`, `vec::next_permutation`, and `std::collections::slice` (`slice::slice`, `slice::to_vec`) with zero-copy FBIP in-place updates when uniquely owned:

```gobln
use std::collections::slice::Slice;

fn main() with(Console) {
  let v = vec::with_capacity[i64](4usize)
    .(vec::push)(3)
    .(vec::push)(1)
    .(vec::push)(2)
    .(vec::update)(0usize, |x| x + 1)
    .(vec::swap)(0usize, 2usize)
    .(vec::append)(vec::repeat(2, 2usize))
    .(vec::sort_by_key)(|x| x)
    .(vec::dedup)();

  let found = match vec::binary_search(v, 2) {
    Ok(idx) -> idx,
    Err(ins) -> ins,
  };
  let mid: Slice[i64] = vec::slice(v, 0usize, len(v)).(slice::slice)(0usize, 2usize);
  let perms = vec::permutations(slice::to_vec(mid));
  let combs = vec::combinations(v, 2usize);
  let nxt_len = match vec::next_permutation(vec::reverse(v)) {
    Some(p) -> len(p),
    None -> 0usize,
  };
  Console::println("found={found} mid={mid.sum()} perms={len(perms)} combs={len(combs)} nxt={nxt_len}");
}
```

## 10. Controlled First-Argument ADL Chains (`Vec`, `Slice`, `Map`, `String`)

Call unqualified operations directly on concrete nominal values (`xs.dedup().sort_by_key(...).reverse()`, `s.slice(1, 3).to_vec()`, `m.get("k")`) without repeating module prefixes; Prelude fused ops (`len`, `map`, `filter`, `fold`, `rev`, `get_or`, `collect`) retain precedence, while untyped `[]` stays qualified (`vec::push([], 1)` or `let xs: Vec[i64] = [];`):

```gobln
use std::collections::map::Map;

fn main() with(Console) {
  let raw: Vec[i64] = [3, 3, 1, 2, 2];
  let cleaned = raw
    .dedup()
    .sort_by_key(|x| x)
    .reverse();

  let sub_vec = cleaned
    .slice(0usize, 2usize)
    .slice(0usize, 1usize)
    .to_vec();

  let scores: Map[String, i64] = map::new()
    .insert("alice", 10)
    .insert("bob", 25);
  let bob = scores.get("bob").get_or(0);
  let byte_cnt = "gobln".bytes().count();

  Console::println("cleaned={cleaned} sub={sub_vec} bob={bob} bytes={byte_cnt}");
}
```

## 11. `std::collections::*`: `map::update`, `Set` Algebra, `PriorityQueue`, and `BitSet`

Use Prelude `map::update` / `set::union` / `set::intersection` / `set::difference` alongside `std::collections::priority_queue` and `std::collections::bitset` with Controlled First-Argument ADL and FBIP in-place updates:

```gobln
use std::collections::bitset;
use std::collections::priority_queue;

fn main() with(Console) {
  let words: Vec[String] = ["go", "gob", "go", "rust", "go"];
  let counts = words.fold(map::new[String, i64](), |acc, w| acc.update(w, 1, |n| n + 1));

  let s1: Set[i64] = set::new().insert(1).insert(2).insert(3);
  let s2: Set[i64] = set::new().insert(2).insert(3).insert(4);
  let common = s1.intersection(s2);
  let merged = s1.union(s2);
  let only_s1 = s1.difference(s2);

  let pq = priority_queue::new[i64]().push(5).push(20).push(12);
  let (_, top) = pq.pop();

  let bs = bitset::new(65usize).set(1usize).set(64usize);
  let mask = bitset::ones(65usize).clear(1usize);
  let both = bs.and(mask);
  let next_bit = both.next_set_bit(0usize).get_or(0usize);

  let go_cnt = counts.get("go").get_or(0);
  let top_val = top.get_or(0);
  Console::println("go={go_cnt} u={len(merged)} i={len(common)} d={len(only_s1)} top={top_val} bit={next_bit}");
}
```

## 12. `std::math`: Integer/Modular Math, Bit Intrinsics, and `f64` Functions

Import opt-in `std::math` selectively (`use std::math::{::::::};`) or as `use std::math;` (for `math::*`). Bit intrinsics dispatch statically across `u32`, `u64`, and `usize`, `mod_pow` uses overflow-free 128-bit modular multiplication, and `f64` math has identical behavior across `--target wasi` and `--target native`:

```gobln
use std::math::{
  PI, gcd, mod_inv, mod_pow, isqrt, binomial,
  popcount, next_power_of_two, hypot, round, sin
};

fn main() with(Console) {
  let g = gcd(48u64, 18u64);
  let inv = mod_inv(3u64, 11u64).get_or(0u64);
  let pw = mod_pow(2u64, 10u64, 1000u64);
  let rt = isqrt(18446744073709551615u64);
  let c = binomial(10u64, 3u64);
  let bits = popcount(0b101101u32);
  let cap = 17usize.next_power_of_two();
  let h = hypot(3.0, 4.0);
  let r = round(-2.5);
  let s = sin(PI / 2.0);
  Console::println("g={g} inv={inv} pw={pw} rt={rt} c={c} bits={bits} cap={cap} h={h} r={r} s={s}");
}
```

## 13. Bottom Type (`!`) and `std::sys` Host Process Interface

Use `Sys::exit(code: i32) -> !` to diverge cleanly in `if`/`match` branches without dummy placeholder values, read CLI arguments / environment variables / working directory under `with(Sys)`, and query `Sys::os()` / `Sys::arch()` purely:

```gobln
use std::sys::Sys;

fn target_triple() -> String {
  "{Sys::os()}-{Sys::arch()}"
}

fn require_arg(argv: Vec[String], idx: usize) -> String with(Sys) {
  if idx < len(argv) {
    argv[idx]
  } else {
    Sys::exit(2i32)
  }
}

fn main() with(Console, Sys) {
  let argv = Sys::args();
  let prog = if len(argv) > 0usize { require_arg(argv, 0usize) } else { "gob" };
  let mode = Sys::env("GOBLN_MODE").get_or("default");
  let dir = Failed::catch(|| Sys::cwd()).get_or(".");
  Console::println("prog={prog} mode={mode} dir={dir} target={target_triple()}");
}
```

## 14. Strict String Parsing (`Parse` / `ParseRadix`), `ParseError::to_error`, and String Pipelines

Compose `trim`, `split`, `lines`, `replace`, strict `parse[T: Parse]` / `parse_radix[T: ParseRadix]`, and `ParseError::to_error` promotion into `with(Failed[Error])` via Controlled First-Argument ADL:

```gobln
fn parse_with_default[T: Parse](s: String, fallback: T) -> T {
  s.trim().parse[T]().get_or(fallback)
}

fn parse_port(raw: String) -> u16 with(Failed[Error]) {
  raw.trim().parse[u16]().map_err(to_error).or_fail()
}

fn main() with(Console) {
  let n = parse_with_default("  42\n", 0);
  let hex = "cafe".parse_radix[u32](16u32).get_or(0u32);
  let port = Failed::catch(|| parse_port(" 8080 ")).get_or(0u16);
  let words = "  hello\tworld  ".split_whitespace().(string::join)("-");
  let replaced = "a::b::c".split("::").(string::join)(",").replace(",", "|");
  let built = string::with_capacity(16usize).append("ok:").push_char('🦀');
  Console::println("n={n} hex={hex} port={port} words={words} r={replaced} b={built}");
}
```

## 15. Arbitrary-Precision Integers (`std::bigint`)

Import `use std::bigint::BigInt;` (linked only when reachable post-DCE) to combine arbitrary-precision operators, `Parse`/`ParseRadix`, `Map`/`Set` hashing, `sum`/`product`, and Controlled First-Argument ADL:

```gobln
use std::bigint::BigInt;

fn main() with(Console, Failed[Error]) {
  let base = "123456789012345678901234567890".parse[BigInt]().map_err(to_error).or_fail();
  let modulus = bigint::from_i64(2).pow(128u32).add(bigint::from_i64(51));
  let r = base.mod_pow(bigint::from_i64(65537), modulus);
  let g = bigint::gcd(base, modulus);
  let xs: Vec[BigInt] = [r, g, bigint::from_u64(18446744073709551615u64)];
  let total = xs.sum();
  Console::println("bits={r.bit_len()} gcd={g} total={total}");
}
```

## 16. CLI Flag Parsing (`split_once`, `strip_prefix`, `strip_suffix`, `join`) & `std::io`

Combine `strip_prefix`, `strip_suffix`, `split_once`, pre-sized `join`, and Prelude `print` / `println` / `eprint` / `eprintln` (`with(Console)` or `with(Io)`, also accessible as `io::*` after `use std::io;`) to build pure-`.gob` CLI tools:

```gobln
fn parse_flag(arg: String) -> Option[(String, String)] {
  arg
    .strip_prefix("--")
    .and_then(|rest| rest.split_once("="))
}

fn main() with(Io) {
  let parts: Vec[String] = ["gob", "build", "--target=wasi"];
  let cmd = parts.join(" ");
  println("cmd: {cmd}");
  match parse_flag("--target=wasi") {
    Option::Some((k, v)) -> println("{k} -> {v}"),
    Option::None -> eprintln("warning: invalid flag"),
  };
  let stem = "main.gob".strip_suffix(".gob").get_or("main");
  print("stem=");
  println(stem);
}
```
