# Modules and Imports

## Module layout

Every `.gob` file is a module. Its canonical path comes from its directory location: `stdlib/collections/map.gob` is `std::collections::map`, and `src/app.gob` in a project is `app`.

Inline modules are declared with `mod`:

```gobln
mod helper {
  fn double(x: i64) -> i64 {
    x * 2
  }
}
```

- `mod` names are lowercase `snake_case`; `PascalCase` fails with `E0101_UNEXPECTED_TOKEN`.
- Module declarations carry no visibility modifier; inline module items follow the `_` prefix convention described below.
- Inline modules lexically inherit the enclosing module's Prelude, `use` imports, types, and functions; inner declarations shadow without leaking outward.
- An external file `<stem>/helper.gob` next to `<stem>.gob` is the file-based form. Declaring both an inline `mod helper` and `<stem>/helper.gob` is `E0204_DUPLICATE_DEFINITION`.

## `use` imports

```gobln
use std::io;                                  // qualified: io::println("hi")
use std::io::{Console, Fs};                   // selective
use std::collections::map::Map as Dict;       // alias
use std::collections::bitset::{self, BitSet}; // `self` binds the leaf module too
```

- Imports must be at the top of the file or the top of a `mod` block; `use` after another declaration is `E0113_MISPLACED_USE`.
- Wildcard imports (`use std::collections::vec::*;`) are forbidden (`E0109_FORBIDDEN_CONSTRUCT`).
- Unknown modules or items fail with `E0203_UNDEFINED_SYMBOL`.
- `use` is mandatory for local modules: `foo::bar::baz()` without `use foo;` fails with `E0203_UNDEFINED_SYMBOL` plus a `use` hint.

## `std::` direct paths

The `std` root is reserved (`let std`, `fn std`, `use ... as std` fail with `E0204_DUPLICATE_DEFINITION`). Full paths under `std::` work without a `use` statement in expressions, calls, constants, parenthesized dot-calls, traversal callbacks, type annotations, effect rows, and enum patterns:

```gobln
let r = 16.0.(std::math::sqrt)();
let pq = std::collections::priority_queue::new[i64]();
let xs = [4.0, 25.0].map(std::math::sqrt);
```

Short prefixes (`math::sqrt`, `vec::new`) and unqualified names (`sqrt`, `PriorityQueue`) still require `use std::...`. Standard effect names used in `with(...)` (such as `Console`, `Fs`, `Shell`, `Sys`) resolve through the standard library automatically; `use` remains idiomatic when calling several items from one module.

## Visibility by convention

Gobln has no visibility keywords (`pub`, `priv`, and similar modifiers are not part of the language). Visibility is expressed by naming convention:

- Any top-level declaration whose name does not start with `_` is public API for other modules.
- Prefix a module-private helper with a single leading underscore, for example `fn _helper(x: i64) -> i64` or `fn _slice_bytes(...)`.
- `_`-prefixed items are excluded from cross-module lookup and first-argument ADL; `test "..." { ... }` blocks in the same file can still access them.
- The standard library follows the same rule: declarations without a leading `_` are public, and `_`-prefixed helpers stay internal.

## The implicit Prelude

`stdlib/prelude.gob` re-exports 70 symbols automatically into every module without `use`: the compiler built-ins (`Option`, `Result`, `Step`, `Some`, `None`, `Ok`, `Err`, `Continue`, `Stop`, `Array`/`array`, `Vec`/`vec`, `Slice`, `RangeFrom`), the closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath`), and a curated set of types and functions from `std::io`, `std::iter`, `std::string`, `std::shell`, `std::error`, `std::path`, `std::async`, and `std::testing`.

Prelude imports are explicit re-exports with `use std::...;`; there is no wildcard. Everything else — `std::math`, `std::bigint`, `std::regex`, `std::float`, `std::hasher`, `std::html`, `std::ffi`, `std::sys`, `std::sort`, `std::cmdopt`, and the non-Prelude collections — requires `use` or a full `std::...` path.

See [Prelude and Overview](../05-stdlib/01-prelude-and-overview.md) for the complete symbol list.
