# Gobln

[spec](spec/) · [doc/ai](doc/ai/) · [tree-sitter-gobln](https://github.com/enji/tree-sitter-gobln)

Gobln (Gobln's Language) is a performance-oriented, pure functional programming language (v0.1.2; early stage, breaking changes expected).

- Heavily influenced by languages such as Rust and Koka.
- Targets both LLVM (native) and WebAssembly.
- Uses algebraic effects to explicitly track and separate side effects from pure code.
- Achieves efficient in-place updates through Perceus / FBIP reference counting.
- Prunes unnecessary computation with advanced loop fusion and short-circuit traversal primitives.
- Supports AI-assisted development through low-entropy design and built-in CLI commands (such as `gob query` and `gob doc`).

## Quick Start

Requires a Rust toolchain (Cargo) and LLVM (`opt`, `llc`, `clang`; LLVM 23 is recommended).

```sh
git clone [https://github.com/enji/gobln.git](https://github.com/enji/gobln.git)
cd gobln

cargo build --release -p gobln-runtime
cargo build --release -p gobln-rt-bigint
cargo build --release -p gobln-rt-regex
cargo build --release -p gobln-cli --bin gob

cargo install --path crates/gobln-cli --force
gob --version
```

> **Note:** Keep the cloned directory intact. Native builds resolve `libgobln_runtime.a`, `libgobln_rt_bigint.a`, and `libgobln_rt_regex.a` from `<repo>/target/release/` unless overridden via `GOBLN_RUNTIME_LIB`, `GOBLN_RT_BIGINT_LIB`, or `GOBLN_RT_REGEX_LIB`. If `gob` is not found, add `$HOME/.cargo/bin` to your `PATH`.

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
