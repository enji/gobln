# Sandboxed Rust Embedding Sample (`examples/embed-rust/`)

Lua-like embedding example driving a Gobln Core Wasm Reactor module using the
workspace's `wasmtime` crate, memory limits (`StoreLimits`), fuel budgets
(`consume_fuel`), and the locked minimal host ABI (`spec/draft/wasm-host-abi.md`).

> **C/C++ embedders:** Any host language (C, C++, Go, Zig, etc.) can target the
> exact same flat Reactor ABI documented in `spec/draft/wasm-host-abi.md`.

## Build `plugin.wasm`

From the repository root:

```sh
gob build --target wasi --reactor \
  --export score,handle_event,check_code,burn_cpu \
  -o examples/embed-rust/plugin.wasm \
  examples/embed-rust/plugin.gob
```

`plugin.wasm` imports only `wasi_snapshot_preview1::{proc_exit, fd_write}` (zero
`gobln_host`, `fs_*`, `sleep_ms`, `shell_run`, `fd_read`, or `async_yield` imports).

## Run the Host Sample

```sh
cargo run -p embed-rust -- examples/embed-rust/plugin.wasm
```

Verifies:

- 200 repeated `score` + `handle_event` calls with stable memory and zero Perceus leaks.
- Captured stdout log lines via minimal `fd_write`.
- Clean `Trap::OutOfFuel` catch on `burn_cpu(1_000_000)`.
- Clean `PluginExit(42)` catch on `check_code(42)` without aborting the host process.
