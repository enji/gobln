# Gobln Browser JS Shim & Reactor Demo

Zero-dependency browser integration demo targeting the locked Core Wasm Reactor ABI
(`spec/draft/wasm-host-abi.md`).

## Build `demo.wasm`

From the repository root:

```sh
gob build --target wasi --reactor \
  --export sum_squares,format_greeting,log_event,check_code \
  -o examples/web-wasm/demo.wasm \
  examples/web-wasm/demo.gob
```

`demo.wasm` imports only `wasi_snapshot_preview1::{proc_exit, fd_write}` (zero
`gobln_host`, `fs_*`, `sleep_ms`, `shell_run`, `fd_read`, or `async_yield` imports).

## Serve Locally

```sh
python3 -m http.server 8000 --directory examples/web-wasm
```

Then open <http://localhost:8000/> in a browser.

## Files

- `demo.gob` — Pure-functional Reactor module (no `main()`).
- `gobln-host.mjs` — Dependency-free ES module shim (`GoblnExitError`, `loadGobln`).
- `index.html` — Event-driven demo UI wired to the exported functions.
