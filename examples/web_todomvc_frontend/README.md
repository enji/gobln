# `web_todomvc_frontend`

Pure client-side TodoMVC example built with pure TEA (`Model`, `Msg`, `init`, `update`, `on_rpc`, `view`), `encoding::msgpack`, `web::dom`, and `web::tea`. All state lives inside `APP_JS`'s `stateBytes` with zero RPC endpoints.

> Uses `kind = "web-fullstack"` with no `src/server/` RPC endpoints because `kind = "web-frontend"` does not yet exist in `gob.toml` parsing.

## Event-Binding Note

`APP_JS` currently delegates only `click` events via `[data-gob-click]` (no `input`/`change`/`keydown` listeners yet), so draft selection uses quick-preset buttons (`draft:<text>`) and all actions (`add`, `toggle:<id>`, `remove:<id>`, `clear`, `filter:<all|active|completed>`) dispatch via `data-gob-click`.

## Build & Run

```sh
cd examples/web_todomvc_frontend
../../target/release/gob build
../../target/release/gob run
```

Serves static assets on `http://127.0.0.1:8081`.
