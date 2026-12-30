# Gobln

[spec](spec/) · [doc/ai](doc/ai/) · [tree-sitter-gobln](https://github.com/enji/tree-sitter-gobln)

Gobln (Gobln's Language) is a performance-oriented, pure functional programming language (v0.1.3; early stage, breaking changes expected).

- Heavily influenced by languages such as Rust and Koka.
- Targets both LLVM (native) and WebAssembly.
- Uses algebraic effects to explicitly track and separate side effects from pure code.
- Achieves efficient in-place updates through Perceus / FBIP reference counting.
- Prunes unnecessary computation with advanced loop fusion and short-circuit traversal primitives.
- Supports AI-assisted development through low-entropy design and built-in CLI commands (such as `gob query` and `gob doc`).

## Quick Start

Requires a Rust toolchain (Cargo) and LLVM (`opt`, `llc`, `clang`; LLVM 23 is recommended).

## Install

```sh
./install.sh
```

Installs the `gob` CLI via `cargo install --path crates/gobln-cli --force` and copies the native runtime static libraries to `~/.local/lib/gobln/` (override with `--prefix` or `--lib-dir`).

To build inside this repository only (without `cargo install` or writing files outside the repo):

```sh
./install.sh --local
```

This builds `./target/release/gob` and the runtime `.a` archives in `target/release/`.

## Usage

```sh
gob new hello
cd hello
gob check

gob run                            # run project using gob.toml [build].target (default: llvm)
gob run --target wasi              # run project via WASI with gobln_host
gob build                          # build native binary into target/
gob build --target wasi            # build WASI .wasm artifact into target/
gob exec target/hello.wasm         # run prebuilt .wasm with gobln_host
wasmtime target/hello.wasm         # run standalone .wasm (no gobln_host support)
gob clean                          # remove project-local target/
```

Run `gob -h` for more commands and options.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
