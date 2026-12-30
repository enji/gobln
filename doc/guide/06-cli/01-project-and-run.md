# Project and Run

## Project commands

| Command                              | Purpose                                                                                                                   |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------- |
| `gob new <NAME>`                     | Create `<NAME>/` with `gob.toml`, `src/main.gob`, `.gitignore`, and `doc/ai/gobln-*.md`                                   |
| `gob init [--name <NAME>] [--force]` | Initialize the current directory as a project; `--force` never overwrites `src/main.gob`                                  |
| `gob check [INPUT]`                  | Parse and type-check a file or project without emitting a binary                                                          |
| `gob build [INPUT]`                  | Compile for the resolved target (`llvm` by default)                                                                       |
| `gob run`                            | Compile and execute the current project                                                                                   |
| `gob test [PATH]`                    | Run in-file `test "..." { ... }` blocks                                                                                   |
| `gob exec <FILE>`                    | Execute a single `.gob` file or a prebuilt `.wasm`/`.cwasm` artifact (see [Exec and Artifacts](02-exec-and-artifacts.md)) |

`gob check`, `gob build`, `gob run`, `gob exec`, and `gob test` all accept `--error-format human|json`.

## `gob.toml`

```toml
[package]
name = "hello"
version = "0.1.0"
edition = "2026"

[build]
# Explicit default target: "llvm" (native) or "wasi" (WASI .wasm + gobln_host)
target = "llvm"
```

Supported keys:

- `[package]`: `name`, `version`, `edition`.
- `[build]`: `target` — `llvm` / `native` (default) or `wasi` / `web`.
- `[ffi]`: `links`, `search_paths`, `c_sources` (native linking inputs; they also participate in the native cache key).

Unknown keys are rejected with a clear error. The project root is the nearest ancestor directory containing `gob.toml`; the entry point is `src/main.gob`.

## Target resolution

Targets are `llvm` (accepted alias: `native`), `wasi`, and `web`. Resolution precedence for `gob build`, `gob run`, `gob exec` on `.gob` sources, and `gob test`:

1. `--target <llvm|native|wasi|web>` on the command line.
2. `[build].target` in the nearest ancestor `gob.toml`.
3. Built-in default `llvm` (`native`).

`web` is compile-only for `gob build`; `gob run` and `gob test` execute `llvm`/`native` and `wasi` directly (a `gob test --target web` request is rejected).

## `gob build`

```sh
gob build                      # project: target/<pkg> (llvm) or target/<pkg>.wasm (wasi/web)
gob build --target wasi        # build the WASI .wasm artifact
gob build src/app.gob -o app   # explicit input and output
gob build --emit-ir            # print lowered Typed IR to stdout
gob build --emit-llvm          # print optimized LLVM IR (native only)
gob build --reactor --export run   # emit a Core Wasm Reactor module (no fn main required)
```

- Output defaults: `target/<package-name>` for `llvm`/`native`, `target/<package-name>.wasm` for `wasi`/`web` in a project; `<input-stem>` or `<input-stem>.wasm` next to a standalone `.gob` file.
- `--reactor` requires `wasi` or `web` and emits a module that does not require `fn main()`; `--export` names the monomorphic functions to export.

## `gob run`

`gob run` is the project-level command. It prefers `gob.toml` + `src/main.gob` in the current directory or nearest ancestor and honors `[build].target`:

```sh
gob run                        # project, resolved target (default llvm)
gob run --target wasi          # project via WASI with gobln_host
gob run --no-cache             # bypass the source-hash artifact cache
gob run -- arg1 arg2           # forward arguments to Sys::args()
```

Both `llvm` and `wasi` targets are executed through the embedded runner; on WASI, the `gobln_host` imports provide filesystem, clock sleep, and subprocess access.

> **Single-file execution:** passing a file to `gob run` is a deprecated compatibility alias.
> It prints a warning to `stderr` and delegates to `gob exec`:
>
> ```text
> warning: `gob run <file>` is deprecated for single-file execution; use `gob exec <file>` instead.
> ```
>
> Use `gob exec` for scripts and prebuilt artifacts.

## `gob test`

```gobln
use std::testing::{assert, assert_eq};

fn add(a: i64, b: i64) -> i64 {
  a + b
}

test "add" {
  assert_eq(add(2, 3), 5);
}
```

```sh
gob test            # run tests in the project (or current directory)
gob test src/       # recurse a directory
gob test --target wasi
```

`test "description" { ... }` blocks are top-level, can access private items in the same file, are always type-checked during normal builds, and are stripped from production binaries by reachability analysis.

## Exit codes

- Normal `main` return exits `0`.
- An unhandled `with(Failed[E])` prints the error to `stderr` and exits `1`.
- `Sys::exit(code: i32)` exits immediately with `code` on both WASI and native.
