# Types and Values

Gobln is statically typed with bidirectional inference. Type annotations are written after `:`; generic arguments use square brackets `[T]`.

## Primitive types

- Signed integers: `i32`, `i64` (literal default).
- Unsigned integers: `u8`, `u16`, `u32`, `u64`, `usize`.
- Floats: `f32`, `f64`.
- Other scalars: `bool`, `char`, `String`, `()` (unit), and `!` (never).
- `i128` and `u128` do not exist.

Conversions are explicit: `widen[usize](b)`, `narrow[u8](n)`, `bitcast[u32](x)`, `retag[i64](x)`, or a primitive numeric `x as T` cast.

## Tuples

Tuples are written `(T1, T2, ...)`; a 1-tuple is `(T,)`. Values are constructed `(1, "a")` and read with `.0`, `.1`, or destructuring:

```gobln
let pair: (i64, String) = (1, "one");
let (n, label) = pair;
```

## Records (`type`)

A record is a named tuple with an optional default on fields, declared with `type`, and constructed positionally or by field name (never with braces):

```gobln
type Config = (
  host: String,
  port: u16 = 8080u16,
  debug: bool = false,
) derive(Eq, Show);

let a = Config(host: "localhost");
let b = Config("localhost", 9000u16, true);
```

`Point { x: 1 }` and type-name patterns such as `let Config(...) = c` are syntax errors; records destructure with anonymous tuple patterns `(host, port, _)`. There are no `struct` declarations and no inherent `impl Type { ... }` blocks.

## Enums

An enum is a sum type with tuple-style variants; variants are referenced with `::` (qualified variants are still valid in `match` patterns, and unit variants can be matched bare):

```gobln
enum Shape {
  Dot,
  Circle(f64),
  Rect(f64, f64),
}

fn area(s: Shape) -> f64 {
  match s {
    Shape::Dot -> 0.0,
    Shape::Circle(r) -> std::math::PI * r * r,
    Shape::Rect(w, h) -> w * h,
  }
}
```

## Generics

Types and functions take `[T]` parameters with optional closed-trait bounds:

```gobln
fn largest[T: Ord](xs: Vec[T]) -> Option[T] {
  xs.max()
}

type Pair[A, B] = (first: A, second: B);
```

Only the closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath`) can be used as bounds. There are no user-defined `trait` declarations; custom `impl Trait for Type` is permitted only for the closed traits on user-defined nominal types in their defining module.

## `Option`, `Result`, and `Step`

These three are compiler built-ins (there is no `option.gob`, `result.gob`, or `step.gob`):

- `Option[T]`: `Some(v)` / `None`. `get_or`, `get_or_else`, `and_then`, `ok_or`.
- `Result[T, E]`: `Ok(v)` / `Err(e)`. `get_or`, `get_or_else`, `and_then`, `map_err`, `or_fail`.
- `Step[A]`: `Continue(a)` / `Stop(a)` for short-circuit traversals.

Unqualified forms (`Some`, `None`, `Ok`, `Err`, `Continue`, `Stop`) work in expressions and `match` patterns; `Option::Some`, `Result::Ok`, `Step::Continue` are equivalent. Lowercase typos such as `some` or `continue` in patterns are compile errors. `unwrap_or` and `unwrap_or_else` do not exist.

## `Vec[T]`, `Array[T, N]`, and `Slice[T]`

- `Vec[T]` is the growable contiguous array (`std::collections::vec`, Prelude namespace `vec`). Empty literal is `[]`; annotate when the element type is not inferable.
- `Array[T, N]` is a fixed-size array (`[1, 2, 3]` with a known length), stack-allocated when it does not escape.
- `Slice[T]` is an immutable view sharing a `Vec` buffer (`xs.slice(start, end)`).

### `Vec[u8]` and `elem_size = 1`

`Vec[u8]` (and other `u8` containers such as `Slice[u8]`) pack elements one byte each: `elem_size = 1`. This is a core runtime invariant, not an optimization detail:

- `s.bytes() -> Vec[u8]` and `string::from_bytes(bs) -> Result[String, ParseError]` convert between `String` and `u8` bytes.
- `Fs::read`, `Console::read_bytes`, and `ShellEvent::Stdout`/`Stderr` all produce packed `Vec[u8]` values with `elem_size = 1`.
- `Fs::write` and `Fs::append` accept `Vec[u8]`.

```gobln
use std::testing::assert_eq;

fn byte_total(bytes: Vec[u8]) -> usize {
  bytes.fold(0usize, |acc, b| acc + widen[usize](b))
}

test "bytes" {
  let bs: Vec[u8] = "abc".bytes();
  assert_eq(len(bs), 3usize);
  assert_eq(byte_total(bs), 294usize);
}
```

## Strings

`String` is UTF-8. It is immutable from the language's view and updated in place when uniquely owned (`rc == 1`). Its API lives in `std::string` (`s.len()`, `s.trim()`, `s.split(sep)`, `parts.join(sep)`, `s.parse[T]()`, ...); constructors such as `string::with_capacity(cap)`, `string::from_bytes(bs)`, and `string::from_chars(cs)` use static paths, while operations on an existing `String` use dot-call syntax.

## Type-directed built-ins

- `to_string(x)` formats any `Show` value.
- `len(x)` / `is_empty(x)` dispatch statically over `String`, `Vec`, `Array`, `Slice`, `Map`, `Set`, `Deque`, `SortedMap`, `Heap`, `Arena`, `Grid`, `NonEmpty`, `PriorityQueue`, and `BitSet`.
- `max`/`min`/`clamp` come from `Ord` (1-argument `xs.max()` returns `Option[T]`; 2-argument `a.max(b)` returns `T`).
- `saturating_sub` applies to fixed-width integers.
