# `web_counter`

Minimal `kind = "web-fullstack"` Gobln reference app combining:

- `src/client/app.gob` — pure Gobln UI built with `web::dom` and `web::tea`, compiled to `target/web/client.wasm` (no server-only effects).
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
