# gobln Idioms & Compilable Examples (AI Edition)

Every code block below is a complete, self-contained `.gob` program verified by `gob check`.

## 1. Stateful Early-Exit Iteration (`0.. |> foldb(...)` with `Continue` / `Stop`)

Find the Nth prime without `while`, `mut`, or `with(Diverge)` using unbounded `2..` and `foldb`:

```gobln
fn is_prime(n: i64, primes: Vec[i64]) -> bool {
  primes
  |> foldb(true, |_, p| {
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
  let (last, _) = 2.. 
  |> foldb((2, []), |(last, primes), n| {
    if is_prime(n, primes) {
      let next_primes = Vec.push(primes, n);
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
  Console.println("10th prime = {p}");
}
```

## 2. Empty Vectors (`[]` and Typed `let` Bindings) + Fused Pipelines

Use bare `[]` whenever `Vec[T]` is inferred from context (such as `foldb` accumulators, return values, or arguments), and prefer `let xs: Vec[T] = [];` when a `let` binding needs an explicit element type:

```gobln
use std.collections.Deque;

fn collect_even_squares(limit: i64) -> Vec[i64] {
  if limit <= 0 {
    []
  } else {
    let init: Vec[i64] = [];
    1..=limit
    |> foldb(init, |acc, x| {
      let next = if x % 2 == 0 { Vec.push(acc, x * x) } else { acc };
      if len(next) >= 5 {
        Stop(next)
      } else {
        Continue(next)
      }
    })
  }
}

fn queue_round_trip() -> i64 {
  let dq = Deque.new[i64]()
  |> Deque.push_back(10)
  |> Deque.push_back(20);

  let (_, first) = Deque.pop_front(dq);
  match first {
    Some(v) -> v,
    None -> 0,
  }
}

fn main() with(Console) {
  let evens = collect_even_squares(20);
  let total = evens |> sum();
  let head = queue_round_trip();
  Console.println("total={total} head={head}");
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
  Fs.write_string(file_path, payload)?;
  let lines = Fs.read_to_string(file_path)? |> String.lines();
  Fs.remove_file(file_path)?;
  Console.println("Read {len(lines)} lines from {file_path}");
  len(lines)
}

fn main() with(Io, Failed[IoError]) {
  let count = write_and_count_lines("/tmp/gobln_idiom_demo.txt");
  Console.println("Done: {count}");
}
```

## 4. Byte Parsing, `Slice[T]`, Sliding `windows`, `zip_with_index`, and Aggregations

Parse ASCII digits with `String.bytes` and `b'0'`, decode UTF-8 scalars with `String.chars`, slice vectors with `Vec.slice`, compute sliding-window products with zero heap allocation per window, and index items with `zip_with_index` (yielding `(item, index)`):

```gobln
fn max_adjacent_product(input: String, width: usize) -> u64 {
  input
  |> String.bytes()
  |> filter(|b| b'0' <= b && b <= b'9')
  |> map(|b| (b - b'0') as u64)
  |> collect()
  |> windows(width)
  |> map(|win| win |> product())
  |> max()
  |> get_or(0)
}

fn slice_weighted_sum(xs: Vec[i64]) -> i64 {
  let mid: Slice[i64] = Vec.slice(xs, 1, len(xs));
  mid
  |> zip_with_index()
  |> map(|(val, idx)| val * ((idx as i64) + 1))
  |> sum()
}

fn main() with(Console) {
  let best = max_adjacent_product("73167176531330624919225119674426574742355349194934", 4);
  let score = slice_weighted_sum([5, 10, 20, 30]);
  let chars = "aéあ🦀" |> String.chars() |> count();
  let top = Ord.max(score, 100);
  Console.println("best={best} score={score} chars={chars} top={top}");
}
```

## 5. Same-Width `bitcast` and Zero-Cost Phantom `retag`

Use `bitcast[T]` for same-bit-width primitive bit inspection and `retag[T]` for zero-cost nominal or phantom-type tag changes (such as promoting `Id[User]` to `Id[Admin]`):

```gobln
use std.collections.{Arena, Id};

type User = (name: String);
type Admin = (name: String);
type Point = (x: i64, y: i64);
type Velocity = (dx: i64, dy: i64);

fn main() with(Console) {
  let bits: u32 = 1.0f32 |> bitcast[u32]();
  let v: Velocity = (3, 4) |> retag[Velocity]();
  let arena: Arena[User] = Arena.new[User]();
  let (_, user_id) = Arena.alloc(arena, ("alice",));
  let admin_id: Id[Admin] = user_id |> retag[Id[Admin]]();
  let back: Id[User] = retag[Id[User]](admin_id);
  Console.println("bits={bits} vx={v.dx} same={back == user_id}");
}
```

## 6. Closed Built-in Traits (`derive`), Generic Bounds, and Type-Directed Pipelines

Gobln has no custom `trait` or `impl` blocks. Derive built-in traits (`Eq`, `Ord`, `Hash`, `Show`), bound generic functions by closed traits (`[T: Eq]`, `[T: Show]`), and compose domain functions with `|>`, `and_then`, `get_or`, `to_string`, and type-directed `collect`:

```gobln
use std.collections.{Map, Set};

type Point = (x: i64, y: i64) derive(Eq, Ord, Hash, Show);

fn contains[T: Eq](xs: Vec[T], target: T) -> bool {
  xs |> any(|x| x == target)
}

fn format_all[T: Show](xs: Vec[T], sep: String) -> String {
  xs |> map(|x| to_string(x)) |> String.join(sep)
}

fn parse_pos(n: i64) -> Option[i64] {
  if n > 0 { Some(n) } else { None }
}

fn main() with(Console) {
  let pts: Vec[Point] = [(1, 2), (3, 4)];
  let has_target = contains(pts, (3, 4));
  let uniq: Set[Point] = pts |> collect();
  let labels: Map[Point, String] = pts |> map(|p| (p, to_string(p))) |> collect();
  let v = parse_pos(5) |> and_then(|n| parse_pos(n * 2)) |> get_or(0);
  let summary = format_all(pts, "; ");
  Console.println("has={has_target} uniq={len(uniq)} map={len(labels)} v={v} pts={summary}");
}
```
