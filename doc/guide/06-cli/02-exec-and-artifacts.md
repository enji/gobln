# Exec and Artifacts

`gob exec` runs a single `.gob` source file or a prebuilt Wasm artifact without requiring a project layout.

## Usage

```sh
gob exec src/main.gob              # compile and run one .gob source file
gob exec --target wasi app.gob     # single file on WASI with gobln_host
gob exec target/hello.wasm         # run a prebuilt .wasm with gobln_host
gob exec --allow-precompiled target/hello.cwasm
gob exec app.gob -- arg1 arg2      # forward arguments to Sys::args()
```

Arguments:

- `<INPUT>` — a `.gob` source file, `.wasm` binary, or `.cwasm` precompiled module.
- `[ARGS]...` after `--` — forwarded to the executed program (`Sys::args()` starting at `argv[0]`).

Options:

- `--target <llvm|native|wasi|web>` — compile target for `.gob` inputs (defaults to `gob.toml` or `llvm`). Compile-only; rejected for `.wasm`/`.cwasm` inputs.
- `--no-cache` — bypass the source-hash artifact cache. Compile-only; rejected for `.wasm`/`.cwasm` inputs.
- `--error-format human|json`.
- `--allow-precompiled` — allow deserialization of a locally built, trusted Wasmtime `.cwasm` module.

## Content detection and ABI checks

- A `.wasm` input is content-detected by the `\0asm\x01\x00\x00\x00` header and runs on the embedded WASI host with current-user OS permissions for any imported `gobln_host` ops.
- Emitted `.wasm` artifacts carry a `gobln_abi` custom section with the tag `wasi-abi-v4`. On direct `.wasm` execution the tag is checked:
  - matching tag — run;
  - mismatching tag — fail with a rebuild hint;
  - missing section — run with a warning.
- Direct artifact execution uses no persistent cache, and the module is validated by Wasmtime before execution.
- `.cwasm` inputs require `--allow-precompiled`; without it `gob exec` refuses to load the module. Only run `.cwasm` files you built locally.

## `gob run <file>` is deprecated

Passing a file to `gob run` is still accepted as a compatibility alias:

```text
warning: `gob run <file>` is deprecated for single-file execution; use `gob exec <file>` instead.
```

It then delegates to `gob exec`. New scripts, tooling, and shebangs should use `gob exec`:

```gobln
#!/usr/bin/env -S gob exec --target wasi
```

Prefer `gob run` without arguments for projects (`gob.toml` + `src/main.gob`) and `gob exec` for files and artifacts.
