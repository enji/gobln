# `web_counter`

Minimal `kind = "web-fullstack"` Gobln reference app combining:

- `src/client/app.gob` — pure-TEA Gobln UI built with `web::dom`, compiled to `target/web/client.wasm` (no server-only effects).
- `src/server/counter.gob` — server RPC handlers compiled into `target/web/rpc_server` via generated `target/web/__rpc_dispatch.gob` (leading-`_` helpers like `_helper` stay private).

## Build

```sh
cd examples/web_counter
../../target/release/gob build
```

This generates:

- `target/web/index.html`
- `target/web/app.js`
- `target/web/client.wasm`
- `target/web/__rpc_dispatch.gob`
- `target/web/rpc_server`

## Run

```sh
cd examples/web_counter
../../target/release/gob run
```

Serves static assets and MessagePack RPC endpoints on `http://127.0.0.1:8080`.

## Call `POST /_rpc/counter/increment`

Request body is a MessagePack argument array (`[41]` = `0x91 0x29`) with `Content-Type: application/msgpack`. Response is `[0, 42]` (`0x92 0x00 0x2a`).

```sh
printf '\x91\x29' | curl -sS -X POST \
  -H 'Content-Type: application/msgpack' \
  --data-binary @- \
  http://127.0.0.1:8080/_rpc/counter/increment | od -tx1 -An
```

## Client Architecture (Pure TEA)

### Transitions (`src/client/app.gob`)

- Types: `Model = (count: i64, loading: bool)`, `Msg` (`Inc`), `Cmd` (`DomMount`, `DomSetText`, `DomReplaceAnchor`, `RpcCall`, `ConsoleError`).
- Functions: `init()`, `update(msg, model)`, `on_rpc(req_id, status, body, model)`, and `view(model)` — zero mutable globals, no `Cell[T]`, no server-only effects.
- Pure-Gobln MessagePack helpers: `_encode_i64_arg` encodes `[count]`; `_decode_rpc_ok_i64` decodes `[0, next_count]`.
- `fn main()` is retained as a thin smoke entrypoint for command-mode `gob build` compatibility; omitting `fn main()` enables reactor mode, auto-exporting defined `gob_mount`, `gob_dispatch`, and `gob_on_rpc` hooks.

### `APP_JS` Host ABI & Command Dispatcher (`target/web/app.js`)

- Holds opaque `stateBytes` (`Uint8Array | null`) and executes `[next_state, cmds]` via `applyResult` / `dispatchCmd` / `runTeaResult`, with `#app` click delegation on `[data-gob-click]`.

| Tag | Command                                | Host Action                                     |
| :-- | :------------------------------------- | :---------------------------------------------- |
| `0` | `DomMount(html)`                       | `mountHtml` + `indexComments`                   |
| `1` | `DomSetText(slot, text)`               | Updates `[data-gob-slot]` via `textContent`     |
| `2` | `DomReplaceAnchor(slot, branch, html)` | Updates `<!--when:<slot>:<branch>-->`           |
| `3` | `RpcCall(req_id, path, body_bytes)`    | `POST` with `Content-Type: application/msgpack` |
| `4` | `ConsoleError(message)`                | `console.error`                                 |

See [`doc/ai/web-fullstack.md`](../../doc/ai/web-fullstack.md) for the full configuration, wire, and host ABI reference.
