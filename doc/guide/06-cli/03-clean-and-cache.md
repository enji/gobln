# Clean and Cache

## Flat `target/` layout

Gobln does not create Cargo-style `target/debug` or `target/release` subtrees, and there are no per-target subdirectories. Project outputs are identified by filename and extension:

- `target/PKG` — native executable for `llvm` / `native`.
- `target/PKG.wasm` — Core WebAssembly artifact for `wasi` / `web`.
- `target/doc/` — offline HTML documentation produced by `gob doc`.

Switching targets adds or overwrites a file rather than creating a new directory. For example, `gob build` with `target = "llvm"` produces `target/hello`, while `gob build --target wasi` produces `target/hello.wasm`.

## `gob clean [--dry-run]`

```sh
gob clean --dry-run      # prints: would remove `<canonical target path>`
gob clean                # prints: removed `<canonical target path>`
```

`gob clean` removes only the resolved project's `target/` directory (the project is located through `gob.toml`). Before deleting, it checks:

- If `target/` does not exist: prints `nothing to clean (PATH does not exist)` and succeeds.
- Refuses to delete a symlink (`refusing to delete symlink ...`) or a non-directory.
- Canonicalizes the project root and `target/` and refuses if `target/` is not strictly inside the project root.
- Refuses to delete `/` or `$HOME`.

`--dry-run` performs all validation and prints `would remove` without deleting anything.

## Compilation caches

`gob run` and `gob exec` on `.gob` sources use a source-hash artifact cache unless `--no-cache` is passed. There are two independent caches:

### Wasm source cache

- Location: `<project_root>/.gob-cache/<hash>.wasm` inside a project, or `<temp_dir>/gob-cache/<hash>.wasm` outside a project.
- Key: 128-bit FNV-1a over the ABI tag `wasi-abi-v4`, the target name, and the `.gob` source bytes.

### Native source cache

- Location: `<project_root>/.gob-cache/<hash>.bin` inside a project, or `<temp_dir>/gob-cache/<hash>.bin` outside a project.
- Key: 128-bit FNV-1a over `native-v2`, the `.gob` source bytes, `[ffi].links`, `[ffi].search_paths`, and `[ffi].c_sources` paths plus file contents.
- Writes use an atomic `<hash>.<pid>.tmp` rename.
- With `--no-cache`, native compilation goes to `<temp_dir>/gob_run_<pid>_<seq>.bin`, which is deleted after execution.

### Cache caveats

- Neither source cache key includes the compiler version or the `gob` binary mtime. After upgrading `gob` or changing lowering behavior without changing your source, pass `--no-cache` or delete `.gob-cache/` manually.
- When `GOB_STDLIB_DIR` is set, source caching is bypassed.
- `.gob-cache/` is ignored by the scaffolded project `.gitignore`.

### Doctest `.cwasm` cache

`gob doc --test` and `gob doc --check` cache compiled doctest modules under the user cache directory (`$XDG_CACHE_HOME/gobln/doctest/<fingerprint>/` when `XDG_CACHE_HOME` is set, otherwise the platform cache directory). The fingerprint covers a cache version tag, the compiler package version, the `gob` executable size and mtime, and sorted `(path, source)` pairs. Old fingerprint directories are pruned, keeping at most 8 recent entries.

## Direct artifact execution

- `gob exec app.wasm`: no persistent cache is read or written (`--no-cache` is rejected).
- `gob exec --allow-precompiled app.cwasm`: no persistent cache; Wasmtime's metadata check applies during deserialization.
