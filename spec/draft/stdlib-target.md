# Gobln Standard Library Reference (AI Edition)

> **Scope:** Complete standard library reference for writing **Gobln (`.gob`)** code (including planned stdlib additions for Project Euler, general scripting, and game logic). For syntax, types, and effects, see `docs/ai/language.md`; for formatting and idioms, see `docs/ai/coding-standard.md`.

---

## Prelude Free Functions & Traversals

All collection traversals are loop-fused into single-pass loops with zero intermediate `Vec` allocations when chained in a pipeline. Gobln does not have a separate `Stream` / `Iterator` type.

```text
// Length, arithmetic & assertions (prelude)
len[C: Len](xs: C) -> usize
is_empty[C: Len](xs: C) -> bool
saturating_sub[T](a: T, b: T) -> T                      // u8, u16, u32, u64, usize
assert(cond: bool)
assert_eq[T: Eq + Show](left: T, right: T)
panic(msg: String) -> !

// Ord helpers (prelude)
Ord::min[T: Ord](a: T, b: T) -> T
Ord::max[T: Ord](a: T, b: T) -> T
Ord::clamp[T: Ord](x: T, lo: T, hi: T) -> T

// Bounded consumers (reject unbounded `a..` unless bounded by take / take_while)
each[T](xs, f: fn(T))
fold[T, A](xs, init: A, f: fn(A, T) -> A) -> A
scan[T, S](xs, init: S, f: fn(S, T) -> S) -> Vec[S]
collect[T](xs) -> Vec[T]
sum[T](xs) -> T                                         // identity 0; traps on checked overflow
product[T](xs) -> T                                     // identity 1; traps on checked overflow
max[T: Ord](xs) -> Option[T]                            // None on empty
min[T: Ord](xs) -> Option[T]                            // None on empty
max_by_key[T, K: Ord](xs, key: fn(T) -> K) -> Option[T]
min_by_key[T, K: Ord](xs, key: fn(T) -> K) -> Option[T]
count[T](xs) -> usize
rev[T](xs) -> Vec[T]                                    // bounded double-ended source

// Short-circuit consumers (accept unbounded `a..` directly)
eachb[T](xs, f: fn(T) -> Step[()])
foldb[T, A](xs, init: A, f: fn(A, T) -> Step[A]) -> A
scanb[T, S](xs, init: S, f: fn(S, T) -> Step[S]) -> Vec[S]
find[T](xs, pred: fn(T) -> bool) -> Option[T]
find_map[T, U](xs, f: fn(T) -> Option[U]) -> Option[U]
position[T](xs, pred: fn(T) -> bool) -> Option[usize]
nth[T](xs, n: usize) -> Option[T]
any[T](xs, pred: fn(T) -> bool) -> bool
all[T](xs, pred: fn(T) -> bool) -> bool

// Fused pipeline transformers (preserve RangeFrom when fed RangeFrom)
map[T, U](xs, f: fn(T) -> U) -> Vec[U]
filter[T](xs, pred: fn(T) -> bool) -> Vec[T]
filter_map[T, U](xs, f: fn(T) -> Option[U]) -> Vec[U]
flat_map[T, U](xs, f: fn(T) -> Vec[U]) -> Vec[U]        // fused nested traversals/ranges
flatten[T](xs: Vec[Vec[T]]) -> Vec[T]
step_by[T](xs, step: usize) -> Vec[T]                   // traps if step == 0
chain[T](xs, ys) -> Vec[T]
zip[T, U](xs, ys) -> Vec[(T, U)]
zip_with_index[T](xs) -> Vec[(T, usize)]                // yields (item, index)
windows[T](xs: Vec[T] | Slice[T], size: usize) -> Vec[Slice[T]] // zero-alloc sliding views; traps if size == 0
chunks[T](xs: Vec[T] | Slice[T], size: usize) -> Vec[Slice[T]]  // non-overlapping views; traps if size == 0
take[T](xs, n: usize) -> Vec[T]                         // bounds RangeFrom
take_while[T](xs, pred: fn(T) -> bool) -> Vec[T]        // bounds RangeFrom
drop[T](xs, n: usize) -> Vec[T]
drop_while[T](xs, pred: fn(T) -> bool) -> Vec[T]

// Non-collection iteration (prelude)
converge[S](init: S, max_steps: i64, f: fn(S) -> Step[S]) -> S
event_loop[S](init: S, f: fn(S) -> Step[S]) -> S with(Diverge)
```

---

## Collections (`Vec`, `Slice`, `Map`, `Set`, `Deque`, `PriorityQueue`, `BitSet`)

```text
// Vec[T] (prelude)
Vec::new[T]() -> Vec[T]                                  // prefer `[]` or `let xs: Vec[T] = [];`
Vec::with_capacity[T](cap: usize) -> Vec[T]
Vec::repeat[T: Clone](val: T, count: usize) -> Vec[T]
Vec::from_array[T, N](arr: Array[T, N]) -> Vec[T]
Vec::len[T](xs: Vec[T]) -> usize                         // or `len(xs)`
Vec::get[T](xs: Vec[T], idx: usize) -> Option[T]
Vec::first[T](xs: Vec[T]) -> Option[T]
Vec::last[T](xs: Vec[T]) -> Option[T]
Vec::push[T](xs: Vec[T], val: T) -> Vec[T]               // FBIP in-place when rc == 1
Vec::set[T](xs: Vec[T], idx: usize, val: T) -> Vec[T]    // FBIP in-place when rc == 1
Vec::update[T](xs: Vec[T], idx: usize, f: fn(T) -> T) -> Vec[T] // FBIP in-place without extra read binding
Vec::swap[T](xs: Vec[T], i: usize, j: usize) -> Vec[T]   // FBIP in-place when rc == 1
Vec::pop[T](xs: Vec[T]) -> (Vec[T], Option[T])           // FBIP in-place when rc == 1
Vec::append[T](xs: Vec[T], ys: Vec[T]) -> Vec[T]
Vec::reverse[T](xs: Vec[T]) -> Vec[T]
Vec::slice[T](xs: Vec[T], start: usize, end: usize) -> Slice[T] // RC-backed view; triggers CoW on original Vec mutation
Vec::sort[T: Ord](xs: Vec[T]) -> Vec[T]
Vec::sort_by[T](xs: Vec[T], cmp: fn(T, T) -> Ordering) -> Vec[T]
Vec::sort_by_key[T, K: Ord](xs: Vec[T], key: fn(T) -> K) -> Vec[T]
Vec::dedup[T: Eq](xs: Vec[T]) -> Vec[T]                  // removes consecutive duplicates
Vec::binary_search[T: Ord](xs: Vec[T], target: T) -> Result[usize, usize]
Vec::permutations[T: Clone](xs: Vec[T]) -> Vec[Vec[T]]
Vec::combinations[T: Clone](xs: Vec[T], k: usize) -> Vec[Vec[T]]
Vec::next_permutation[T: Ord](xs: Vec[T]) -> Option[Vec[T]] // lexicographic step; None at last permutation

// Slice[T] (prelude — immutable FBIP RC-backed view, supports indexing `s[i]` and all traversals)
Slice::len[T](s: Slice[T]) -> usize                      // or `len(s)`
Slice::get[T](s: Slice[T], idx: usize) -> Option[T]
Slice::first[T](s: Slice[T]) -> Option[T]
Slice::last[T](s: Slice[T]) -> Option[T]
Slice::slice[T](s: Slice[T], start: usize, end: usize) -> Slice[T]
Slice::to_vec[T](s: Slice[T]) -> Vec[T]                  // detached owned copy

// Map[K, V] & Set[T] (prelude)
Map::new[K, V]() -> Map[K, V]
Map::len[K, V](m: Map[K, V]) -> usize
Map::insert[K, V](m: Map[K, V], k: K, v: V) -> Map[K, V]
Map::get[K, V](m: Map[K, V], k: K) -> Option[V]
Map::contains[K, V](m: Map[K, V], k: K) -> bool
Map::remove[K, V](m: Map[K, V], k: K) -> Map[K, V]
Map::update[K, V](m: Map[K, V], k: K, default: V, f: fn(V) -> V) -> Map[K, V]
Map::keys[K, V](m: Map[K, V]) -> Vec[K]
Map::values[K, V](m: Map[K, V]) -> Vec[V]
Map::entries[K, V](m: Map[K, V]) -> Vec[(K, V)]

Set::new[T]() -> Set[T]
Set::len[T](s: Set[T]) -> usize
Set::insert[T](s: Set[T], v: T) -> Set[T]
Set::remove[T](s: Set[T], v: T) -> Set[T]
Set::contains[T](s: Set[T], v: T) -> bool
Set::union[T](a: Set[T], b: Set[T]) -> Set[T]
Set::intersection[T](a: Set[T], b: Set[T]) -> Set[T]
Set::difference[T](a: Set[T], b: Set[T]) -> Set[T]
Set::to_vec[T](s: Set[T]) -> Vec[T]

// Deque[T] (`use std::collections::Deque;`)
Deque::new[T]() -> Deque[T]
Deque::len[T](dq: Deque[T]) -> usize
Deque::push_back[T](dq: Deque[T], val: T) -> Deque[T]
Deque::push_front[T](dq: Deque[T], val: T) -> Deque[T]
Deque::pop_front[T](dq: Deque[T]) -> (Deque[T], Option[T])
Deque::pop_back[T](dq: Deque[T]) -> (Deque[T], Option[T])
Deque::get[T](dq: Deque[T], idx: usize) -> Option[T]

// PriorityQueue[T] (`use std::collections::PriorityQueue;` — max-heap; negate keys for min-heap)
PriorityQueue::new[T: Ord]() -> PriorityQueue[T]
PriorityQueue::len[T](pq: PriorityQueue[T]) -> usize
PriorityQueue::push[T: Ord](pq: PriorityQueue[T], val: T) -> PriorityQueue[T]
PriorityQueue::pop[T: Ord](pq: PriorityQueue[T]) -> (PriorityQueue[T], Option[T])
PriorityQueue::peek[T: Ord](pq: PriorityQueue[T]) -> Option[T]

// BitSet (`use std::collections::BitSet;` — dense RC-backed bit array for sieves & bitsets)
BitSet::new(nbits: usize) -> BitSet                      // all bits 0
BitSet::ones(nbits: usize) -> BitSet                     // all bits 1
BitSet::len(bs: BitSet) -> usize                         // bit capacity
BitSet::get(bs: BitSet, idx: usize) -> bool
BitSet::set(bs: BitSet, idx: usize) -> BitSet            // FBIP in-place when rc == 1
BitSet::clear(bs: BitSet, idx: usize) -> BitSet          // FBIP in-place when rc == 1
BitSet::toggle(bs: BitSet, idx: usize) -> BitSet         // FBIP in-place when rc == 1
BitSet::count_ones(bs: BitSet) -> usize
BitSet::count_zeros(bs: BitSet) -> usize
BitSet::next_set_bit(bs: BitSet, from: usize) -> Option[usize]   // word-level trailing_zeros scan
BitSet::next_clear_bit(bs: BitSet, from: usize) -> Option[usize]
BitSet::and(a: BitSet, b: BitSet) -> BitSet
BitSet::or(a: BitSet, b: BitSet) -> BitSet
BitSet::xor(a: BitSet, b: BitSet) -> BitSet
```

---

## String & Parsing (prelude)

```text
// Parse traits (prelude; implemented for i32, i64, u8, u16, u32, u64, usize, f32, f64, bool, BigInt)
trait Parse {
  fn parse(s: String) -> Result[Self, Error];
}
trait ParseRadix {                                      // integer types & BigInt
  fn parse_radix(s: String, radix: u32) -> Result[Self, Error];
}

// String operations (prelude)
String::len(s: String) -> usize
String::concat(a: String, b: String) -> String
String::eq(a: String, b: String) -> bool
String::with_capacity(cap: usize) -> String
String::append(s: String, suffix: String) -> String      // FBIP in-place when rc == 1
String::push_char(s: String, ch: char) -> String         // FBIP in-place when rc == 1
String::join(xs: Vec[String], sep: String) -> String
String::lines(s: String) -> Vec[String]
String::bytes(s: String) -> Vec[u8]                      // lazy loop-fusion source (0 alloc in pipelines)
String::chars(s: String) -> Vec[char]                    // lazy UTF-8 scalar loop-fusion source
String::split(s: String, sep: String) -> Vec[String]
String::split_whitespace(s: String) -> Vec[String]
String::trim(s: String) -> String
String::trim_start(s: String) -> String
String::trim_end(s: String) -> String
String::contains(s: String, pat: String) -> bool
String::starts_with(s: String, prefix: String) -> bool
String::ends_with(s: String, suffix: String) -> bool
String::replace(s: String, from: String, to: String) -> String
String::from_bytes(bs: Vec[u8]) -> Result[String, Error]
String::from_chars(cs: Vec[char]) -> String
String::parse[T: Parse](s: String) -> Result[T, Error]   // specify `[T]` mid-pipeline if not inferred
String::parse_radix[T: ParseRadix](s: String, radix: u32) -> Result[T, Error]
```

---

## Arbitrary-Precision & Rational Numbers (`std::num`)

```text
// BigInt (`use std::num::BigInt;` — derives Eq, Ord, Hash, Show, Clone, Default; implements Parse, ParseRadix)
BigInt::zero() -> BigInt
BigInt::one() -> BigInt
BigInt::from_i64(n: i64) -> BigInt
BigInt::from_u64(n: u64) -> BigInt
BigInt::to_i64(x: BigInt) -> Option[i64]
BigInt::to_u64(x: BigInt) -> Option[u64]
BigInt::to_string(x: BigInt) -> String
BigInt::to_str_radix(x: BigInt, radix: u32) -> String
BigInt::add(a: BigInt, b: BigInt) -> BigInt
BigInt::sub(a: BigInt, b: BigInt) -> BigInt
BigInt::mul(a: BigInt, b: BigInt) -> BigInt
BigInt::div(a: BigInt, b: BigInt) -> BigInt              // traps if b == 0
BigInt::rem(a: BigInt, b: BigInt) -> BigInt              // traps if b == 0
BigInt::div_rem(a: BigInt, b: BigInt) -> (BigInt, BigInt)
BigInt::neg(x: BigInt) -> BigInt
BigInt::abs(x: BigInt) -> BigInt
BigInt::pow(base: BigInt, exp: u32) -> BigInt
BigInt::mod_pow(base: BigInt, exp: BigInt, modulus: BigInt) -> BigInt
BigInt::gcd(a: BigInt, b: BigInt) -> BigInt
BigInt::lcm(a: BigInt, b: BigInt) -> BigInt
BigInt::isqrt(x: BigInt) -> BigInt                       // traps if x < 0
BigInt::is_zero(x: BigInt) -> bool
BigInt::is_negative(x: BigInt) -> bool
BigInt::bits(x: BigInt) -> usize                         // bit length of |x|
BigInt::digits(x: BigInt, radix: u32) -> Vec[u8]         // most-significant first

// BigRational (`use std::num::BigRational;` — always reduced; derives Eq, Ord, Hash, Show, Clone)
BigRational::new(num: BigInt, den: BigInt) -> BigRational // traps if den == 0
BigRational::from_i64(num: i64, den: i64) -> BigRational
BigRational::numer(r: BigRational) -> BigInt
BigRational::denom(r: BigRational) -> BigInt
BigRational::add(a: BigRational, b: BigRational) -> BigRational
BigRational::sub(a: BigRational, b: BigRational) -> BigRational
BigRational::mul(a: BigRational, b: BigRational) -> BigRational
BigRational::div(a: BigRational, b: BigRational) -> BigRational
BigRational::neg(r: BigRational) -> BigRational
BigRational::abs(r: BigRational) -> BigRational
BigRational::recip(r: BigRational) -> BigRational
```

---

## Math & Number Theory (`std::math`)

Scalar math and number theory only (linear algebra types such as `Vec2`/`Vec3` are intentionally excluded from `std::math`).

```text
// `use std::math;` or selective `use std::math::{gcd, lcm, mod_pow, is_prime, hypot};`

// Integer & modular arithmetic
// Integer absolute value uses Prelude closed trait `Signed`: Signed::abs(x: Self) -> Self (i32, i64)
math::gcd(a: u64, b: u64) -> u64
math::lcm(a: u64, b: u64) -> u64
math::extended_gcd(a: i64, b: i64) -> (i64, i64, i64)    // (g, x, y) where a*x + b*y == g
math::mod_inv(a: u64, m: u64) -> Option[u64]             // None when gcd(a, m) != 1
math::mod_pow(base: u64, exp: u64, modulus: u64) -> u64  // overflow-safe modular exponentiation
math::pow_u64(base: u64, exp: u32) -> u64                // traps on overflow
math::isqrt(n: u64) -> u64                               // exact floor square root
math::icbrt(n: u64) -> u64                               // exact floor cube root
math::binomial(n: u64, k: u64) -> u64                    // overflow-safe nCk
math::factorial(n: u64) -> u64                           // valid up to 20!; use BigInt beyond

// Bit intrinsics (u32, u64, usize)
math::popcount[T](x: T) -> u32
math::leading_zeros[T](x: T) -> u32
math::trailing_zeros[T](x: T) -> u32
math::next_power_of_two[T](x: T) -> T

// Floating-point (f64)
math::sqrt(x: f64) -> f64
math::cbrt(x: f64) -> f64
math::hypot(x: f64, y: f64) -> f64                       // overflow-safe sqrt(x^2 + y^2)
math::lerp(a: f64, b: f64, t: f64) -> f64
math::to_radians(deg: f64) -> f64
math::to_degrees(rad: f64) -> f64
math::floor(x: f64) -> f64
math::ceil(x: f64) -> f64
math::round(x: f64) -> f64
math::abs(x: f64) -> f64
math::ln(x: f64) -> f64
math::log2(x: f64) -> f64
math::log10(x: f64) -> f64
math::exp(x: f64) -> f64
math::sin(x: f64) -> f64
math::cos(x: f64) -> f64
math::tan(x: f64) -> f64
math::atan2(y: f64, x: f64) -> f64
math::PI: f64
math::TAU: f64
math::E: f64
```

---

## Regular Expressions (`std::regex`)

Backed by Rust's linear-time `regex` engine (ReDoS-safe, WASI-compatible; backreferences `\1` and lookaround `(?=...)` are not supported). Compile patterns once outside loops.

```text
// `use std::regex::Regex;`
Regex::compile(pattern: String) -> Result[Regex, Error]
Regex::is_match(re: Regex, text: String) -> bool
Regex::find(re: Regex, text: String) -> Option[String]
Regex::find_all(re: Regex, text: String) -> Vec[String]
Regex::captures(re: Regex, text: String) -> Option[Vec[Option[String]]]
Regex::replace(re: Regex, text: String, replacement: String) -> String
Regex::replace_all(re: Regex, text: String, replacement: String) -> String
Regex::split(re: Regex, text: String) -> Vec[String]
```

---

## Structured Data (`std::data`, `std::json`, `std::toml`, `std::csv`, `std::msgpack`)

Tree formats (`json`, `toml`, `msgpack`) share a single `Value` representation so decoding helpers work identically across formats.

```text
// Shared tree value (`use std::data::Value;`)
enum Value {
  Null,
  Bool(bool),
  Int(i64),
  Float(f64),
  Str(String),
  Bytes(Vec[u8]),
  Array(Vec[Value]),
  Object(Map[String, Value]),
}

// Single-value extractors
Value::as_bool(v: Value) -> Result[bool, Error]
Value::as_i64(v: Value) -> Result[i64, Error]
Value::as_u64(v: Value) -> Result[u64, Error]            // Err on negative Int
Value::as_f64(v: Value) -> Result[f64, Error]            // accepts Int or Float
Value::as_str(v: Value) -> Result[String, Error]
Value::as_bytes(v: Value) -> Result[Vec[u8], Error]
Value::as_array(v: Value) -> Result[Vec[Value], Error]
Value::as_object(v: Value) -> Result[Map[String, Value], Error]
Value::as_vec[T](v: Value, decode: fn(Value) -> Result[T, Error]) -> Result[Vec[T], Error]

// Object field extractors (req_* fails on missing/wrong type; opt_* returns Ok(None) on missing/Null)
Value::req_bool(v: Value, key: String) -> Result[bool, Error]
Value::req_i64(v: Value, key: String) -> Result[i64, Error]
Value::req_u64(v: Value, key: String) -> Result[u64, Error]
Value::req_f64(v: Value, key: String) -> Result[f64, Error]
Value::req_str(v: Value, key: String) -> Result[String, Error]
Value::req_bytes(v: Value, key: String) -> Result[Vec[u8], Error]
Value::req_vec[T](v: Value, key: String, decode: fn(Value) -> Result[T, Error]) -> Result[Vec[T], Error]
Value::req_with[T](v: Value, key: String, decode: fn(Value) -> Result[T, Error]) -> Result[T, Error]

Value::opt_bool(v: Value, key: String) -> Result[Option[bool], Error]
Value::opt_i64(v: Value, key: String) -> Result[Option[i64], Error]
Value::opt_u64(v: Value, key: String) -> Result[Option[u64], Error]
Value::opt_f64(v: Value, key: String) -> Result[Option[f64], Error]
Value::opt_str(v: Value, key: String) -> Result[Option[String], Error]
Value::opt_bytes(v: Value, key: String) -> Result[Option[Vec[u8]], Error]
Value::opt_vec[T](v: Value, key: String, decode: fn(Value) -> Result[T, Error]) -> Result[Option[Vec[T]], Error]
Value::opt_with[T](v: Value, key: String, decode: fn(Value) -> Result[T, Error]) -> Result[Option[T], Error]

// JSON (`use std::json;` — `Bytes` fails on stringify)
Json::parse(src: String) -> Result[Value, Error]
Json::stringify(v: Value) -> Result[String, Error]
Json::stringify_pretty(v: Value) -> Result[String, Error]

// TOML (`use std::toml;` — root must be Object; `Null`/`Bytes` fail on stringify)
Toml::parse(src: String) -> Result[Value, Error]
Toml::stringify(v: Value) -> Result[String, Error]

// MessagePack (`use std::msgpack;`)
MsgPack::decode(bytes: Vec[u8]) -> Result[Value, Error]
MsgPack::encode(v: Value) -> Vec[u8]

// CSV (`use std::csv;` — tabular, separate from Value)
type CsvTable = (headers: Vec[String], rows: Vec[Vec[String]]) derive(Eq, Show);
Csv::parse(src: String) -> Result[Vec[Vec[String]], Error]
Csv::parse_table(src: String) -> Result[CsvTable, Error]
Csv::get(table: CsvTable, row: usize, col: String) -> Option[String]
Csv::stringify(rows: Vec[Vec[String]]) -> String
```

---

## Error Handling (`Result`, `Option`, `Failed`)

```text
// Prelude
Result::or_fail[T, E](res: Result[T, E]) -> T with(Failed[E]) // equivalent to `res?`
Result::map[T, U, E](res: Result[T, E], f: fn(T) -> U) -> Result[U, E]
Result::map_err[T, E, F](res: Result[T, E], f: fn(E) -> F) -> Result[T, F]
Result::and_then[T, U, E](res: Result[T, E], f: fn(T) -> Result[U, E]) -> Result[U, E]
Result::unwrap_or[T, E](res: Result[T, E], default: T) -> T
Result::ok[T, E](res: Result[T, E]) -> Option[T]
Result::err[T, E](res: Result[T, E]) -> Option[E]
Result::is_ok[T, E](res: Result[T, E]) -> bool
Result::is_err[T, E](res: Result[T, E]) -> bool

Option::map[T, U](opt: Option[T], f: fn(T) -> U) -> Option[U]
Option::and_then[T, U](opt: Option[T], f: fn(T) -> Option[U]) -> Option[U]
Option::ok_or[T, E](opt: Option[T], err: E) -> Result[T, E]
Option::unwrap_or[T](opt: Option[T], default: T) -> T
Option::unwrap_or_else[T](opt: Option[T], f: fn() -> T) -> T
Option::is_some[T](opt: Option[T]) -> bool
Option::is_none[T](opt: Option[T]) -> bool

Failed::raise[T, E](err: E) -> T with(Failed[E])
type Error = (message: String, cause: Option[String]) derive(Eq, Show);

// `use std::error::{catch, context};`
catch[T, E](body: fn() -> T with(Failed[E])) -> Result[T, E]
context[T, E: Show](msg: String, body: fn() -> T with(Failed[E])) -> T with(Failed[Error])
```

---

## I/O Effects (`Console`, `Fs`, `Io`, `Clock`, `Shell`, `System`)

```text
// Prelude: Console, Fs, FileType, IoError, Metadata, DirEntry, path, file_name, file_type, Io
enum FileType derive(Eq, Show) { File, Dir, Symlink, Other }
type IoError = (kind: ErrorKind, message: String) derive(Eq, Show);
type Metadata = (file_type: FileType, len: u64, modified_ms: Option[i64]) derive(Eq, Show);
type DirEntry = (path: String, file_name: String, file_type: FileType) derive(Eq, Show);
fn path(entry: DirEntry) -> String;
fn file_name(entry: DirEntry) -> String;
fn file_type(entry: DirEntry) -> FileType;
// Module-only (`std::io`):
fn to_error(err: IoError) -> Error;
fn is_file[P: AsPath](path: P) -> Result[bool, IoError] with(Fs);
fn is_dir[P: AsPath](path: P) -> Result[bool, IoError] with(Fs);
effect Io = Console + Fs;

effect Console {
  fn print(msg: String);
  fn println(msg: String);
  fn eprintln(msg: String);
  fn read_line() -> String;
}

effect Fs {
  fn read_to_string(path: Path) -> Result[String, IoError];
  fn read(path: Path) -> Result[Vec[u8], IoError];
  fn write(path: Path, contents: Vec[u8]) -> Result[(), IoError];
  fn write_string(path: Path, contents: String) -> Result[(), IoError];
  fn copy(from: Path, to: Path) -> Result[u64, IoError];
  fn rename(from: Path, to: Path) -> Result[(), IoError];
  fn remove_file(path: Path) -> Result[(), IoError];
  fn exists(path: Path) -> Result[bool, IoError];
  fn create_dir(path: Path) -> Result[(), IoError];
  fn create_dir_all(path: Path) -> Result[(), IoError];
  fn remove_dir(path: Path) -> Result[(), IoError];
  fn remove_dir_all(path: Path) -> Result[(), IoError];
  fn read_dir(path: Path) -> Result[Vec[DirEntry], IoError];
  fn metadata(path: Path) -> Result[Metadata, IoError];
  fn append(path: Path, contents: Vec[u8]) -> Result[(), IoError];
  fn append_string(path: Path, contents: String) -> Result[(), IoError];
}

// `use std::io::Clock;` / `use std::shell::{Shell, CmdOutput, CmdOptions, default_options, success};` / `use std::sys::Sys;`
Clock::now_ms() -> i64
Clock::monotonic_ns() -> i64
Clock::sleep_ms(ms: i64)
Shell::run(program: String, args: Vec[String]) -> Result[CmdOutput, IoError]
Shell::run_with(program: String, args: Vec[String], opts: CmdOptions) -> Result[CmdOutput, IoError]
Sys::exit(code: i32)
```
