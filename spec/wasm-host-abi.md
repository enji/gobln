# Gobln Core Wasm & Minimal Host ABI

> **Status:** Locked v1 contract (`spec/wasm-host-abi.md`; aligned with `crates/gobln-wasm/src/codegen.rs`, `crates/gobln-wasm/src/runtime.rs`, and `crates/gobln-ir/src/lower.rs`).

## 1. Purpose, Targets, and Non-Goals

Gobln compiles to conservative Core WebAssembly (MVP-compatible baseline with Perceus reference counting built into the guest module). All Wasm outputs share a single capability-scoped guest/host model across three deployment targets:

1. **CLI runner (`gob run --target wasi`, `gob run app.wasm`, `gob run --allow-precompiled app.cwasm`)** — embedded Wasmtime host in `gobln-cli` providing full synchronous OS access. Emitted `.wasm` artifacts carry a `"gobln_abi"` custom section (`b"wasi-abi-v4"`) checked on direct `gob run app.wasm` / `gob exec app.wasm` load; direct artifact execution uses no persistent cache and runs with current-user OS permissions for any imported `gobln_host` ops.
2. **Web frontends** — dependency-free JS/ES module shim driving Reactor exports from browser events.
3. **Embedded scripting (Lua-like)** — parent host applications (Rust, C++, etc.) loading `.wasm` modules with least-privilege imports, memory limits, and execution budgets (fuel / epoch interruption).

### Non-Goals

- Standalone WASI CLI execution (`wasmtime app.wasm`, `wasmer run app.wasm`) is **not** a primary contract requirement, though standalone `wasmtime` works after `b05b5b2` (looped `fd_write` newline output) and `161cd67` (Dragon4 `RT_STR_FROM_F64`).
- Wasm-GC, Component Model, WIT, Asyncify, and JSPI are **not** required by this ABI.
- `--target wasi` and `--target web` emit the same Core Wasm ABI; no new language keywords (`@export`, `borrow`, `own`) are introduced.

---

## 2. Capability Manifest & Import Pruning

Each module's Wasm import section serves as its **least-privilege capability manifest**.

- Reachability is seeded from `main` in Command mode, and from every `--export` root in Reactor mode (omitting `_start`/`main`).
- Default host effect wrappers (`Console`, `Fs`, `Clock`, `Shell`, `Async`) are deferred in `crates/gobln-ir/src/dce.rs` and traced **only** when a matching `EffectCall` is reachable. Uncalled slots become signature-preserving `Terminator::Unreachable` stubs.
- Declaring an effect row (e.g., `with(Io)`, `with(Fs)`, `with(Clock)`) without calling a host-backed operation emits **zero** `gobln_host` imports.
- Host runtimes SHOULD reject instantiation when a module requests capabilities outside the host's policy instead of installing silent stubs for privileged operations.

---

## 3. Host Imports

### 3.1 Core Minimal Imports (Locked: Minimal `wasi_snapshot_preview1`)

Gobln locks the **minimal `wasi_snapshot_preview1` output/exit pair** (avoiding churn in `runner.rs` and `e2e_wasi_trap_diagnostics.rs`):

| Module                   | Name        | Wasm Signature                                              | Always / On-Demand                             | Contract                                                                                                                                                                                                                                                                                                                       |
| :----------------------- | :---------- | :---------------------------------------------------------- | :--------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `wasi_snapshot_preview1` | `proc_exit` | `(code: i32) -> ()`                                         | Always (func idx `0`)                          | Terminates the current guest invocation and unwinds `code` to the host via trap/exception. MUST NOT terminate the parent process or browser tab.                                                                                                                                                                               |
| `wasi_snapshot_preview1` | `fd_write`  | `(fd: i32, iovs: i32, iovs_len: i32, nwritten: i32) -> i32` | On-demand (`Console` output / `flush` / traps) | Reads `iovs_len` `(ptr: u32, len: u32)` pairs for `fd == 1` (stdout) or `fd == 2` (stderr), writes total byte count to `memory[nwritten..nwritten+4]`, and returns `0`. The guest emits `iovs_len = 1` in a `write_all` loop (trapping on `errno != 0`, `n == 0`, or `n >u len`). No full FD table required for minimal hosts. |

### 3.2 Additional On-Demand WASI Preview 1 Imports

| Module                   | Name                | Wasm Signature                                           | Gobln Origin                                                                | Notes                                                                                      |
| :----------------------- | :------------------ | :------------------------------------------------------- | :-------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------- |
| `wasi_snapshot_preview1` | `fd_read`           | `(fd: i32, iovs: i32, iovs_len: i32, nread: i32) -> i32` | `Console::{read_line, read_line_opt, read_bytes, read_all_bytes, read_all}` | Blocking stdin read (`fd == 0`, chunked internal buffer). **Do NOT polyfill in browsers.** |
| `wasi_snapshot_preview1` | `clock_time_get`    | `(id: i32, precision: i64, ret_ptr: i32) -> i32`         | `Clock::now_ms`, `Clock::monotonic_ns`                                      | Writes `u64` nanoseconds to `ret_ptr`, returns `0`.                                        |
| `wasi_snapshot_preview1` | `args_sizes_get`    | `(argc_ptr: i32, buf_size_ptr: i32) -> i32`              | `Sys::args()`                                                               | Standard WASI Preview 1.                                                                   |
| `wasi_snapshot_preview1` | `args_get`          | `(argv_ptr: i32, buf_ptr: i32) -> i32`                   | `Sys::args()`                                                               | Standard WASI Preview 1.                                                                   |
| `wasi_snapshot_preview1` | `environ_sizes_get` | `(count_ptr: i32, buf_size_ptr: i32) -> i32`             | `Sys::env()`, `Sys::cwd()`                                                  | Standard WASI Preview 1.                                                                   |
| `wasi_snapshot_preview1` | `environ_get`       | `(environ_ptr: i32, buf_ptr: i32) -> i32`                | `Sys::env()`, `Sys::cwd()`                                                  | Standard WASI Preview 1.                                                                   |

### 3.3 CLI-Only Synchronous `gobln_host` Imports (23 Core Ops + 11 On-Demand `regex_*` Ops = 34 Total)

Web frontends MUST NOT polyfill these blocking/OS operations; sandboxed embedded hosts SHOULD leave them unregistered unless explicitly granted. All `gobln_host` imports (both the `23` core ops below and the `11` `regex_*` ops in Section 3.4) are emitted **strictly on demand post-DCE**: `crates/gobln-ir/src/dce.rs` defers default host effect wrappers and traces them only when a matching `EffectCall` is reachable, and `crates/gobln-wasm/src/codegen.rs` populates `host_imports` strictly from surviving reachable `HostCall` / `IrInst::Regex*` instructions (pure compute modules emit **zero** `gobln_host` imports).

All `fs_*` imports return `0` on success and `1` on error. On error (`1`), every `fs_*` import writes `kind_tag: i32` (`0..=10`, matching `ErrorKind`) at `[out + 0]` and `err_msg_ptr: i32` at `[out + 4]` (using a `16 B` `out` slot, or `24 B` for `fs_metadata`). Guest `Vec[u8]` values returned by `fs_read` or passed to `fs_write` / `fs_append` use packed `elem_size = 1` bytes (empty `Vec[u8]` has `len = 0`, `elem_size = 1`, `data_ptr = 0`). `fs_read_dir` packs flat triples `[path, file_name, ftype]` (`"f"`, `"d"`, `"l"`, `"o"`, non-symlink-following). `fs_metadata` writes `[0]=file_type_tag: i32`, `[4]=has_mtime: i32`, `[8]=len: u64`, `[16]=mtime_ms: i64` on success. `shell_run` and `shell_run_with` share the same `16 B` error layout on return `1`, and on return `0` write `[0]=has_code: i32`, `[4]=code: i32`, `[8]=stdout_ptr: i32`, `[12]=stderr_ptr: i32`.

`Shell::{open, poll, stop}` avoids host-to-guest callback re-entrancy and keeps user loop code in the caller's frame (supporting `with(Console)`, `with(Fs)`, custom handlers, and closures) by lowering to three `gobln_host` primitives:

- `shell_stream_spawn` returns `0` on success (writing `handle: i64 >= 1` at `[out + 0]`, `out` is `8 B`) or `1` on error (writing `kind_tag: i32` at `[out + 0]`, `err_msg_ptr: i32` at `[out + 4]`).
- `shell_stream_poll` writes to a `16 B` `out` slot and returns a tag: `0` stdout (`[0]=vec_ptr: i32`, packed `Vec[u8]` with `elem_size = 1`), `1` stderr (`[0]=vec_ptr: i32`, packed `Vec[u8]` with `elem_size = 1`), `2` eof (`[0]=has_code: i32`, `[4]=code: i32`; handle retired), `3` err (`[0]=kind_tag: i32`, `[4]=err_msg_ptr: i32`; handle retired, or returned with `InvalidInput` on stale/closed handles on both Native and WASI).
- `shell_stream_stop` kills, waits on, joins reader/writer threads for, and removes `handle` idempotently (no-op on `<= 0` or stale IDs). Dropping `WasiState` reaps any surviving stream handles.

| Module       | Name                 | Wasm Signature                                                                                                                                                                                            | Gobln Origin         |
| :----------- | :------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------- |
| `gobln_host` | `sleep_ms`           | `(ms: i64) -> ()`                                                                                                                                                                                         | `Clock::sleep_ms`    |
| `gobln_host` | `fs_read_to_string`  | `(p_ptr: i32, p_len: i32, out: i32) -> i32`                                                                                                                                                               | `Fs::read_to_string` |
| `gobln_host` | `fs_read`            | `(p_ptr: i32, p_len: i32, out: i32) -> i32`                                                                                                                                                               | `Fs::read`           |
| `gobln_host` | `fs_write`           | `(p_ptr: i32, p_len: i32, vec_ptr: i32, out: i32) -> i32`                                                                                                                                                 | `Fs::write`          |
| `gobln_host` | `fs_write_string`    | `(p_ptr: i32, p_len: i32, s_ptr: i32, s_len: i32, out: i32) -> i32`                                                                                                                                       | `Fs::write_string`   |
| `gobln_host` | `fs_copy`            | `(a_ptr: i32, a_len: i32, b_ptr: i32, b_len: i32, out: i32) -> i32`                                                                                                                                       | `Fs::copy`           |
| `gobln_host` | `fs_rename`          | `(a_ptr: i32, a_len: i32, b_ptr: i32, b_len: i32, out: i32) -> i32`                                                                                                                                       | `Fs::rename`         |
| `gobln_host` | `fs_remove_file`     | `(p_ptr: i32, p_len: i32, out: i32) -> i32`                                                                                                                                                               | `Fs::remove_file`    |
| `gobln_host` | `fs_exists`          | `(p_ptr: i32, p_len: i32, out: i32) -> i32`                                                                                                                                                               | `Fs::exists`         |
| `gobln_host` | `fs_create_dir`      | `(p_ptr: i32, p_len: i32, out: i32) -> i32`                                                                                                                                                               | `Fs::create_dir`     |
| `gobln_host` | `fs_create_dir_all`  | `(p_ptr: i32, p_len: i32, out: i32) -> i32`                                                                                                                                                               | `Fs::create_dir_all` |
| `gobln_host` | `fs_remove_dir`      | `(p_ptr: i32, p_len: i32, out: i32) -> i32`                                                                                                                                                               | `Fs::remove_dir`     |
| `gobln_host` | `fs_remove_dir_all`  | `(p_ptr: i32, p_len: i32, out: i32) -> i32`                                                                                                                                                               | `Fs::remove_dir_all` |
| `gobln_host` | `fs_read_dir`        | `(p_ptr: i32, p_len: i32, out: i32) -> i32`                                                                                                                                                               | `Fs::read_dir`       |
| `gobln_host` | `fs_metadata`        | `(p_ptr: i32, p_len: i32, out: i32) -> i32`                                                                                                                                                               | `Fs::metadata`       |
| `gobln_host` | `fs_append`          | `(p_ptr: i32, p_len: i32, vec_ptr: i32, out: i32) -> i32`                                                                                                                                                 | `Fs::append`         |
| `gobln_host` | `fs_append_string`   | `(p_ptr: i32, p_len: i32, s_ptr: i32, s_len: i32, out: i32) -> i32`                                                                                                                                       | `Fs::append_string`  |
| `gobln_host` | `shell_run`          | `(prog_ptr: i32, prog_len: i32, args_vec: i32, out: i32) -> i32`                                                                                                                                          | `Shell::run`         |
| `gobln_host` | `shell_run_with`     | `(prog_ptr: i32, prog_len: i32, args_vec: i32, has_cwd: i32, cwd_ptr: i32, cwd_len: i32, env_keys: i32, env_vals: i32, env_remove: i32, has_stdin: i32, stdin_ptr: i32, stdin_len: i32, out: i32) -> i32` | `Shell::run_with`    |
| `gobln_host` | `shell_stream_spawn` | `(prog_ptr: i32, prog_len: i32, args_vec: i32, has_cwd: i32, cwd_ptr: i32, cwd_len: i32, env_keys: i32, env_vals: i32, env_remove: i32, has_stdin: i32, stdin_ptr: i32, stdin_len: i32, out: i32) -> i32` | `Shell::open`        |
| `gobln_host` | `shell_stream_poll`  | `(handle: i64, out: i32) -> i32`                                                                                                                                                                          | `Shell::poll`        |
| `gobln_host` | `shell_stream_stop`  | `(handle: i64) -> ()`                                                                                                                                                                                     | `Shell::stop`        |
| `gobln_host` | `async_yield`        | `() -> ()`                                                                                                                                                                                                | `Async::yield_now`   |

_(Note: `console_read_line` was migrated to `wasi_snapshot_preview1::fd_read` in commit `36a59e3` and is no longer a `gobln_host` import.)_

### 3.4 On-Demand `gobln_host::regex_*` Imports (11 Ops, Post-DCE)

Core Wasm artifacts **never** bundle a regex engine. When `std::regex` operations survive DCE, `crates/gobln-wasm/src/codegen.rs` emits **only** the specific `gobln_host::regex_*` imports actually referenced (plus `regex_drop` whenever `"regex"` is in `required_runtime_features`). Unimported or dead-code `.wasm` modules emit **zero** `regex_*` imports (including `regex_drop`) and keep `USER_FUNC_BASE = 75`, `TYPE_START = 75`, `TYPE_THUNK_1..4 = 76..79`, and `USER_TYPE_BASE = 80` unchanged.

- **Engine & limits (`gobln-rt-regex`):** CLI host callbacks reuse `gobln-rt-regex::compile_regex` (Rust `regex 1.13.2`, `default-features = false`, features `["std", "perf-inline", "perf-literal", "unicode-perl", "unicode-case", "unicode-gencat"]`; no backreferences or lookaround) with `REGEX_SIZE_LIMIT = 10 MiB` and `REGEX_DFA_SIZE_LIMIT = 2 MiB`.
- **Wasm `Regex` handle wrapper (`8 B`, `RT_ALLOC(8)`):** `[rc: i32 (+0), handle_id: i32 (+4)]`, `RcKind::Regex = 12`. Sharing increments `rc` in guest linear memory without duplicating the host `Regex`. `emit_runtime_bodies_with_options` emits the `kind == 12` arm inside `fn_rc_dec` **only** when `regex_drop` is imported (`call $regex_drop([ptr + 4])` before `RT_FREE(ptr)`).
- **Per-`WasiState` handle table:** `regex_handles: HashMap<u32, Regex>` with `next_regex_id: u32` starting at `1` (`0` reserved invalid, monotonic checked increment without reuse). `regex_drop` removes idempotently (no-op on `<= 0` or stale IDs), and dropping `WasiState` frees any remaining host entries.
- **Boundary validation:** Host callbacks validate every `(ptr, len)` via `read_guest_utf8_strict` / `write_guest_{i32,i64}_checked` (`ptr < 0` / `len < 0`, `checked_add`, linear-memory bounds, and UTF-8 validity) and reject invalid/dropped `handle_id` values with Wasmtime errors (zero panics).
- **Pure in-guest helper:** `IrInst::RegexSliceUtf8` does **not** cross the host boundary; it lowers directly in Wasm using `RT_STR_DATA_PTR` + `RT_STR_WITH_CAP` + `RT_MEMCPY`, trapping with `"invalid regex slice bounds"` if `start >u end || end >u src_len`.
- **Embedding note:** Minimal hosts running modules that do not reach `std::regex` do not need to register or stub any `regex_*` imports.

| Module       | Name                      | Wasm Signature                                                                 | Return / `out_slot` & Buffer Protocol                                                                                                                         |
| :----------- | :------------------------ | :----------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `gobln_host` | `regex_drop`              | `(handle: i32) -> ()`                                                          | Idempotently removes `handle` from the host handle table (no-op on `<= 0` or stale IDs).                                                                      |
| `gobln_host` | `regex_compile`           | `(pat_ptr: i32, pat_len: i32, out: i32) -> i32`                                | `out` is **`8 B`**. Returns `1` on `Ok` (writes `handle: i32 >= 1` at `[out + 0]`), `0` on `Err` (writes owned guest `String` `err_ptr: i32` at `[out + 0]`). |
| `gobln_host` | `regex_is_match`          | `(handle: i32, txt_ptr: i32, txt_len: i32) -> i32`                             | Returns `1` if matched, `0` otherwise.                                                                                                                        |
| `gobln_host` | `regex_find`              | `(handle: i32, txt_ptr: i32, txt_len: i32, out: i32) -> i32`                   | `out` is **`16 B`**. Returns `1` on match (writes `start: i64` at `[out + 0]`, `end: i64` at `[out + 8]`), `0` on no match (writes `0`, `0`).                 |
| `gobln_host` | `regex_find_all_pairs`    | `(handle: i32, txt_ptr: i32, txt_len: i32) -> i32`                             | Returns owned guest `Vec[usize]` (`elem_size = 8`, `elem_rc_tag = 0`) of flat `[s0, e0, ...]`. Empty has `data_ptr = 0`.                                      |
| `gobln_host` | `regex_captures_flat`     | `(handle: i32, txt_ptr: i32, txt_len: i32) -> i32`                             | Returns owned guest `Vec[i64]` (`elem_size = 8`, `elem_rc_tag = 0`); empty means no match, `(-1, -1)` marks unmatched `None` groups.                          |
| `gobln_host` | `regex_captures_all_flat` | `(handle: i32, txt_ptr: i32, txt_len: i32, out: i32) -> i32`                   | `out` is **`8 B`**. Writes `groups: i64` (`re.captures_len()`) at `[out + 0]`; returns owned guest `Vec[i64]` (`elem_size = 8`, `elem_rc_tag = 0`).           |
| `gobln_host` | `regex_replace`           | `(handle: i32, txt_ptr: i32, txt_len: i32, rep_ptr: i32, rep_len: i32) -> i32` | Returns owned guest `String` handle (first match; expands `$1` / `${name}` / `$$`).                                                                           |
| `gobln_host` | `regex_replace_all`       | `(handle: i32, txt_ptr: i32, txt_len: i32, rep_ptr: i32, rep_len: i32) -> i32` | Returns owned guest `String` handle (all non-overlapping matches; expands `$1` / `${name}` / `$$`).                                                           |
| `gobln_host` | `regex_split`             | `(handle: i32, txt_ptr: i32, txt_len: i32) -> i32`                             | Returns owned guest `Vec[String]` (`elem_size = 4`, `elem_rc_tag = 4`, matching `fs_read_dir`).                                                               |
| `gobln_host` | `regex_escape`            | `(txt_ptr: i32, txt_len: i32) -> i32`                                          | Returns owned guest `String` handle with regex metacharacters escaped.                                                                                        |

---

## 4. Exit Trapping Semantics (`Sys::exit`)

`Sys::exit(code: i32) -> ! with(Sys)` lowers to `wasi_snapshot_preview1::proc_exit(code)` followed by `unreachable`:

- **CLI (`gob run --target wasi`):** Catches the exit error and exits `gob` with status `code`.
- **Web frontend (JS shim):** Throws a typed exception (`GoblnExitError` with `.code = code`) so event handlers catch it without crashing the page.
- **Embedded host (Rust / C++):** Returns a downcastable host error / trap carrying `code` so the parent process remains alive.
- **Post-exit reuse:** Treat an exited instance as terminated; re-instantiate before invoking further exports.

---

## 5. Execution Modes & Exports

### 5.1 Command Mode vs. Reactor Mode

| Mode                  | Build Invocation                                             | Entrypoint                                                                                           |
| :-------------------- | :----------------------------------------------------------- | :--------------------------------------------------------------------------------------------------- |
| **Command** (default) | `gob build --target wasi app.gob`                            | `fn main()` via exported `_start` and `main`                                                         |
| **Reactor**           | `gob build --target wasi --reactor --export fn1,fn2 lib.gob` | No `main()` required; `--export` accepts comma-separated or repeated flags (`--export a --export b`) |

Compile-time `--export` validation (enforced by `lower_program_for_reactor`):

- Rejects empty, duplicate, missing, or generic (`[T]`) function names.
- Rejects non-ABI parameter/return types (records, enums, `Vec`, `Option`, `Result`, closures, `BigInt`, `Hasher`).
- Rejects `with(Failed[...])` and non-host user effects.
- Supports pure functions and host effects (`Console`, `Fs`, `Clock`, `Shell`, `Sys`, `Async`, `Io`); export wrappers synthesize default host effect dictionaries automatically.

### 5.2 Exported ABI Table (Reactor Mode)

| Export Name                                               | Wasm Signature                                           | Contract                                                                                                                                                                                               |
| :-------------------------------------------------------- | :------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `memory`                                                  | Linear memory (`min = 32` pages / 2 MiB, unbounded grow) | Guest heap & static data. Hosts MUST re-read `memory.buffer` after every guest call or allocation.                                                                                                     |
| `gob_init`                                                | `() -> ()`                                               | Idempotent initializer (no-op; globals are statically initialized at instantiation). Call once after instantiation.                                                                                    |
| `gob_alloc`                                               | `(size: i32, align: i32) -> i32`                         | Allocates raw 8-byte-aligned scratch buffer (`RT_ALLOC`). **Traps** if `size < 0`, `align > 8`, or on OOM (`memory.grow == -1`). `size == 0` allocates a valid 8-byte block.                           |
| `gob_free`                                                | `(ptr: i32, size: i32, align: i32) -> ()`                | Frees a buffer returned by `gob_alloc` (no-op if `ptr == 0`). **MUST NOT** be called on Perceus `String` handles.                                                                                      |
| `gob_string_new`                                          | `(ptr: i32, len: i32) -> i32`                            | Allocates a dynamic Perceus `String` (`[rc=1, len, cap=max(len,16), data_ptr]`), copies `len` valid UTF-8 bytes from `memory[ptr..ptr+len]`, and returns the handle. **Traps** if `len < 0` or on OOM. |
| `gob_string_ptr`                                          | `(obj: i32) -> i32`                                      | Returns UTF-8 payload byte offset (`0` if `obj == 0`; `obj + 8` for static `rc == -1`, `[obj + 12]` for heap `rc >= 0`). Non-consuming borrow.                                                         |
| `gob_string_len`                                          | `(obj: i32) -> i32`                                      | Returns UTF-8 byte length (`0` if `obj == 0`; `[obj + 4]` otherwise). Non-consuming borrow.                                                                                                            |
| `gob_drop`                                                | `(obj: i32) -> ()`                                       | Decrements Perceus RC for `String` (`RT_RC_DEC(obj, 3)`). No-op if `obj == 0` or `rc <= 0` (safe on static immortal strings). Frees `[obj + 12]` and `obj` when `rc` reaches `0`.                      |
| `<user_fn>`                                               | Per Section 5.3                                          | Thin shim guaranteeing uniform **borrowed `String` arg / owned `String` return** semantics.                                                                                                            |
| `__gob_alloc` / `__gob_alloc_count` / `__gob_live_allocs` | `(i32) -> i32` / `() -> i32` / `() -> i32`               | Existing internal allocation/leak telemetry exports.                                                                                                                                                   |

### 5.3 Value Representation & Boundary Rules (Locked)

| Gobln Type                                                                      | Wasm Boundary Type | Notes                                                                     |
| :------------------------------------------------------------------------------ | :----------------- | :------------------------------------------------------------------------ |
| `i32`, `u8`, `u16`, `u32`                                                       | `i32`              | Scalar value.                                                             |
| `i64`, `u64`, `usize`                                                           | `i64`              | Uniform 64-bit lowering on Wasm and Native (`BigInt` in JS hosts).        |
| `f32`, `f64`                                                                    | `f32`, `f64`       | IEEE 754 scalar value.                                                    |
| `bool`                                                                          | `i32`              | `0` = `false`, `1` = `true`.                                              |
| `char`                                                                          | `i32`              | Unicode scalar value (`u32` bit pattern).                                 |
| `()`                                                                            | omitted / empty    | Zero-width parameter or return.                                           |
| `String`                                                                        | `i32` (handle)     | Opaque Perceus `String` handle managed via `gob_string_*` and `gob_drop`. |
| `i128`, `u128`                                                                  | Rejected           | Not primitive types in Gobln.                                             |
| Records / `enum` / `Vec` / `Option` / `Result` / closures / `BigInt` / `Hasher` | Rejected (v1)      | Serialize to `String` or pass scalars across the boundary in v1.          |

---

## 6. Perceus Ownership & Host Call Protocol (Locked: Borrowed Arg / Owned Return)

- **Scalar arguments / returns:** No RC action.
- **`String` argument (host → guest):** **Always borrowed.** Every Reactor export shim emits `RcInc` (when `ptr != 0 && rc > 0`) for any `String` param whose lowered wrapper expects `Ownership::Owned`. Hosts **MUST** call `gob_drop(arg_str)` in `finally`.
- **`String` return (guest → host):** **Always owned.** Hosts read UTF-8 via `gob_string_ptr` / `gob_string_len`, then **MUST** call `gob_drop(ret_str)` in `finally` (safe no-op for static literals with `rc == -1`).

```text
1. Encode UTF-8 bytes in host -> `bytes` (length `len`).
2. `tmp_ptr = gob_alloc(len, 1)`
3. try:
     Re-acquire `memory.buffer`; copy `bytes` into `memory[tmp_ptr .. tmp_ptr + len]`.
     `arg_str = gob_string_new(tmp_ptr, len)`
   finally:
     `gob_free(tmp_ptr, len, 1)`
4. try:
     `ret_str = user_fn(arg_str)`
     try:
       Re-acquire `memory.buffer`.
       `out_ptr = gob_string_ptr(ret_str)`
       `out_len = gob_string_len(ret_str)`
       Decode UTF-8 from `memory[out_ptr .. out_ptr + out_len]`.
     finally:
       `gob_drop(ret_str)`
   finally:
     `gob_drop(arg_str)`
```

> **Buffer invalidation rule:** Always re-acquire the host view of `memory.buffer` immediately before copying into `tmp_ptr` and before decoding from `out_ptr`, because `gob_alloc`, `gob_string_new`, or `user_fn` may trigger `memory.grow`.

---

## 7. Host Profiles & Sandbox Guarantees

| Concern                                                      | CLI (`gob run --target wasi`) | Web Frontend (JS Shim)                   | Embedded Host (Rust / C++)                |
| :----------------------------------------------------------- | :---------------------------- | :--------------------------------------- | :---------------------------------------- |
| Output import                                                | `fd_write` → stdout/stderr    | `fd_write` → `console.log` / UI callback | `fd_write` → captured ring/buffer         |
| `Sys::exit(code)`                                            | Process exit code             | Throw `GoblnExitError(code)`             | Return downcastable exit trap with `code` |
| Sync OS imports (`fs_*`, `fd_read`, `sleep_ms`, `shell_run`) | Enabled                       | Not provided                             | Disabled by default (grant selectively)   |
| Resource limits                                              | OS defaults                   | Browser heap/tab limits                  | `StoreLimits` + `consume_fuel(true)`      |
| Invocation pattern                                           | Single `main()`               | Event-driven Reactor exports             | Repeated hook/tick Reactor exports        |
