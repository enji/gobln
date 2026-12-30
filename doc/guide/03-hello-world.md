# Hello, World!

## Creating a project

```sh
gob new hello
cd hello
```

`gob new <name>` creates a directory containing:

```text
gob.toml
.gitignore
src/main.gob
AGENTS.md
doc/ai/gobln-cautions.md
doc/ai/gobln-language.md
doc/ai/gobln-stdlib.md
doc/ai/gobln-idioms.md
doc/ai/gobln-coding-standard.md
```

`gob init [--name <NAME>] [--force]` initializes the current directory instead. `--force` overwrites `gob.toml` and the AI docs but never `src/main.gob`.

The generated `gob.toml` contains:

```toml
[package]
name = "hello"
version = "0.1.0"
edition = "2026"

[build]
target = "llvm"
```

## The first program

`src/main.gob` is:

```gobln
fn main() with(Console) {
  Console::println("Hello, gobln!");
}
```

`with(Console)` declares the effect used by `Console::println`. The Prelude also provides the shorthand `println("Hello, gobln!")` with effect `with(Console)`.

## Checking and running

```sh
gob check                # parse and type-check without emitting a binary
gob run                  # compile and execute the project
gob build                # build a native binary at target/hello
```

`gob run` resolves the project through `gob.toml` and honors `[build].target` (default `llvm`). To run on WASI instead:

```sh
gob run --target wasi
```

## String interpolation and variables

Bindings are immutable and inferred when the type is unambiguous:

```gobln
fn main() with(Console) {
  let name = "Gobln";
  let version: u32 = 1u32;
  let ready = true;
  Console::println("{name} v{version} (ready={ready})");
}
```

`{expr}` interpolation requires `Show` on the interpolated expression. To take a value from the user:

```gobln
fn main() with(Console) {
  Console::print("Your name: ");
  let name = Console::read_line();
  Console::println("Hello, {name}!");
}
```

## Adding a test

In-file tests are top-level `test "..." { ... }` blocks and run with `gob test`:

```gobln
use std::testing::{assert, assert_eq};

fn add(a: i64, b: i64) -> i64 {
  a + b
}

test "add" {
  assert_eq(add(2, 3), 5);
}
```

Test blocks are type-checked on every build and stripped from production binaries by reachability analysis.

## Next steps

- [Syntax and Comments](04-language/01-syntax-and-comments.md) — the lexical rules.
- [Project and Run](06-cli/01-project-and-run.md) — the full `gob run` / `gob build` workflow.
- [Algebraic Effects and Handlers](04-language/06-effects.md) — `with(...)` and `handle`.
