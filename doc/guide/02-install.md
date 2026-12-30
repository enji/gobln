# Installation

## Prerequisites

- A Rust toolchain (Cargo).
- LLVM tools `opt`, `llc`, and `clang` on `PATH` (LLVM 23 is recommended) for `--target llvm` / `native` builds.
- A C compiler (`cc`) for building the runtime archives.

## Build from source

```sh
git clone https://github.com/enji/gobln.git
cd gobln

cargo build --release -p gobln-runtime
cargo build --release -p gobln-rt-bigint
cargo build --release -p gobln-rt-regex
cargo build --release -p gobln-cli --bin gob
```

Then install the `gob` binary onto your `PATH`:

```sh
cargo install --path crates/gobln-cli --force
gob --version
```

> **Keep the cloned directory intact.** Native builds resolve `libgobln_runtime.a`, `libgobln_rt_bigint.a`, and `libgobln_rt_regex.a` from `<repo>/target/release/` unless you override them with `GOBLN_RUNTIME_LIB`, `GOBLN_RT_BIGINT_LIB`, or `GOBLN_RT_REGEX_LIB`.

If `gob` is not found after installation, add `$HOME/.cargo/bin` to `PATH`.

## Offline builds

When the Cargo dependency cache is already populated, add `--offline` to every Cargo command:

```sh
cargo build --offline --release -p gobln-cli --bin gob
```

Note that `cargo build --offline -p gobln-cli --bin gob` does not rebuild `libgobln_runtime.a`; rebuild the runtime crate explicitly after changing `crates/gobln-runtime`:

```sh
cargo build --offline -p gobln-runtime
cargo build --offline --release -p gobln-runtime
```

## Verifying the install

```sh
gob --version
gob -h
gob query --list | wc -l
```

`gob query --list` prints one TSV row per standard-library symbol (498 rows at v0.1.2).

## The standard library directory

`gob` embeds the standard library at compile time. For development you can point it at a checkout with `GOB_STDLIB_DIR=/path/to/gobln/stdlib`, or pass `--stdlib-dir` to `gob query` and `gob doc`.
