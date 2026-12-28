# Gobln

[spec](spec/) · [doc/ai](doc/ai/) · [tree-sitter-gobln](https://github.com/enji/tree-sitter-gobln)

Gobln (Gobln's Language) is a performance-oriented, pure functional programming language (v0.1.0; early stage, breaking changes expected).

- Heavily influenced by languages such as Rust and Koka.
- Targets both LLVM (native) and WebAssembly.
- Uses algebraic effects to explicitly track and separate side effects from pure code.
- Achieves efficient in-place updates through Perceus / FBIP reference counting.
- Prunes unnecessary computation with advanced loop fusion and short-circuit traversal primitives.
- Supports AI-assisted development through low-entropy design and built-in CLI commands (such as `gob query` and `gob doc`).

## Quick Start

Requires a Rust toolchain (Cargo) and LLVM.

```sh
git clone [https://github.com/enji/gobln.git](https://github.com/enji/gobln.git)
cd gobln
cargo install --path crates/gobln-cli
```

## Minimal Usage

```sh
gob new your-project
cd your-project
gob run
```

Run `gob -h` for more commands and options.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
