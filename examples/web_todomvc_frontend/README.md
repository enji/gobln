# `web_todomvc_frontend`

Pure client-side TodoMVC example built with `kind = "web-frontend"`, pure TEA (`Model`, `Msg`, `init`, `update`, `on_rpc`, `view`), `encoding::msgpack`, `web::dom`, and `web::tea`. All state lives in `APP_JS`'s `stateBytes` with no server RPC worker.

- Entrypoint: `src/app.gob` (compiled to `target/web/client.wasm`, zero `wasi_snapshot_preview1` imports).
- Uses `<form>`, `<input>` (`data-gob-input="draft"`, `data-gob-keydown="add"`), `<label>`, and `Add` (`data-gob-click="add"`).

## Build & Run

```sh
cd examples/web_todomvc_frontend
../../target/release/gob build
../../target/release/gob run
```

Emits only `index.html`, `app.js`, and `client.wasm` under `target/web/` and serves them on `http://127.0.0.1:8081`.
