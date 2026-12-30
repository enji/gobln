# Functions and Calls

## Declaring functions

```gobln
fn add(a: i64, b: i64) -> i64 {
  a + b
}

fn log(msg: String) with(Console) {
  Console::println(msg)
}
```

- Unit return is omitted: write `fn log(msg: String) with(Console)`, not `-> ()` (`E0114_NON_CANONICAL_UNIT_RETURN`).
- Zero-argument functions are declared `fn now() -> i64` and called `now()`; `fn now(_: ())` and `now(())` are non-canonical (`E0111_NON_CANONICAL_UNIT_PARAM`).
- `main` must be `fn main()` or `fn main() with(...)` with no parameters and unit return.
- `requires cond` and `ensures cond` contract clauses may follow the `with(...)` clause (contract expressions must be pure; no trailing semicolon).
- Local `fn` declarations are allowed inside blocks; they are pure unless they declare `with(...)` and do not take generic parameters.

## Static paths (`::`) versus value operations (`.`)

- `::` is the only static-path separator: `std::io::Fs`, `Shell::open`, `ErrorKind::NotFound`, `Ordering::Less`, `mod::func()`.
- `.` is for value operations: field access (`p.x`), tuple index (`.0`), and dot-call sugar.
- Static `.` paths such as `math.sqrt` or `Shell.open` fail with `E0109_FORBIDDEN_CONSTRUCT`.

### Builders use static paths; value operations use dot calls

Reserve `module::fn(...)` and `Type::fn(...)` primarily for **constructors, builders, and effect operations** that create or launch a value:

- Collections and wrappers: `vec::new[i64]()`, `vec::with_capacity[i64](8usize)`, `map::new[String, i64]()`, `path::new("src/main.gob")`, `regex::compile("[0-9]+")`, `string::with_capacity(0usize)`, `string::from_bytes(bs)`.
- Effects and subprocesses: `Fs::write_string("notes.txt", "hi")`, `Console::println(msg)`, `Shell::open(program, args, opts)`, `Sys::args()`.
- Builder chains: `std::shell::default_options()`, `cmdopt::command("app")`, `cmdopt::flag("verbose")`, `error::new(kind, message)`, `hasher::new()`.

Prefer **method-call syntax** for operations on an existing value once you have a receiver:

```gobln
let xs = vec::new[i64]().push(1).push(2);
let n = xs.len();
let first = xs.get(0usize);
let text = "  hello  ".trim();
let parts = text.split(",");
let joined = parts.join(", ");
let p = path::new("src").join("main.gob").file_name();
```

Dot-call sugar resolves `value.method(args)` to a public first-argument function in the receiver's defining module (Controlled First-Argument ADL). It works for `xs.get(i)`, `xs.slice(start, end)`, `xs.push(x)`, `s.trim()`, `s.parse[i64]()`, `p.parent()`, `re.is_match(text)`, and builder results such as `cmd.add_flag(f).parse_argv(argv)`.

Keep the qualified call for constructors, effect operations, and names that would collide with the Prelude:

- `regex::find(re, text)` because Prelude `find` is the traversal consumer.
- `io::is_file(path)` and `io::is_dir(path)` because the receiver is a `Path`/`String`, not an `IoError`.
- `math::sqrt(x)` and the other `std::math` functions.
- `cmdopt::run(cmd)` and `cmdopt::unwrap_or_exit(cmd, res)` for the effectful CLI runner.

## Dot-call sugar and controlled ADL

`x.f(a, b)` desugars to `f(x, a, b)` when resolution finds a matching function:

1. A method-like function in the receiver's defining module or type namespace whose first parameter receives `x`.
2. Controlled first-argument ADL in the receiver's defining module (for example `String` operations from `std::string`, `Path` helpers from `std::path`, collection helpers from `std::collections::<name>`, and type-directed Prelude operations such as `get_or` and `len`).

Parenthesized qualified calls handle module-qualified functions:

```gobln
let s = 16.0.(std::math::sqrt)();
let xs = (2..6).collect();
let t = xs.map(|x| x * 2).sum();
```

There is no pipeline operator. `|>` is rejected with `E0109_FORBIDDEN_CONSTRUCT`; chain with dot calls instead. Calling `expr.std::math::sqrt()` without parentheses around the qualified name is also forbidden.

## Lambdas

Lambdas use Rust-style `|params| body` and are passed inside call parentheses:

```gobln
let doubled = xs.map(|x| x * 2);
let total = xs.fold(0, |acc, x| acc + x);
let runner = || { do_work() };
let typed = |x: i64| -> i64 { x + 1 };
```

- Zero-argument lambdas are `|| expr` or `|| { ... }` (not `|()|`).
- Legacy `{ x -> ... }` blocks and trailing-block syntax are forbidden.
- Tuple-destructuring parameters are allowed in `fn` and lambdas: `|(a, b), _| a + b`, with the type annotation written once outside the pattern (`fn dot((x1, y1): (f64, f64))`). Refutable patterns such as enum variants are rejected (`E0115_REFUTABLE_PARAM_PATTERN`).
- A lambda passed to a pure `fn(...) -> ...` type must be pure; see [Tooling and Caveats](../07-advanced/02-tooling-and-caveats.md) for a current known pitfall.

## Destructuring with `let`

`let` accepts irrefutable patterns: identifiers, `_`, and tuple patterns. Records are destructured with anonymous tuple patterns, not type-name patterns (`Config(...)` is `E0109_FORBIDDEN_CONSTRUCT`). Shadowing in the same scope is allowed; reassignment is not.

```gobln
let (x, y) = (1, 2);
let (host, port, _) = config;
```

## Generic functions and explicit type arguments

```gobln
fn parse_or[T: Parse](raw: String, fallback: T) -> T {
  raw.trim().parse[T]().get_or(fallback)
}

let n = parse_or[i64]("42", 0);
let port = "8080".parse[u16]().get_or(0u16);
```

Explicit type arguments `[T, ...]` are valid directly before a call on an identifier, a type-qualified path, or a module-qualified path.

## `return`

`return expr` and bare `return` (for unit) exit only the innermost `fn` or closure, including traversal lambdas such as `foldb`. `return` is rejected in `const` initializers and when it would cross a `handle` body or handler arm (`E0208_INVALID_OPERATION`).
