# Gobln Language Specification: Lexical Rules, Modules, Grammar, and Desugaring (`syntax_and_grammar.md`)

This document defines the lexical structure, shebang handling, `::` static path / `.` value operation resolution, `use` import syntax, EBNF grammar, desugaring rules for dot calls, Rust-style lambdas, and `guard`, as well as machine-readable diagnostic codes for the AI-native functional programming language **Gobln** (source extension `.gob`, CLI toolchain `gob`).

---

## 1. Design Principles: Canonical Form and Strict Delimiter Roles

Gobln's grammar enforces **a single valid syntactic representation** for every semantic construct to reduce token prediction entropy during AI generation and eliminate parsing ambiguity.

1. **Shebang Support:** If byte offset 0 of a source file starts with `#!`, everything up to the first newline (or EOF) is ignored as a comment. This allows `.gob` files to be executed directly as scripts (e.g., `#!/usr/bin/env -S gob run`).
2. **Strict Delimiter Roles:**

- `{ ... }` is restricted to **executable code blocks** (`fn` bodies, `test` bodies, block lambda bodies, `if`/`else`, `match`, `handle`). There are no off-side (indentation-sensitive) rules.
- `| ... |` introduces the parameter list of **Rust-style lambda expressions** (`|x| expr`, `|x, y| { ... }`, zero-arg `|| expr` / `|| { ... }`, typed `|x: i64| -> i64 { ... }`, tuple destructuring `|(acc, a, b), _| { ... }`). Legacy `{ x -> ... }` and trailing block syntax are forbidden (`E0109_FORBIDDEN_CONSTRUCT`). In binary operator position, `|` is bitwise OR and `||` is logical OR (tokenized via maximal munch). The pipeline operator `|>` is **removed / forbidden** (`E0109_FORBIDDEN_CONSTRUCT`); use dot-call chaining (`expr.fn(args)` or `expr.(mod::fn)(args)`).
- `( ... )` is used for **tuple literals, tuple types, function parameter/argument lists, and metadata attributes (`derive(...)`, `with(...)`)**.
- `[ ... ]` is used for **generic type arguments (`Vec[T]`, `Array[T, N]`, `foo[T]()`, `Type::func[T]()`, `mod::func[T]()`, `a::b::func[T]()`)** and **array/collection literals (`[1, 2, 3]`)**. Explicit type arguments `[T, ...]` are only valid directly before a call `(...)` on an identifier, type-qualified path, or lowercase module-qualified path.

3. **Separator Split (`::` Static Paths, `.` Value Operations):**

- Static module, `use`, type, trait, effect, and enum paths use `::` exclusively (static `.` paths are rejected with `E0109_FORBIDDEN_CONSTRUCT`, hint: `use '::' for module, type, and enum paths`).
- Value-level operations (field access, tuple index, dot-call sugar / first-argument ADL, float literals, `..`, `..=`) use `.` exclusively.
- `PascalCase` identifiers: types, `enum` variants, traits, and effects (e.g., `Color::Red`, `Some(v)`, `Fs::read_to_string`, `Console::println`, `Sys::args`, `ErrorKind::NotFound`).
- `snake_case` identifiers: modules, variables, functions, and tuple fields (e.g., `math::gcd`, `math::PI`, `vec::new()`, `string::from_bytes`, `bigint::from_i64`, `io::println`, `point.x`). Automatic PascalCase module aliases (`Math::*`, `Vec::*`, `String::*`, `BigInt::*`, `Io::*`, `Map::*`, `Set::*`, `Slice::*`, `Array::*`) are disallowed (`E0203_UNDEFINED_SYMBOL`).

4. **Forbidden Constructs and Type Conversion Policy:**

- **Forbidden constructs:** macros, custom infix operators, implicit operator precedence changes, static `.` namespace paths, `null`/`nil`, non-numeric `as` casts in expressions (only `use ... as Alias` and primitive numeric `x as T` are allowed), `while`/`loop`/`for`/`break`/`continue`/`goto`, `do` notation, wildcard imports (`use mod::*;`), user-defined `trait` declarations and inherent `impl Type { ... }` blocks (custom `impl Trait for Type` is allowed **only** for the closed built-in traits — excluding built-in-only `AsPath` — on user-defined nominal types in their defining module, with pure methods and no duplicates), `range(a, b)` calls, anonymous named tuples `(x: 1, y: 2)`, brace-delimited records/variants (`Point { x: 1, y: 2 }`), empty `with()`, and compound assignment operators (`+=`, `-=`, `&=`, `|=`, `^=`, `<<=`, `>>=`, etc.).
- **Type conversions:** Prefer explicit conversion functions (`bitcast[T](x)`, `retag[T](x)`, `widen[T](x)`, `narrow[T](x)`) or `string::parse[T]`. Primitive numeric `x as T` is allowed (non-numeric `as` casts fail), and legacy `convert[T](x)` is removed (`E0109_FORBIDDEN_CONSTRUCT`).

---

## 2. Lexical Grammar

Source files (`.gob`) are UTF-8 encoded.

### 2.1 Shebang, Whitespace, and Comment Rules

- **Shebang:** `#!...\n` at byte offset 0 is ignored.
- **Whitespace:** Space (`0x20`), Tab (`0x09`), LF (`0x0A`), CR (`0x0D`).
- **Line comments (`//` only):** Only `// ...` line comments are allowed. Block comments `/* ... */` are forbidden (`E0109_FORBIDDEN_CONSTRUCT`).
- **Doc comments (`///`):**
  - Preserved as documentation metadata on an AST node only when written as contiguous lines **immediately preceding** (no blank line) a top-level declaration (`fn`, `builtin fn`, `type`, `enum`, `effect`).
  - Detached `///` comments (separated by a blank line, at EOF, before `use`/`test`, or inside functions/blocks) are syntax errors (`E0112_MISPLACED_DOC_COMMENT`).

### 2.2 Identifiers and Keywords

```ebnf
snake_ident  = ( 'a'..'z' | '_' ) { 'a'..'z' | '0'..'9' | '_' } ;
pascal_ident = 'A'..'Z' { 'a'..'z' | 'A'..'Z' | '0'..'9' | '_' } ;
```

**Keywords:**

```text
fn      let     const   type    enum    effect  with    handle  match
if      else    guard   return  derive  impl    for     use     as
mod     test    requires ensures true   false   bitcast retag
widen   narrow
```

- `as` is permitted for import aliases (`use path::Item as Alias;`) and primitive numeric casts (`x as i32`; prefer `widen`/`narrow`/`bitcast`/`retag`). Non-numeric `x as T` casts fail.
- `impl` and `for` are permitted **only** in custom built-in trait implementations (`impl[T: Bound] Trait for Type { fn ... }`). Inherent `impl MyType { ... }`, `for` loops, and stray `for` expressions are forbidden (`E0109_FORBIDDEN_CONSTRUCT`).
- `trait`, `while`, `loop`, `break`, `continue`, `goto`, `null`, `nil`, `do`, `mut`, `var` are unconditionally forbidden (`E0109_FORBIDDEN_CONSTRUCT`).
- `return` exits strictly the innermost `fn` or closure (no non-local return). Bare `return` (no operand) is allowed only when the innermost `fn` or closure returns `()`. `if` may omit `else` (yielding `()`), and block-ended expressions (`if`, `match`, `handle`, `{ ... }`) do not require a trailing `;` in statement position when followed by another statement.
- Reassigning an existing binding (`x = expr;`) is forbidden (`E0109_FORBIDDEN_CONSTRUCT`); only shadowing in the same scope (`let x = expr;`) is permitted.

### 2.3 Literals, Strict Floats, Byte Literals, and Ranges

- **Integer literals:** Decimal (`42`, `1_000`), hex (`0xFF`), binary (`0b1010`), with optional suffix `i32`, `i64` (default), `u8`, `u16`, `u32`, `u64`, `usize` (`i128` and `u128` do not exist). Unsuffixed literals default to `i64` and unify contextually with `usize` / `u*` / `i32` when expected, rejecting out-of-range values at compile time.
- **Indexing (`expr[index]`):** Parsed as postfix operator `'[' expr ']'` (left-associative, precedence 1, `ExprKind::Index`). Requires a `usize` index and returns `T` directly (not `Option[T]`) on `Array[T, N]`, `Vec[T]`, and `Slice[T]` only (`String` and `Map` reject `[]` with `E0208_INVALID_OPERATION`). Constant out-of-bounds `Array` indices fail with `E0208_INVALID_OPERATION`; dynamic out-of-bounds indices trap at runtime. Use `.get(...)` for non-trapping `Option[T]` lookup.
- **Float literals (strict rule):**
  - Require **at least one digit on both sides** of `.` (`0.0`, `0.5`, `1.25f32`, `1.0e-5`). Valid float suffixes are `f32` and `f64`.
  - `0.` and `.5` are syntax errors (`E0103_INVALID_LITERAL`) to avoid lexical ambiguity with range operator `..`.
- **Range literals:**
  - Half-open `[a, b)`: `a..b`
  - Closed `[a, b]`: `a..=b`
  - Unbounded `[a, ∞)`: `a..` (type `RangeFrom[T]`; used with short-circuiting consumers `eachb`/`foldb`/`scanb`/`find`/`any`/`all` or bounded via `take`/`take_while`)
  - `range(a, b)` is forbidden (`E0109_FORBIDDEN_CONSTRUCT`). Open `(a, b)` range literals do not exist (tuple ambiguity).
- **Character literals (`char`):** `'a'`, `'\n'`, `'\''` (Unicode scalar values).
- **ASCII byte literals (`u8`):** `b'a'`, `b'\n'`, `b'\r'`, `b'\t'`, `b'\\'`, `b'\''`, `b'\0'`, `b'\xNN'` (ASCII `0x00`–`0x7F` only). Have strict type `u8`; non-ASCII characters inside `b'...'` are rejected at lex time (`E0103_INVALID_LITERAL`).
- **Boolean literals (`bool`):** `true`, `false`.
- **String literals, multiline strings, and interpolation (`String`):**
  - **Single-line (`"..."`) / Raw single-line (`r"..."`):** Cannot span newlines (unterminated triggers `E0102_UNTERMINATED_STRING`). Standard strings support `{expr}` interpolation (desugaring to `Show::show(expr)`) and escapes (`\\`, `\"`, `\'`, `\n`, `\r`, `\t`, `\0`, `\{`, `\}`, `{{`, `}}`). `{expr}` contains verbatim Gobln expression source, so nested string/char literals inside `{...}` use normal unescaped quotes (`"..."`, `r"..."`, `"""..."""`, `'...'`) — escaped `\"` is not valid outside a nested string literal. Literal braces in standard strings are escaped via `{{`/`}}` or `\{`/`\}` (both emit literal `{`/`}`, with `{{` checked before opening interpolation). `r"..."` performs no escaping or interpolation.
  - **Multiline (`""" ... """`) / Raw multiline (`r""" ... """`):** Uses Swift / C# 11 style automatic dedentation:
    - Strip one trailing newline immediately after opening `"""` (including whitespace-only remainder on that line up to `\n`/`\r\n`).
    - Leading whitespace (spaces or tabs) before the closing `"""` on its line defines the baseline indentation (non-whitespace before closing `"""` on that line triggers `E0103_INVALID_LITERAL`).
    - Strip the baseline indentation from each line (or leading literal segment on a line containing `{expr}`); mismatched space/tab or insufficient indentation on a non-empty line triggers `E0103_INVALID_LITERAL` (whitespace-only lines are treated as blank).
    - Standard `""" ... """` allows unescaped `"` and `""`, supports line continuation via trailing `\`, `{expr}` interpolation (without dedenting evaluated `{expr}` output), and escape expansion after dedenting. Raw `r""" ... """` performs no escapes or interpolation.
- **Typed holes:** `?` or `?snake_ident` (e.g., `?hole`).

---

## 3. Modules, Imports (`use`), and Standard Prelude

```gobln
use std::collections::map::Map;           // Qualified import (default) -> map::get(...)
use std::collections::vec::{collect, fold}; // Explicit selective import for traversals
use net::http::Client as HttpClient;     // Alias
// use std::collections::vec::*;          // Forbidden (E0109_FORBIDDEN_CONSTRUCT)
```

- Qualified import (`use a::b::Type;`) is the default.
- **`use` placement:** Allowed only at the top of a file before any top-level declarations. Placing `use` after declarations or inside functions/blocks triggers `E0113_MISPLACED_USE`.
- Explicit grouped imports (`use a::b::{f, g};`) are allowed. Contextual `self` inside braces (`use std::collections::bitset::{self, BitSet};`) binds both the leaf module namespace (`bitset`) and the listed items (`BitSet`).
  - `self` is contextual **only inside `{...}`** (not globally reserved; `use self::foo;`, `use foo::self;`, and `self as bs` are not special forms).
  - Prefer `use path;` over standalone `use path::{self};` (both bind the module equivalently, with silent deduplication for `{self, self}` and overlap with `use path;`).
- Wildcard imports (`*`) are forbidden.
- **Inline child modules (`mod name { ... }`):**
  - `mod` is a hard keyword; `name` must be lowercase (`snake_ident`). `PascalCase` names fail with `E0101_UNEXPECTED_TOKEN`, and `pub mod` is forbidden (`E0101_UNEXPECTED_TOKEN`).
  - Body accepts top-of-block `use` imports (`E0113_MISPLACED_USE` if after non-`use` declarations), `fn`, `type`, `enum`, `impl`, `const`, `effect`, `//!` inner module doc comments, and nested `mod` blocks. Outer `///` doc comments attach directly above `mod`.
  - External declarations `mod foo;` (without `{ ... }`) are forbidden (`E0109_FORBIDDEN_CONSTRUCT`); external submodules are discovered automatically from `<stem>/<name>.gob`.
  - Inside module `M` (`app.gob` -> `app`, `pkg/app.gob` -> `pkg::app`, or nested `M::outer`), `mod helper { ... }` defines canonical child module `M::helper` (never placed in the global top-level namespace). Inside `foo.gob`, `mod foo { ... }` defines `foo::foo` (colliding only with `foo/foo.gob`, not `foo.gob`).
  - **Bidirectional collision errors (`E0204_DUPLICATE_DEFINITION`):**
    - Duplicate inline `mod helper` blocks inside the same parent `M`.
    - Inline `mod helper` in `M` **and** external file `<stem>/helper.gob` (including nested paths and stdlib / `GOB_STDLIB_DIR`), checked both when compiling `M` directly and when a consumer imports `use M::helper;` / `use M::helper::Item;` / `use M::helper::{self, Item};`.
    - Inline `mod helper` colliding with an explicit `use` module binding of the same name in `M`.
  - **Lexical parent-scope inheritance:** Inside `mod helper`, code lexically inherits its enclosing module's Prelude, `use` imports, types, functions, constants, sibling inline modules, and trait `impl`s without `use super::*;`. Inner `use` imports and declarations shadow inherited names locally without leaking outward. Parent-child mutual calls within the same file do not cause false import cycles.
  - Inline modules integrate with qualified dot calls (`x.(helper::fn)()`, `x.(outer::inner::fn)()`), type-position `helper::Type` / `Option[helper::Type]`, cross-file `use app::helper;`, `use app::helper::Item;`, `use app::helper::{self, Item};`, canonical symbol mangling (`app__helper__new__m<id>`), and `gob doc` under their canonical path.
- **Implicit Standard Prelude (`stdlib/prelude.gob`):** Automatically available in every `.gob` file without an explicit `use` statement:
  - **Types & variants:** `Option` (`Some`, `None`), `Result` (`Ok`, `Err`), `Step` (`Continue`, `Stop`), `Ordering` (`Ordering::Less`, `Ordering::Equal`, `Ordering::Greater`), `ParseError` (`Empty`, `InvalidDigit`, `Overflow`, `InvalidRadix`, `InvalidUtf8`, from `std::string`), `Array` and `array` namespace (`std::collections::array`, stack-allocated for non-escaping locals and heap RC-promoted when escaping; direct `Array[fn(...) -> ..., N]` is rejected at parse time with `E0101_UNEXPECTED_TOKEN`), `Vec` and `vec` namespace (`std::collections::vec`), `Slice` (`std::collections::slice`), `String` (`std::string`), `RangeFrom`. `Option`, `Result`, and `Step` are compiler built-ins (there is no `stdlib/option.gob`, `stdlib/result.gob`, or `stdlib/step.gob`). Unqualified `Some`/`None`/`Ok`/`Err`/`Continue`/`Stop` work in both expressions and `match` patterns (qualified forms remain valid; lowercase typo patterns `some`/`none`/`ok`/`err`/`continue`/`stop` in `match` arms are compile errors). Other `std::collections::*` types (`Map`, `Set`, `Deque`, `SortedMap`, `Heap`, `Arena`, `Id`, `Grid`, `NonEmpty`, `PriorityQueue`, `BitSet`) can be imported via `use std::collections::<name>...;` or referenced directly via full `std::collections::<name>::...` paths (note: `Arena` is also recognized directly as built-in `Ty::Arena` in type positions).
- **`use`-free `std::` qualified direct calls (Option B):**
  - `std` is a reserved root namespace; shadowing it (`let std`, `fn std`, param `std`, `mod std`, `use ... as std`, `match ... { std -> ... }`) fails with `E0204_DUPLICATE_DEFINITION`.
  - Direct references strictly under `std::` work without `use` across value expressions, calls (`std::math::sqrt(9.0)`, `std::collections::priority_queue::new[i64]()`), constants (`std::math::PI`), parenthesized dot-calls (`16.0.(std::math::sqrt)()`), traversal callbacks (`[4.0, 25.0].map(std::math::sqrt)`), type annotations (`std::collections::arena::Arena[Node]`, `std::collections::bitset::BitSet`), `EffectRef` positions, and `match` patterns for real `stdlib` enums (`std::iter::Ordering::Greater`). `use std::...` remains idiomatic when calling multiple items from the same module.
  - `|>` remains forbidden (`E0109_FORBIDDEN_CONSTRUCT`), and `expr.std::math::sqrt()` is rejected (`E0109_FORBIDDEN_CONSTRUCT`); write `expr.(std::math::sqrt)()`.
  - Unqualified names (`sqrt`, `PI`, `PriorityQueue`), short module prefixes (`math::sqrt`, `float::is_nan`, `arena::Arena`, `priority_queue::PriorityQueue`), and sibling symbols (`sin`) still require `use std::...`. Bare `std::math` fails with `E0203_UNDEFINED_SYMBOL` in value positions and `E0101_UNEXPECTED_TOKEN` in type positions. Unknown `std::` modules (`std::mth::sqrt`) fail with `E0203_UNDEFINED_SYMBOL` without local filesystem lookup; unknown items (`std::math::sqtr`) fail with `E0203_UNDEFINED_SYMBOL` at the callee span. Local modules remain strictly `use`-mandatory (`foo::bar::baz()` and `foo::Bar` fail with `E0203_UNDEFINED_SYMBOL` and a `use` hint).
  - **Standard collections (`std::collections::*`, `stdlib/collections/*.gob`):** Each collection lives in its own lowercase submodule: `std::collections::map` (`Map`, `map::*` re-exported in Prelude), `std::collections::set` (`Set`, `set::*` re-exported in Prelude), `std::collections::priority_queue` (`PriorityQueue[T]`: `new[T]()`, `len`, `push`, `pop`, `peek`), `std::collections::bitset` (`BitSet`: fixed-length `new(len: usize)`, `ones(len: usize)`, bit-width `len`, `get`, `set`, `clear`, `toggle`, `count_ones`, `count_zeros`, `next_set_bit`, `next_clear_bit`, `and`, `or`, `xor`), `std::collections::deque` (`Deque`, `deque::*`, plus `is_empty`, `front`, `back`, `get_or`), `std::collections::sorted_map` (`SortedMap`, `sorted_map::*`, plus `is_empty`, `contains_key`, `get_or`, `min_entry`), `std::collections::heap` (`Heap`, `heap::*`, plus `is_empty`, `peek_or`), `std::collections::arena` (`Arena`, `Id`, `arena::*`, `get -> T`, plus `is_empty`), `std::collections::grid` (`Grid`, `grid::new(width, height, fill)`/`width`/`height`/`get(g, x, y)`/`set(g, x, y, val)` with `usize` dimensions/indices and row-major backing storage `y * width + x`, fused row-major sources `coords()` yielding `(x, y)` and `entries()` yielding `(x, y, T)` with outer `y`/inner `x`, plus `len`, `is_empty`, `in_bounds`, `get_or`, `row`, `col`, `swap`, `fill`), `std::collections::slice` (`Slice`, `slice::*`, plus `get_or`), and `std::collections::nonempty` (`NonEmpty`, `nonempty::*`, plus `singleton`, `get_or`, `last`).
  - **Opt-in standard math (`std::math`, `stdlib/math.gob`):** Imported via `use std::math::{...};` or `use std::math;` (qualified `math::*`), or called directly via `std::math::*`. Provides constants (`PI`, `TAU`, `E`), integer/modular math (`gcd`, `lcm`, `extended_gcd`, `mod_inv`, `mod_pow`, `pow_u64`, `isqrt`, `icbrt`, `binomial`; signed integer absolute value uses Prelude `Signed::abs`), bit intrinsics overloaded via first-argument static dispatch across `u32`/`u64`/`usize` (`popcount`, `leading_zeros`, `trailing_zeros`, `next_power_of_two`), and portable `f64` math (`sqrt`, `cbrt`, `hypot`, `lerp`, `to_radians`, `to_degrees`, `floor`, `ceil`, `round`, `abs`, `ln`, `log2`, `log10`, `exp`, `sin`, `cos`, `tan`, `atan2`).
  - **Comparison & clamping (`Ord::{max, min, clamp}`):** Built into `Ord` with no `use` import needed: 1-arg `xs.max()` / `xs.min()` / `std::iter::max(xs)` returns `Option[T]`; 2-arg `a.max(b)` / `a.min(b)` / `max(a, b)` / `min(a, b)` / `Ord::max(a, b)` / `Ord::min(a, b)` returns `T` (left-biased on ties); 3-arg `x.clamp(lo, hi)` / `clamp(x, lo, hi)` / `Ord::clamp(x, lo, hi)` returns `T` (expects `lo <= hi`, returns `x` on boundary ties). Floats follow Gobln's unified total order (`-Inf < finite < +Inf < NaN`, `-0.0 == +0.0`), so `clamp(NaN, lo, hi)` returns `hi`.
  - **Opt-in arbitrary-precision integers (`std::bigint`, `stdlib/bigint.gob`):** Imported via `use std::bigint::BigInt;` or `use std::bigint::{BigInt, ...};` (qualified `bigint::*`, with Controlled First-Argument ADL on `BigInt` receivers), or referenced directly via `std::bigint::*`. Provides `from_i64`, `from_u64`, checked narrowing `to_i64`/`to_u64`, `to_f64`, `add`, `sub`, `mul`, `div`, `rem`, `neg`, `abs`, `pow`, `gcd`, `mod_pow`, `bit_len`, `signum`, `is_zero`, and closed built-in traits `Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, and `ParseRadix`. Backed by an optional conditional runtime crate (`gobln-rt-bigint` on native / conditional Wasm runtime on `--target wasi`) that is linked/emitted only when `BigInt` operations are reachable post-DCE.
  - **Opt-in system & host interface (`std::sys`, `stdlib/sys.gob`):** Imported via `use std::sys::Sys;` or `use std::sys::{Sys, args, env, exit, cwd, temp_dir, os, arch};`. Provides the `Sys` effect and effectful host operations `Sys::args() -> Vec[String] with(Sys)`, `Sys::env(key: String) -> Option[String] with(Sys)`, `Sys::exit(code: i32) -> ! with(Sys)`, `Sys::cwd() -> String with(Sys, Failed[Error])`, `Sys::temp_dir() -> String with(Sys)`, plus pure compile-time target queries `Sys::os() -> String` and `Sys::arch() -> String`.
  - **Built-in `Vec`, `Array` & `Slice` module operations (`std::collections::vec` / `std::collections::array` / `std::collections::slice`):** `vec::new`, `vec::with_capacity`, `vec::repeat`, `vec::from_array`, `vec::len`, `vec::get`, `vec::push`, `vec::set`, `vec::pop`, `vec::update`, `vec::swap`, `vec::append`, `vec::reverse`, `vec::sort_by_key`, `vec::dedup`, `vec::binary_search`, `vec::permutations`, `vec::combinations`, `vec::next_permutation`, `vec::slice`; `array::len`, `array::get`, `array::set`, `array::from_vec` (`Some` allocates a heap RC-promoted `Array[T, N]`; `None` allocates nothing); and `slice::len`, `slice::is_empty`, `slice::get`, `slice::slice`, `slice::to_vec`.
  - **Built-in `String` & `ParseError` operations (`std::string`, `stdlib/string.gob`):** `string::parse[T: Parse]`, `string::parse_radix[T: ParseRadix]`, `string::with_capacity`, `string::append`, `string::push_char`, `string::from_bytes`, `string::from_chars`, `string::bytes`, `string::chars`, `string::lines`, `string::split` (traps if `sep == ""`), `string::split_once`, `string::split_whitespace`, `string::strip_prefix`, `string::strip_suffix`, `string::trim`, `string::trim_start`, `string::trim_end`, `string::contains`, `string::starts_with`, `string::ends_with`, `string::replace`, `string::join` (pre-sized FBIP join on `Vec[String]`, also via ADL `parts.join(sep)`), `string::len`, `string::concat`, `string::eq`; plus `ParseError` and `ParseError::to_error(err: ParseError) -> Error` (all receiver operations also work via Controlled First-Argument ADL).
  - **Closed built-in traits:** `Eq`, `Ord` (`Ord::cmp`, `Ord::max`, `Ord::min`, `Ord::clamp`), `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath` (plus derive-only `Discriminant` on `enum` and `CRepr` on `type`).
  - **Error, formatting, length, arithmetic & traversal/collection primitives (type-directed static dispatch):** `Failed` (`Failed::fail` / `Failed::raise`, `Failed::catch` / `catch`), `ErrorKind` (`NotFound`, `PermissionDenied`, `AlreadyExists`, `InvalidInput`, `InvalidData`, `UnexpectedEof`, `TimedOut`, `Interrupted`, `Unsupported`, `Io`, `Other`), `Error` (`error::new`, `error::other`), `Result::map_err`, `Result::or_fail`, `get_or`, `get_or_else`, `and_then` (statically dispatched for `Option[T]` and `Result[T, E]`; `unwrap_or` / `unwrap_or_else` are removed), `to_string` (dispatched for `Show` types), `len`, `is_empty`, `saturating_sub`, `collect`, `each`, `eachb`, `fold`, `foldb`, `scan`, `scanb`, `converge`, `event_loop`, `map`, `filter`, `filter_map`, `flat_map`, `flatten`, `step_by`, `chain`, `zip`, `zip_with_index` (yields `(T, usize)`; `enumerate` is removed), `windows`, `chunks`, `take`, `take_while`, `drop`, `drop_while`, `skip_while`, `rev`, `sum`, `product`, `max`, `min`, `count`, `any`, `all`, `find`, `find_map`, `position`, `nth`.
  - **Qualified I/O effects, types, minimal stdio & aliases (`std::io`, `stdlib/io.gob`):** `Console` (`Console::println`, `Console::print`, `Console::eprint`, `Console::eprintln`, `Console::read_line`), `Fs` (Rust `std::fs`-aligned file & directory operations including `metadata`, `append`, `append_string`), `FileType`, `IoError` (`kind: ErrorKind, message: String`), `Metadata` (`file_type: FileType, len: u64, modified_ms: Option[i64]`), `DirEntry` (`path`, `file_name`, `file_type`), `Io` (`effect Io = Console + Fs;`), module-only helpers `io::to_error`, `io::is_file`, `io::is_dir`, and delegating stdio helpers `print`, `println`, `eprint`, `eprintln` (all `with(Console)`, delegating to `Console::*`, re-exported directly in Prelude, and also callable qualified as `io::print` / `io::println` / `io::eprint` / `io::eprintln`).

---

## 4. Canonical Forms: Parameters, Entrypoint (`main`), and Unit Tests (`test`)

### 4.1 Empty Parameter & Unit Return Canonicalization

Zero-argument functions conceptually have argument type `()`, but syntax is canonicalized to remove ambiguity:

| Construct           | Canonical Form                                                | Disallowed (`E0111_NON_CANONICAL_UNIT_PARAM`, etc.)                                                             |
| :------------------ | :------------------------------------------------------------ | :-------------------------------------------------------------------------------------------------------------- |
| Function decl       | `fn foo() -> T { ... }` / `fn bar() { ... }`                  | `fn foo(_: ()) -> T`, `fn bar() -> () { ... }` (`E0114_NON_CANONICAL_UNIT_RETURN`)                              |
| Function call       | `foo()`                                                       | `foo(())` (except passing `()` as a generic type argument `T = ()`)                                             |
| 0-arg lambda        | `\|\| expr` / `\|\| { ... }`                                  | `\|()\| expr` / `{ -> expr }` (`E0109`)                                                                         |
| Unit return decl    | `fn log(msg: String) with(Console)`                           | `fn log(msg: String) -> () with(Console)` (`E0114_NON_CANONICAL_UNIT_RETURN`)                                   |
| Function type       | `cb: fn(i64) -> ()`                                           | `cb: fn(i64)` (`-> ()` is required in function types)                                                           |
| Param destructuring | `fn dot((x1, y1): (f64, f64))` / `\|(acc, a, b), _\| { ... }` | `fn bad((x1: f64, y1: f64))` (`E0109`), `fn bad(Some(x): Option[i64])` (`E0115_REFUTABLE_PARAM_PATTERN`) |

- **Parameter tuple destructuring desugaring:** In top-level `fn` and `|params| body` lambdas, parameter positions accept only irrefutable patterns (identifiers, `_`, and tuple patterns including nested or 1-element `(x,)`), with type annotations written once outside the tuple pattern. The parser desugars them into a fresh parameter (`__param0`, etc.) plus a leading `let <pattern> = __param0;` in the body. Refutable patterns (`enum` variants, literals) trigger `E0115_REFUTABLE_PARAM_PATTERN`.

### 4.2 Program Entrypoint (`main`) and Exit Codes

- `main` MUST be `fn main()` or `fn main() with(...)` (no parameters, Unit return; `fn main() -> i64` is forbidden).
- Normal return exits with code `0`; unhandled `with(Failed[E])` prints the error to `stderr` and exits with code `1`; `Sys::exit(code: i32) -> ! with(Sys)` (`use std::sys::Sys;`) exits immediately with `code` (identical on `--target wasi` and `--target native`).

### 4.3 In-File Unit Tests (`test`)

- Top-level `test "description" { ... }` blocks can access private functions and types in the same file.
- `test` blocks are always type-checked during normal builds (`gob build` / `gob run`), eliminated by Reachability DCE from production binaries, and executed by `gob test`.

---

## 5. Operator Precedence and Associativity

| Precedence (High→Low) | Category       | Operators                                                                             | Associativity       |
| :-------------------: | :------------- | :------------------------------------------------------------------------------------ | :------------------ |
|           1           | Postfix        | call `f(...)`, field/path `.x`, tuple index `.0`, index `a[i]`, try `expr?`           | Left                |
|           2           | Unary prefix   | `-` (forbidden on unsigned types), `!` (`bool` only), `~` (integer bitwise NOT)       | Right               |
|           3           | Multiplicative | `*`, `/`, `%`                                                                         | Left                |
|           4           | Additive       | `+`, `-`                                                                              | Left                |
|           5           | Shift          | `<<`, `>>` (arithmetic for signed, logical for unsigned with `rhs & (W - 1)` masking) | Left                |
|           6           | Bitwise AND    | `&`                                                                                   | Left                |
|           7           | Bitwise XOR    | `^`                                                                                   | Left                |
|           8           | Bitwise OR     | `\|`                                                                                  | Left                |
|           9           | Comparison     | `==`, `!=`, `<`, `<=`, `>`, `>=` (e.g., `n & 1 == 0` parses as `(n & 1) == 0`)        | **Non-associative** |
|          10           | Logical AND    | `&&`                                                                                  | Left                |
|          11           | Logical OR     | `\|\|`                                                                                | Left                |
|          12           | Range          | `..`, `..=` (including postfix `a..`)                                                 | **Non-associative** |

---

## 6. Complete EBNF Grammar

```ebnf
program         = [ shebang ] { use_decl } { item } EOF ;
shebang         = '#!' { any_char_except_lf } ( '\n' | EOF ) ;

item            = [ doc_comments ] ( fn_decl | builtin_fn_decl | const_decl | type_decl | enum_decl | effect_decl )
                | test_decl ;

- **Module constant declaration (`const`):**
  ```ebnf
  const_decl      = 'const' ident ':' type_expr '=' expr ';' ;
  ```
  (Top-level `let` is removed: `E0109_FORBIDDEN_CONSTRUCT`. `const` requires an explicit `: Type` annotation, allows pure expressions including constructors/calls, forbids effects/cycles/shadowing, and is only allowed at module scope / inside `mod { ... }`.)

(* Built-in unit test *)
test_decl       = 'test' string_lit block_expr ;

(* Import *)
use_decl        = 'use' path_segment { '::' path_segment }
                  [ '::' '{' use_item_list '}' | 'as' pascal_ident ] ';' ;
path_segment    = snake_ident | pascal_ident ;
use_item_list   = use_item { ',' use_item } [ ',' ] ;
use_item        = 'self' | path_segment ;  (* 'self' is contextual only inside '{...}' *)

(* Function declaration: omit `-> ()` for unit return (`-> ()` is E0114); omit with(...) if pure; empty with() is forbidden *)
fn_decl         = 'fn' snake_ident [ generic_params ] '(' [ param_list ] ')'
                  [ '->' non_unit_type_expr ]
                  [ effect_clause ]
                  { contract_clause }
                  block_expr ;
builtin_fn_decl = 'builtin' 'fn' snake_ident [ generic_params ] '(' [ param_list ] ')'
                  [ '->' non_unit_type_expr ]
                  [ effect_clause ]
                  ';' ;
fn_sig          = 'fn' snake_ident [ generic_params ] '(' [ param_list ] ')'
                  [ '->' non_unit_type_expr ]
                  [ effect_clause ] ;

effect_clause   = 'with' '(' effect_ref { ',' effect_ref } [ ',' ] ')' ;
effect_ref      = pascal_ident [ type_args ] ;
contract_clause = ( 'requires' | 'ensures' ) expr ;

(* Record = named product tuple with optional defaults *)
type_decl       = 'type' pascal_ident [ generic_params ] '='
                  '(' [ field_decl_list ] ')'
                  [ derive_clause ] ';' ;
field_decl_list = field_decl { ',' field_decl } [ ',' ] ;
field_decl      = snake_ident ':' type_expr [ '=' expr ] ;
derive_clause   = 'derive' '(' pascal_ident { ',' pascal_ident } [ ',' ] ')' ;

(* Enum = sum type with tuple-style variants *)
enum_decl       = 'enum' pascal_ident [ generic_params ] [ derive_clause ]
                  '{' [ variant_list ] '}' ;
variant_list    = variant_decl { ',' variant_decl } [ ',' ] ;
variant_decl    = pascal_ident [ '(' [ variant_field_list ] ')' ] ;
variant_field   = snake_ident ':' type_expr | type_expr ;

(* Effect and effect alias; `pub` is accepted syntactically on user `fn`/`type`/`enum`/`const`/`effect` (ignored on `effect`), forbidden on `mod`, `impl`, and in `stdlib/*.gob` *)
effect_decl     = [ 'pub' ] 'effect' pascal_ident [ generic_params ] '{' { fn_sig ';' } '}'
                | [ 'pub' ] 'effect' pascal_ident '=' effect_ref '+' effect_ref { '+' effect_ref } ';' ;

(* Type expressions *)
type_expr       = '(' ')'
                | '!'
                | '(' type_expr ',' type_expr { ',' type_expr } [ ',' ] ')'
                | 'fn' '(' [ type_list ] ')' '->' type_expr [ effect_clause ]
                | prim_type
                | [ snake_ident '::' { snake_ident '::' } ] pascal_ident [ type_args ] ;
prim_type       = 'i32' | 'i64' | 'u8' | 'u16' | 'u32' | 'u64' | 'usize'
                | 'f32' | 'f64' | 'bool' | 'char' | 'String' ;
type_args       = '[' type_arg { ',' type_arg } [ ',' ] ']' ;
type_arg        = type_expr | int_lit ;       (* includes constant length N in Array[T, N] *)

(* Blocks and statements *)
block_expr      = '{' { stmt } [ expr ] '}' ;
stmt            = let_stmt | guard_stmt | local_fn_stmt | expr ';' ;
let_stmt        = 'let' pattern [ ':' type_expr ] '=' expr ';' ;
guard_stmt      = 'guard' expr ';' ;
local_fn_stmt   = fn_decl ;                     (* non-capturing, no `pub`, no generic params yet; no `;` required *)

(* Expressions *)
expr            = range_expr ;
range_expr      = or_expr [ '..=' or_expr | '..' [ or_expr ] ] ;
or_expr         = and_expr { '||' and_expr } ;
and_expr        = cmp_expr { '&&' cmp_expr } ;
cmp_expr        = bitor_expr [ ( '==' | '!=' | '<' | '<=' | '>' | '>=' ) bitor_expr ] ;
bitor_expr      = bitxor_expr { '|' bitxor_expr } ;
bitxor_expr     = bitand_expr { '^' bitand_expr } ;
bitand_expr     = shift_expr { '&' shift_expr } ;
shift_expr      = add_expr { ( '<<' | '>>' ) add_expr } ;
add_expr        = mul_expr { ( '+' | '-' ) mul_expr } ;
mul_expr        = unary_expr { ( '*' | '/' | '%' ) unary_expr } ;
unary_expr      = ( '-' | '!' | '~' ) unary_expr | postfix_expr ;

postfix_expr    = primary_expr { postfix_op } ;
postfix_op      = [ type_args ] '(' [ arg_list ] ')'  (* type_args valid only on ident, Type::func, or mod::func / a::b::func / expr.fn paths *)
                | '.' snake_ident
                | '.' '(' static_path ')' [ type_args ] '(' [ arg_list ] ')'  (* parenthesized Koka dot-call *)
                | '.' int_lit
                | '[' expr ']'
                | '?' ;

lambda_expr     = ( '||' | '|' [ lambda_param { ',' lambda_param } [ ',' ] ] '|' )
                  [ '->' type_expr ]
                  ( block_expr | expr ) ;
lambda_param    = irrefutable_param_pattern [ ':' type_expr ] ;

primary_expr    = int_lit | float_lit | char_lit | byte_lit | bool_lit | string_lit | hole_expr
                | conv_expr
                | lambda_expr
                | '(' ')' | '(' expr ')' | '(' expr ',' [ arg_list ] ')'
                | '[' [ arg_list ] ']'
                | pascal_path_expr
                | if_expr | match_expr | handle_expr | block_expr
                | snake_ident ;

conv_expr        = ( 'bitcast' | 'retag' | 'widen' | 'narrow' ) '[' type_expr ']' '(' [ expr ] ')' ;
call_arg         = [ snake_ident ':' ] expr ;
call_arg_list    = call_arg { ',' call_arg } [ ',' ] ;
static_path_expr = ident { '::' ident } [ [ type_args ] '(' [ call_arg_list ] ')' ] ;

if_expr         = 'if' expr block_expr 'else' ( if_expr | block_expr ) ;
match_expr      = 'match' expr '{' [ match_arm { ',' match_arm } [ ',' ] ] '}' ;
match_arm       = pattern [ 'if' expr ] '->' expr ;
handle_expr     = 'handle' expr '{' [ handler_arm { ',' handler_arm } [ ',' ] ] '}' ;
handler_arm     = pascal_ident [ type_args ] '::' snake_ident '(' [ ident_list ] ')' '->' expr ;

(* Patterns *)
pattern         = '_' | int_lit | '-' int_lit | char_lit | byte_lit | bool_lit | string_lit
                | '(' ')' | '(' pattern ',' [ pattern_list ] ')'
                | ident [ '::' ident ] [ '(' [ pattern_list ] ')' ] ;  (* case-independent; unit variants vs shadowing vs binding resolved in typeck *)
```

---

## 7. Desugaring Rules

### 7.1 Koka-Style Dot-Call Sugar (`.` and `.(mod::fn)`)

Instead of OOP method syntax (`impl Type { fn ... }`) or a separate pipeline operator (`|>`, removed and rejected with `E0109_FORBIDDEN_CONSTRUCT`), Gobln unifies method-like chaining on Koka-style dot calls:

- **Koka-style dot calls (`.`):**
  - When `expr` is not a module namespace and not a PascalCase Effect/Enum name (and has no function-typed record field of the same name):
    - `expr.ident()` → `ident(expr)`
    - `expr.ident(a, b)` → `ident(expr, a, b)`
    - `expr.ident[T1, T2](a)` → `ident[T1, T2](expr, a)`
    - `x.filter(|y| y > 0).fold(0, |acc, y| acc + y)` → `fold(filter(x, |y| y > 0), 0, |acc, y| acc + y)`
  - Wrap range, binary, or unary receivers in parentheses: `(0..10).map(|x| x * 2)`, `(0..).take(5)`, `(a + b).f()`.
  - Parenthesized qualified dot calls: `expr.(mod::fn)(a)` → `mod::fn(expr, a)` and `expr.(mod::fn)[T](a)` → `mod::fn[T](expr, a)`.
  - Unparenthesized `expr.mod::fn(a)` is rejected with `E0109_FORBIDDEN_CONSTRUCT` (hint: `expr.(mod::fn)(args)` or `mod::fn(expr, args)`).
  - Integer literals followed immediately by `.` and an identifier or `(` lex as dot calls (`5.add(3)`, `12.(math::gcd)(18)`), while trailing-dot float literals (`0.`) remain `E0103_INVALID_LITERAL`.

### 7.2 Rust-Style Lambdas, `guard`, and the 6 Iteration Functions

- Lambdas are passed directly as arguments inside `(...)` (e.g., `collect(xs, |x| ...)`, `fold(xs, 0, |acc, x| acc + x)`, `transaction(|| { ... })`). Trailing blocks and `{ x -> ... }` are forbidden.
- `guard cond; rest` is valid only inside permitted traversal lambdas (`collect`, `fold`, or `Option`-returning blocks):
  - `collect`: `if cond { Some(rest) } else { None }`
  - `fold`: `if cond { rest } else { acc }`
- Iteration is standardized around 6 functions: full-traversal `each`, `fold`, `scan` and short-circuiting `eachb`, `foldb`, `scanb`, plus `unfold`:
  - `each(xs, |x| ...)` / `eachb(xs, |x| Continue(()) | Stop(()))`
  - `fold(xs, init, |acc, x| next_acc)` / `foldb(xs, init, |acc, x| Continue(next) | Stop(final))`
  - `scan(xs, init, |state, x| next_state)` / `scanb(xs, init, |state, x| Continue(next) | Stop(last_state))` — lazy **fused recipes** emitting `next_state` after each step (Rust `scan` order; does not emit `init` before step 0; empty input yields empty; `scanb` emits `last_state` on `Stop(last_state)` before terminating). Append `.collect()` to materialize into `Vec[State]`.
  - `unfold(seed, |state| Some((item, next_state)) | None)` — lazy `MayTerminate` fused source (single canonical API; no `unfold_forever`).
  - **Affine local recipe bindings:** A fused recipe may be bound to a single-use immutable local `let` variable (e.g., `let triangles = (1..).scan(0, |acc, k| acc + k); let ans = triangles.find(...);`) and consumed at most once in the same scope; there are no first-class `Stream` or `Iterator` types.

### 7.3 String Interpolation and FBIP String Construction

- `"Prefix {a} mid {b}"` (with `{{`/`}}` or `\{`/`\}` escaping literal braces, and normal unescaped quotes inside `{expr}` such as `"{string::join(xs, "\n")}"`) requires `Show` on each interpolated expression and lowers to sequential appends into a single output `String` buffer to avoid intermediate `String` allocations.
- There is no `StringBuilder`; `string::with_capacity(cap)`, `string::append(s, other)`, `string::push_char(s, ch)`, and `string::join(xs, sep)` build strings in `O(N)` via FBIP (`rc == 1` in-place growth).

---

## 8. Machine-Readable Diagnostics (`--error-format=json`)

| Prefix  | Domain                                        | Examples                                                                                                                                                                                                                                                                                                                           |
| :------ | :-------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `E01xx` | Lexing & syntax                               | `E0101_UNEXPECTED_TOKEN`, `E0103_INVALID_LITERAL`, `E0106_INVALID_GUARD_CONTEXT`, `E0107_CHAINED_COMPARISON`, `E0109_FORBIDDEN_CONSTRUCT`, `E0110_EMPTY_EFFECT_CLAUSE`, `E0111_NON_CANONICAL_UNIT_PARAM`, `E0112_MISPLACED_DOC_COMMENT`, `E0113_MISPLACED_USE`, `E0114_NON_CANONICAL_UNIT_RETURN`, `E0115_REFUTABLE_PARAM_PATTERN` |
| `E02xx` | Name resolution, types, conversions & effects | `E0201_EFFECT_MISMATCH`, `E0202_TYPE_MISMATCH`, `E0203_UNDEFINED_SYMBOL`, `E0204_DUPLICATE_DEFINITION`, `E0205_NON_EXHAUSTIVE_MATCH`, `E0206_ARITY_MISMATCH`, `E0207_INVALID_FIELD`, `E0208_INVALID_OPERATION`, `E0209_INVALID_CONVERSION`                                                                                         |
| `E03xx` | Built-in trait bounds & custom `impl`         | `E0303_UNSATISFIED_TRAIT_BOUND`, `E0304_ORPHAN_IMPL`, `E0305_NON_DERIVABLE_TRAIT`, `E0306_BUILTIN_IMPL_TARGET`                                                                                                                                                                                                                     |
| `E04xx` | Totality & contracts                          | `E0401_NON_TERMINATING_RECURSION`, `E0402_IMPURE_CONTRACT`                                                                                                                                                                                                                                                                         |
| `E05xx` | Typed holes                                   | `E0501_TYPED_HOLE` (emits `expected` and in-scope matching `suggestions` in JSON)                                                                                                                                                                                                                                                  |
