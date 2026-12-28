# Gobln

Gobln (`.gob`) is a statically verified, purely functional programming language designed for canonical syntax, algebraic effects, total verification, and zero-cost GC-free execution via Perceus / FBIP reference counting.

The `gob` compiler lowers `.gob` source through a Typed IR into:

- **WebAssembly / WASI** (primary target: `--target wasi`, `--target web`)
- **Native binaries via LLVM** (secondary target: `--target native`)

## Build & Quickstart

Build the `gob` CLI from this workspace:

```sh
cargo build --offline --release -p gobln-cli --bin gob
```

Core workflow:

```sh
gob new my_app
gob check my_app/src/main.gob
gob run my_app/src/main.gob              # default target: wasi
gob build --target wasi my_app/src/main.gob
gob build --target native my_app/src/main.gob
gob test my_app/src/main.gob
gob query --list                         # compact 7-column stdlib index
gob doc                                  # offline HTML docs in target/doc/
```

## Native vs WASI Host Boundary

Pure Gobln code (including `Console` I/O and `Sys::temp_dir`) compiles to standard WASI Preview 1 modules and runs on standalone `wasmtime` with zero custom imports.

`Fs::*`, `Shell::run*`, and `Clock::sleep_ms` use the 20 custom `gobln_host::*` imports provided by `gob run --target wasi`. See [`spec/draft/wasm-host-abi.md`](spec/draft/wasm-host-abi.md) for the exact host ABI contract.

## Known Limitations (v0.1.0)

- **`Shell::run_with` stdin pipe buffer:** `stdin` is written synchronously before reading child output, so payloads over ~64 KiB can block if the child process never reads `stdin`. Early child exit (`BrokenPipe`) is ignored.
- **`gob doc --check` vs `gob new`:** `gob new` scaffolds `doc/ai/gobln-stdlib.md`, while `gob doc --check` validates the compiler repository's `doc/ai/stdlib.md`.

## Documentation & Tooling

- AI reference docs: [`doc/ai/`](doc/ai/) ([`language.md`](doc/ai/language.md), [`cautions.md`](doc/ai/cautions.md), [`coding-standard.md`](doc/ai/coding-standard.md), [`idioms.md`](doc/ai/idioms.md), [`stdlib.md`](doc/ai/stdlib.md))
- Aggregated docs: [`llms.txt`](llms.txt) / [`llms-full.md`](llms-full.md)
- Language specs: [`spec/`](spec/)
- Tree-sitter grammar: [tree-sitter-gobln](https://github.com/enji/tree-sitter-gobln)

## License

Licensed under either of:

- Apache License, Version 2.0 ([`LICENSE-APACHE`](LICENSE-APACHE))
- MIT license ([`LICENSE-MIT`](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
