# Wasm and Host ABI

Gobln compiles the same Typed IR to two backends: LLVM for native executables (`llvm` / `native`) and Core WebAssembly (`wasi` / `web`). This chapter describes the Wasm host boundary.

## LLVM native versus WASI

- **Native (`llvm` / `native`)** links `libgobln_runtime.a` (plus optional `libgobln_rt_bigint.a` and `libgobln_rt_regex.a`) and executes directly. All host effects (`Console`, `Fs`, `Shell`, `Clock`, `Sys`, `Async`) are satisfied by the runtime library, so no `gobln_host` imports exist.
- **WASI (`wasi`)** emits a Core Wasm module. Standard `wasi_snapshot_preview1` imports cover `proc_exit`, `fd_write`, `fd_read`, `clock_time_get`, `args_*`, and `environ_*`. Blocking OS operations (`Fs`, `Clock::sleep_ms`, `Shell`, `Async::yield_now`, and on-demand `regex_*`) use custom `gobln_host::*` imports provided by the embedded Wasmtime host in `gob`.
- Because of `gobln_host`, `gob run --target wasi` and `gob exec app.wasm` need the `gob` runner rather than a standalone `wasmtime` CLI when the module reaches those operations. Modules that do not reach them run standalone.

## Capability model and import pruning

The Wasm import section is the module's least-privilege capability manifest. Host effect wrappers are deferred during reachability analysis and traced only when a matching effect call survives dead-code elimination. Declaring an effect row (`with(Fs)`, `with(Io)`, `with(Clock)`) without invoking any operation emits **zero** `gobln_host` imports.

## `wasi-abi-v4` and the 34 `gobln_host` operations

Emitted `.wasm` artifacts carry a `gobln_abi` custom section with tag `wasi-abi-v4`. `gob exec app.wasm` checks this tag: a mismatch fails with a rebuild hint, and a missing section emits a warning.

The `wasi-abi-v4` ABI defines **34 `gobln_host` operations**: 23 always-available core ops plus 11 on-demand `regex_*` ops.

Core 23 ops:

- Time and async: `sleep_ms`, `async_yield`.
- Filesystem (16): `fs_read_to_string`, `fs_read`, `fs_write`, `fs_write_string`, `fs_copy`, `fs_rename`, `fs_remove_file`, `fs_exists`, `fs_create_dir`, `fs_create_dir_all`, `fs_remove_dir`, `fs_remove_dir_all`, `fs_read_dir`, `fs_metadata`, `fs_append`, `fs_append_string`.
- Shell (5): `shell_run`, `shell_run_with`, `shell_stream_spawn`, `shell_stream_poll`, `shell_stream_stop`.

On-demand 11 `regex_*` ops: `regex_compile`, `regex_is_match`, `regex_find`, `regex_find_all_pairs`, `regex_captures_flat`, `regex_captures_all_flat`, `regex_replace`, `regex_replace_all`, `regex_split`, `regex_escape`, `regex_drop`.

## Shell streaming and host reaping

`Shell::{open, poll, stop}` lowers to three `gobln_host` primitives without host-to-guest callbacks:

- `shell_stream_spawn` returns a handle (`i64 >= 1`) or an error (`kind_tag`, `err_msg_ptr`).
- `shell_stream_poll` returns a tag: stdout chunk (packed `Vec[u8]`, `elem_size = 1`), stderr chunk, EOF (`has_code`, `code`), or error. The handle is retired on EOF or error.
- `shell_stream_stop` kills, waits on, joins reader/writer threads, and removes the handle idempotently.

The CLI host keeps stream handles in a per-run `WasiState` table with monotonic IDs. `impl Drop for WasiState` reaps any surviving stream handles, so a program that exits without draining or stopping still does not leak child processes.

## `Vec[u8]` at the boundary

Guest `Vec[u8]` values crossing the host boundary are packed byte arrays with `elem_size = 1`: `fs_read` returns one, `fs_write` and `fs_append` accept one, and `shell_stream_poll` returns stdout/stderr chunks as one. An empty `Vec[u8]` has `len = 0`, `elem_size = 1`, and `data_ptr = 0`.

## Structured filesystem results

All `fs_*` ops return `0` on success and `1` on error. On error the ABI writes `kind_tag` (`0..=10`, matching `ErrorKind`) at `[out + 0]` and an error message pointer at `[out + 4]`, which the guest wraps into `IoError = (kind: ErrorKind, message: String)`.

- `fs_read_dir` returns flat triples `[path, file_name, ftype]`, with `ftype` one of `"f"`, `"d"`, `"l"`, or `"o"` (symlinks are not followed), sorted deterministically by `(file_name, path)`.
- `fs_metadata` writes `[0] = file_type_tag`, `[4] = has_mtime`, `[8] = len`, `[16] = mtime_ms`.

## Native and Wasm parity

The LLVM and Wasm backends share Typed IR lowering and the same host contract: UTF-8 lossy string decoding, packed `Vec[u8]` (`elem_size = 1`), `Step`/`Result`/`Option` layouts, and `ErrorKind` mapping. End-to-end tests exercise the same programs on `--target wasi` and `--target native`.

## Exit semantics

`Sys::exit(code)` lowers to `wasi_snapshot_preview1::proc_exit(code)` followed by `unreachable` on Wasm, and to the native exit hook on LLVM; the `gob` runner returns `code` as `gob`'s exit status. Normal `main` return exits `0`, and an uncaught `with(Failed[E])` prints to `stderr` and exits `1`.
