# Collections and Text

## `std::collections::vec`

`Vec[T]` is the Prelude contiguous array (`vec::*` namespace, Prelude-visible).

- Creation (static constructors): `vec::new[T]()`, `vec::with_capacity[T](cap)`, `vec::repeat(val, count)`, `vec::from_array(arr)`, `[]` literal.
  - Both `vec::new()` / `vec::new[T]()` and `[]` are idiomatic and lower identically: use `vec::new()` for empty vectors or consistency with `map::new()` / `set::new()`, and `[]` / `[a, b]` when elements are present or contextual inference makes it concise.
- Access (methods): `xs.len()` (Prelude `len`), `xs.get(idx) -> Option[T]`, `xs.set(idx, elem)`, `xs[idx]` (`usize` index, traps on out-of-bounds).
- Update: `xs.push(elem)`, `xs.pop() -> (Vec[T], Option[T])`, `xs.update(idx, f)`, `xs.swap(i, j)`, `xs.append(ys)`, `xs.reverse()`.
- Order/search: `xs.sort()`, `xs.sort_by(cmp)`, `xs.sort_by_key(key)`, `xs.is_sorted()`, `xs.is_sorted_by(cmp)`, `xs.dedup()`, `xs.binary_search(target) -> Result[usize, usize]`.
- Combinatorics: `xs.permutations()`, `xs.combinations(k)`, `xs.next_permutation()`.
- Views: `xs.slice(start, end) -> Slice[T]` (use `view.to_vec()` to detach a `Vec`).

`xs.update` and `xs.sort_by_key` propagate effects declared on their callbacks. `vec::repeat`, `xs.permutations()`, and `xs.combinations(k)` accept unconstrained `[T]` via Perceus RC. The `Vec` wrappers `sort`, `sort_by`, `is_sorted`, and `is_sorted_by` are ordinary `std::collections::vec` functions, so their dot-call forms (`xs.sort()`) resolve after `use std::collections::vec;`.

## Other collections (`std::collections::*`)

Each collection lives in its own lowercase submodule; import with `use std::collections::<name>::...;` or call through full `std::collections::<name>::...` paths. Constructors use static paths (`map::new`, `set::new`, `grid::new(width, height, fill)`); operations on an existing value use dot calls, and importing the collection type (for example `use std::collections::map::Map;`) enables ADL-resolved methods such as `m.sorted_keys()`.

- **`map`** — `Map[K, V]` (requires `K: Eq + Hash`): `map::new`, `m.insert(k, v)`, `m.get(k)`, `m.contains(k)`, `m.remove(k)`, `m.keys()`, `m.values()`, `m.update(k, default, f)`, `m.sorted_keys()`, `m.sorted_entries()`. Core `map::*` operations are Prelude-visible via dot-call; `sorted_keys` / `sorted_entries` resolve once `use std::collections::map::Map;` is in scope.
- **`set`** — `Set[T]` (`T: Eq + Hash`): `set::new`, `s.insert(x)`, `s.contains(x)`, `s.remove(x)`, `s.to_vec()`, `s.union(other)`, `s.intersection(other)`, `s.difference(other)`, `s.to_sorted_vec()`.
- **`sorted_map`** — `SortedMap[K, V]` ordered by total `Ord`: `sorted_map::new`, `m.insert(k, v)`, `m.get(k)`, `m.min_key()`, `m.keys()`, `m.is_empty()`, `m.contains_key(k)`, `m.get_or(k, default)`, `m.min_entry()`.
- **`deque`** — `Deque[T]` double-ended queue: `deque::new`, `d.push_front(x)`, `d.push_back(x)`, `d.pop_front()`, `d.pop_back()`, `d.len()`, `d.is_empty()`, `d.front()`, `d.back()`, `d.get_or(idx, default)`.
- **`heap`** — `Heap[T]` binary min-heap restricted to signed-`i64`-safe scalar `Ord` types (`i32`, `i64`, `u8`, `u16`, `u32`, `bool`, `char`): `heap::new`, `h.push(x)`, `h.peek()`, `h.pop()`, `h.is_empty()`, `h.peek_or(default)`, `h.to_sorted_vec()`. For other key types use `priority_queue::PriorityQueue[T]`.
- **`priority_queue`** — `PriorityQueue[T]` max-heap backed by `Vec[T]`, any `T: Ord`: `priority_queue::new`, `pq.len()`, `pq.push(x)`, `pq.pop()`, `pq.peek()`, `pq.to_sorted_vec()`.
- **`arena`** — `Arena[T]` append-only generational arena and `Id[T]` typed handle: `arena::new`, `a.alloc(val) -> (Arena[T], Id[T])`, `a.get(id) -> T`, `a.is_empty()`. Used for graphs and cycles without reference counting.
- **`grid`** — `Grid[T]` rectangular 2D grid with row-major backing `y * width + x`: `grid::new(width, height, fill)`, `g.width()`, `g.height()`, `g.get(x, y)`, `g.set(x, y, val)`, `g.len()`, `g.is_empty()`, `g.in_bounds(x, y)`, `g.get_or(x, y, default)`, `g.row(y)`, `g.col(x)`, `g.swap(x1, y1, x2, y2)`, `g.fill(val)`, fused row-major sources `g.coords()` yielding `(x, y)` and `g.entries()` yielding `(x, y, T)`.
- **`bitset`** — `BitSet` fixed-length bitset backed by `Vec[u64]`: `bitset::new(len)`, `bitset::ones(len)`, `b.len()`, `b.get(idx)`, `b.set(idx)`, `b.clear(idx)`, `b.toggle(idx)`, `b.count_ones()`, `b.count_zeros()`, `b.next_set_bit(from)`, `b.next_clear_bit(from)`, `b.and(other)`, `b.or(other)`, `b.xor(other)`.
- **`nonempty`** — `NonEmpty[T]` guaranteeing at least one element: `nonempty::new(head, tail)`, `nonempty::from_vec(xs) -> Option`, `ne.head()`, `ne.len()`, `ne.push(x)`, `ne.get(idx)`, `nonempty::singleton(x)`, `ne.get_or(idx, default)`, `ne.last()`, `ne.sort()`, `ne.is_sorted()`.
- **`slice`** — `Slice[T]` immutable RC-backed view: `s.len()`, `s.is_empty()`, `s.get(idx)`, `s.slice(start, end)`, `s.to_vec()`, `s.get_or(idx, default)`, `s.sort()`, `s.is_sorted()`.
- **`array`** — fixed-size `Array[T, N]` (Prelude `Array`): `a.len()`, `a.get(idx)`, `a.set(idx, val)`, `array::from_vec[N](xs)` (`Some` heap-promotes, `None` allocates nothing).

## `std::string`

`String`, `ParseError`, `to_string`, `Parse`, and `ParseRadix` are Prelude-visible; `string::*` is the lowercase module namespace. All receiver operations work via dot-call (`s.trim()`, `s.parse[i64]()`).

- Construction (static): `string::with_capacity(cap)`, `string::from_bytes(bs) -> Result[String, ParseError]`, `string::from_chars(cs)`.
- Operations on an existing `String` (methods): `s.len()` (byte length), `s.bytes() -> Vec[u8]`, `s.chars() -> Vec[char]`, `s.concat(other)`, `s.append(other)`, `s.push_char(c)`, `s.contains(pat)`, `s.starts_with(prefix)`, `s.ends_with(suffix)`, `s.eq(other)`, `parts.join(sep)` (on `Vec[String]`).
- Slicing and splitting: `s.split(sep)`, `s.split_once(sep)`, `s.rsplit_once(sep)`, `s.split_whitespace()`, `s.lines()`, `s.strip_prefix(prefix)`, `s.strip_suffix(suffix)`, `s.trim()`, `s.trim_start()`, `s.trim_end()`, `s.replace(from, to)`, `s.to_ascii_lowercase()`, `s.to_ascii_uppercase()`. There is no `string::slice`; work with byte or char vectors (`s.bytes()`, `s.chars()`) when you need substrings by index.
- Parsing: `s.parse[T: Parse]() -> Result[T, ParseError]`, `s.parse_radix[T: ParseRadix](radix)`.
- `ParseError` variants: `Empty`, `InvalidDigit`, `Overflow`, `InvalidRadix`, `InvalidUtf8`. `ParseError::to_error(err) -> Error` converts to `Error`.

### UTF-8 behavior

- `String` is always valid UTF-8. `string::from_bytes` validates and returns `Err(ParseError::InvalidUtf8)` for invalid sequences.
- `s.len()` counts bytes, not characters; use `s.chars()` to iterate scalar values.
- `s.split(sep)` traps if `sep` is empty; use `s.split_whitespace()` or `s.chars()`.
- `Console::*` input operations trap on invalid UTF-8 (`read_line`, `read_all`). Subprocess `Shell::run` output is decoded with UTF-8 lossy replacement (U+FFFD) on both Native and Wasm.
- `s.bytes()` fuses lazily in traversal pipelines.

## `std::path`

`Path` is the Prelude type wrapper around a UTF-8 string using POSIX `/` separators. Non-UTF-8 OS byte paths and filesystem symlink resolution are out of scope.

- `path::new(raw)` (constructor); operations on an existing `Path`: `p.to_string()`, `p.is_absolute()`, `p.join(part)` (an absolute `part` replaces the receiver), `p.parent()`, `p.file_name()`, `p.extension()`, `p.file_stem()`, `p.with_extension(ext)`, `p.normalize()` (lexical `.`/`..`/`//` folding), `p.strip_prefix(base)`.
- `Path` has `impl Show` returning its raw string; outside `[P: AsPath]` generic parameters, `String` does not implicitly coerce to `Path` (the `Fs` operations accept `P: AsPath`).

## `std::regex`

`Regex` is linear-time (Rust `regex 1.13.2` semantics: no backreferences or lookaround), backed by an optional runtime archive (`libgobln_rt_regex.a` on native, or 11 on-demand `gobln_host::regex_*` imports on WASI) linked only when reachable.

- `regex::compile(pattern) -> Result[Regex, RegexError]` (limits: 10 MiB compiled size, 2 MiB DFA).
- Methods on a compiled `Regex`: `re.is_match(text)`, `re.find_all(text) -> Vec[Match]`, `re.captures(text)`, `re.captures_all(text)`, `re.replace(text, rep)`, `re.replace_all(text, rep)`, `re.split(text)`.
- Keep `regex::find(re, text) -> Option[Match]` qualified: the bare name `find` resolves to the Prelude traversal consumer rather than the `Regex` method. `regex::escape(text)` is a pure string-to-string helper and also stays qualified.
- `Match = (start: usize, end: usize, text: String)` with half-open UTF-8 byte offsets. Replacements expand `$1`, `${name}`, and `$$`.

Import with `use std::regex::Regex;` or call `std::regex::*` directly.
