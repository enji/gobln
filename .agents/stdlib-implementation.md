# Standard Library Implementation & CLI Args Specification

> **Purpose:** Implementation specification for adding the finalized standard library APIs (from `spec/draft/stdlib-target.md`, the preserved hand-written target reference) and command-line argument support (`System.args`) to the Gobln compiler, runtime, and `stdlib/` stubs.
> **Related Specs:** `spec/docgen.md` (doc comments, `builtin fn` stubs, bidirectional typechecker sync, doctests).

---

## 1. Architectural Rules & Constraints

1. **Single Source of Truth (`stdlib/*.gob`):**
   - Every new public API must have a corresponding declaration (`fn` or `builtin fn`) with Rustdoc-style `///` comments in `stdlib/<module>.gob`.
   - Public APIs are all top-level items whose names do **not** start with `_` (no `pub` keyword).
   - Prelude exports must be listed in `stdlib/prelude.gob`.
2. **Purity & Effects:**
   - Pure functions must not require `with(...)`.
   - Runtime traps (division by zero, out-of-bounds, checked integer overflow) follow existing Gobln panic/trap semantics without adding an effect.
   - Recoverable parse/decode errors return `Result[T, Error]` (convertible to `with(Failed[Error])` via `?`).
3. **FBIP & Loop Fusion:**
   - Mutating-style collection functions (`Vec.push`, `Vec.set`, `Vec.update`, `Vec.swap`, `Vec.pop`, `BitSet.set`, `BitSet.clear`, `BitSet.toggle`, `String.append`, `String.push_char`) must mutate in-place when `rc == 1` and copy-on-write when `rc > 1`.
   - `String.bytes(s)` and `String.chars(s)` must act as lazy loop-fusion sources in pipelines without allocating an intermediate `Vec`.
   - `windows(xs, size)` and `chunks(xs, size)` return `Vec[Slice[T]]` (RC-backed views; zero element copy).
4. **WASI & Binary Size:**
   - All Rust-backed runtime modules (`std.num`, `std.regex`, `std.json`, `std.toml`, `std.csv`, `std.msgpack`) must compile cleanly on both native targets and `--target wasi`.
   - Link/link-strip heavy dependencies (`regex`, `toml`, `serde_json`, `csv`, `rmp`, `num-bigint`) so binaries that do not reference those modules do not pay binary-size overhead.

---

## 2. Command-Line Arguments (`std.system`)

Add command-line argument retrieval to `stdlib/system.gob` (`use std.system.System;`):

```gobln
/// Returns command-line arguments passed to the program, excluding `argv[0]`.
builtin fn args() -> Vec[String];
```

### Semantics & Edge Cases
- **Excluding `argv[0]`:** `System.args()` returns user arguments starting at index `0` (`std::env::args().skip(1)` in Rust). If no arguments are passed, it returns an empty `Vec[String]` (`[]`).
- **UTF-8 handling:** On native targets, invalid OS strings must either fail gracefully or use lossy UTF-8 conversion consistently across platforms (document the chosen behavior in `///`). On WASI, forward WASI `args_get` arguments excluding `argv[0]`.
- **Effect:** `System.args()` is read-only process environment access and requires no `with(...)` effect (matching `System.exit(code: i32)`).
- **Testability:** Provide a runtime hook in the test runner so integration tests can invoke compiled/interpreted Gobln programs with custom CLI arguments.

---

## 3. Implementation Batches

Execute in order. Each batch must pass `cargo test` and `gob doc --check` before moving to the next batch.

### Batch 1: Core Traversals, Collections & Scalar Math (Pure Gobln / IR)

1. **`stdlib/traversal.gob` (Prelude):**
   - **Short-circuit consumers (accept unbounded `a..`):**
     - `find_map[T, U](xs, f: fn(T) -> Option[U]) -> Option[U]`
     - `position[T](xs, pred: fn(T) -> bool) -> Option[usize]`
     - `nth[T](xs, n: usize) -> Option[T]`
   - **Fused pipeline transformers:**
     - `flat_map[T, U](xs, f: fn(T) -> Vec[U]) -> Vec[U]` (fuse nested ranges/traversals without intermediate `Vec`)
     - `flatten[T](xs: Vec[Vec[T]]) -> Vec[T]`
     - `step_by[T](xs, step: usize) -> Vec[T]` (trap if `step == 0`)
     - `chain[T](xs, ys) -> Vec[T]`
     - `zip[T, U](xs, ys) -> Vec[(T, U)]` (stops at shorter input)
     - `zip_with_index[T](xs) -> Vec[(T, usize)]` (yields `(item, index)`)
     - `windows[T](xs: Vec[T] | Slice[T], size: usize) -> Vec[Slice[T]]` (trap if `size == 0`; returns `[]` if `len(xs) < size`)
     - `chunks[T](xs: Vec[T] | Slice[T], size: usize) -> Vec[Slice[T]]` (trap if `size == 0`; final chunk may be shorter)
2. **`stdlib/vec.gob` & `stdlib/slice.gob` (Prelude):**
   - `Vec.with_capacity[T](cap: usize) -> Vec[T]`
   - `Vec.repeat[T: Clone](val: T, count: usize) -> Vec[T]`
   - `Vec.from_array[T, N](arr: Array[T, N]) -> Vec[T]`
   - `Vec.update[T](xs: Vec[T], idx: usize, f: fn(T) -> T) -> Vec[T]` (FBIP in-place when `rc == 1`; traps if `idx >= len(xs)`)
   - `Vec.swap[T](xs: Vec[T], i: usize, j: usize) -> Vec[T]` (FBIP in-place when `rc == 1`; traps on out-of-bounds)
   - `Vec.append[T](xs: Vec[T], ys: Vec[T]) -> Vec[T]`
   - `Vec.reverse[T](xs: Vec[T]) -> Vec[T]`
   - `Vec.sort_by_key[T, K: Ord](xs: Vec[T], key: fn(T) -> K) -> Vec[T]`
   - `Vec.dedup[T: Eq](xs: Vec[T]) -> Vec[T]` (removes consecutive duplicates)
   - `Vec.binary_search[T: Ord](xs: Vec[T], target: T) -> Result[usize, usize]`
   - `Vec.permutations[T: Clone](xs: Vec[T]) -> Vec[Vec[T]]`
   - `Vec.combinations[T: Clone](xs: Vec[T], k: usize) -> Vec[Vec[T]]`
   - `Vec.next_permutation[T: Ord](xs: Vec[T]) -> Option[Vec[T]]`
   - `Slice.slice[T](s: Slice[T], start: usize, end: usize) -> Slice[T]`
   - `Slice.to_vec[T](s: Slice[T]) -> Vec[T]`
3. **`stdlib/collections.gob` (`Map` & `Set` in Prelude; `PriorityQueue` & `BitSet` in `std.collections`):**
   - `Map.update[K, V](m: Map[K, V], k: K, default: V, f: fn(V) -> V) -> Map[K, V]`
   - `Set.union`, `Set.intersection`, `Set.difference`
   - `PriorityQueue[T]`: max-heap (`new`, `len`, `push`, `pop`, `peek`)
   - `BitSet`: dense RC-backed bitset (`new`, `ones`, `len`, `get`, `set`, `clear`, `toggle`, `count_ones`, `count_zeros`, `next_set_bit`, `next_clear_bit`, `and`, `or`, `xor`)
4. **`stdlib/math.gob` (`std.math`):**
   - Integer & modular: `abs_i64`, `gcd`, `lcm`, `extended_gcd`, `mod_inv` (`None` when `gcd(a, m) != 1`), `mod_pow` (use `u128` intermediates to prevent `u64` overflow), `pow_u64`, `isqrt`, `icbrt`, `binomial`, `factorial` (valid up to `20!`, trap on overflow)
   - Primes & number theory: `is_prime` (deterministic Miller-Rabin for all `u64`), `primes_up_to`, `sieve_spf`, `factorize`, `divisors`, `totient`, `totients_up_to`
   - Bit intrinsics (`u32`, `u64`, `usize`): `popcount`, `leading_zeros`, `trailing_zeros`, `next_power_of_two`
   - Floating-point (`f64`): `sqrt`, `cbrt`, `hypot`, `lerp`, `to_radians`, `to_degrees`, `floor`, `ceil`, `round`, `abs`, `ln`, `log2`, `log10`, `exp`, `sin`, `cos`, `tan`, `atan2`, constants `PI`, `TAU`, `E`
5. **`stdlib/system.gob` (`std.system`):**
   - Implement `System.args() -> Vec[String]` as specified in Section 2.

---

### Batch 2: `Parse` Traits & `String` Extensions (Prelude)

1. **Traits in `stdlib/string.gob` (re-exported in `stdlib/prelude.gob`):**
   ```gobln
   trait Parse {
     fn parse(s: String) -> Result[Self, Error];
   }
   trait ParseRadix {
     fn parse_radix(s: String, radix: u32) -> Result[Self, Error];
   }
   ```
   - Implement `Parse` for: `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `bool`, and `BigInt`.
   - Implement `ParseRadix` for: `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, and `BigInt` (return `Err` if `radix < 2 || radix > 36`).
2. **`String` functions in `stdlib/string.gob`:**
   - `String.parse[T: Parse](s: String) -> Result[T, Error]`
   - `String.parse_radix[T: ParseRadix](s: String, radix: u32) -> Result[T, Error]`
   - `String.with_capacity`, `String.append`, `String.push_char`
   - `String.lines`, `String.bytes`, `String.chars`, `String.split`, `String.split_whitespace`
   - `String.trim`, `String.trim_start`, `String.trim_end`
   - `String.contains`, `String.starts_with`, `String.ends_with`, `String.replace`
   - `String.from_bytes(bs: Vec[u8]) -> Result[String, Error]`, `String.from_chars(cs: Vec[char]) -> String`

---

### Batch 3: Arbitrary-Precision Numbers & Regex (Rust Runtime FFI)

1. **`stdlib/num.gob` (`std.num`):**
   - `BigInt` (backed by `num-bigint`, RC-wrapped opaque handle; derives/implements `Eq`, `Ord`, `Hash`, `Show`, `Clone`, `Default`, `Parse`, `ParseRadix`):
     `zero`, `one`, `from_i64`, `from_u64`, `to_i64`, `to_u64`, `to_string`, `to_str_radix`, `add`, `sub`, `mul`, `div`, `rem`, `div_rem`, `neg`, `abs`, `pow`, `mod_pow`, `gcd`, `lcm`, `isqrt` (trap if `< 0`), `is_zero`, `is_negative`, `bits`, `digits`.
   - `BigRational` (always reduced, denominator strictly positive; traps if `den == 0`; derives/implements `Eq`, `Ord`, `Hash`, `Show`, `Clone`):
     `new`, `from_i64`, `numer`, `denom`, `add`, `sub`, `mul`, `div`, `neg`, `abs`, `recip`.
2. **`stdlib/regex.gob` (`std.regex`):**
   - Backed by Rust `regex` crate (`Arc<regex::Regex>` wrapped in RC opaque handle).
   - Functions: `Regex.compile`, `Regex.is_match`, `Regex.find`, `Regex.find_all`, `Regex.captures`, `Regex.replace`, `Regex.replace_all`, `Regex.split`.
   - Document in `///` that backreferences (`\1`) and lookaround (`(?=...)`) are unsupported due to linear-time guarantees.

---

### Batch 4: Shared `Value` & Data Formats (`std.data`, `std.json`, `std.toml`, `std.csv`, `std.msgpack`)

1. **`stdlib/data.gob` (`std.data`):**
   ```gobln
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
   ```
   - Implement single-value extractors (`as_bool`, `as_i64`, `as_u64`, `as_f64`, `as_str`, `as_bytes`, `as_array`, `as_object`, `as_vec`) and object field extractors (`req_*` and `opt_*`) in pure Gobln on top of `Value`.
   - `as_f64` / `req_f64` / `opt_f64` must accept both `Value::Float(f)` and `Value::Int(n)` (converting `n as f64`).
   - `as_u64` / `req_u64` / `opt_u64` must return `Err` when `Value::Int(n)` has `n < 0`.
   - `opt_*` must return `Ok(None)` when the key is absent **or** its value is `Value::Null`.
   - Error messages from `req_*` / `opt_*` must include the offending field key and expected vs. actual type.
2. **`stdlib/json.gob` (`std.json`):**
   - `Json.parse(src: String) -> Result[Value, Error]`
   - `Json.stringify(v: Value) -> Result[String, Error]` (return `Err` if `Value::Bytes` or non-finite `Float` is encountered)
   - `Json.stringify_pretty(v: Value) -> Result[String, Error]`
3. **`stdlib/toml.gob` (`std.toml`):**
   - `Toml.parse(src: String) -> Result[Value, Error]`
   - `Toml.stringify(v: Value) -> Result[String, Error]` (return `Err` if root is not `Value::Object`, or if `Value::Null` / `Value::Bytes` is encountered)
4. **`stdlib/msgpack.gob` (`std.msgpack`):**
   - `MsgPack.decode(bytes: Vec[u8]) -> Result[Value, Error]`
   - `MsgPack.encode(v: Value) -> Vec[u8]`
5. **`stdlib/csv.gob` (`std.csv`):**
   ```gobln
   type CsvTable = (headers: Vec[String], rows: Vec[Vec[String]]) derive(Eq, Show);
   ```
   - `Csv.parse(src: String) -> Result[Vec[Vec[String]], Error]`
   - `Csv.parse_table(src: String) -> Result[CsvTable, Error]`
   - `Csv.get(table: CsvTable, row: usize, col: String) -> Option[String]`
   - `Csv.stringify(rows: Vec[Vec[String]]) -> String`

---

## 4. Acceptance Criteria (Done Definition)

- [ ] All functions and types listed in Batches 1–4 are implemented and declared in `stdlib/*.gob` with `///` doc comments (first line <= 80 chars, ` ```gobln ` code blocks).
- [ ] `System.args()` works on both `--target native` and `--target wasi`, excluding `argv[0]`, and is verified with an end-to-end CLI argument test (e.g., `fib39` accepting optional positional arg `n`).
- [ ] Bidirectional sync test between `stdlib/*.gob`, `stdlib/prelude.gob`, and `gobln-typeck` passes with zero missing or mismatched signatures.
- [ ] `gob doc --test` executes all doctests in `stdlib/*.gob` without errors.
- [ ] `gob doc` regenerates `doc/ai/stdlib.md` cleanly (then `rake docs:sync_templates`) and `gob doc --check` exits `0`.
