# `web_todomvc_fullstack`

Full-stack TodoMVC example combining a pure-TEA WASI-free reactor client (`src/client/app.gob`) with native MessagePack RPC endpoints (`src/server/todos.gob`).

## RPC Endpoints (`POST /_rpc/todos/*`)

Gobln's persistent RPC worker has no mutable globals, so each endpoint is a pure state transform over `Vec[Todo]` (`Todo = (id: i64, title: String, done: bool)`):

- `/_rpc/todos/list(todos)` → `Vec[Todo]`
- `/_rpc/todos/add(todos, next_id, title)` → `Vec[Todo]`
- `/_rpc/todos/toggle(todos, target_id)` → `Vec[Todo]`
- `/_rpc/todos/remove(todos, target_id)` → `Vec[Todo]`
- `/_rpc/todos/clear_completed(todos)` → `Vec[Todo]`

## Event-Binding Note

`APP_JS` currently delegates only `click` events via `[data-gob-click]` (no `input`/`change`/`keydown` listeners yet), so draft selection uses quick-preset buttons (`draft:<text>`) and all actions (`add`, `toggle:<id>`, `remove:<id>`, `clear`, `refresh`, `filter:<all|active|completed>`) dispatch via `data-gob-click`.

## Build & Run

```sh
cd examples/web_todomvc_fullstack
../../target/release/gob build
../../target/release/gob run
```

Serves static assets and RPC endpoints on `http://127.0.0.1:8082`.

## Smoke Check (`POST /_rpc/todos/add`)

Request: `[[], 1, "Hi"]` (`0x93 0x90 0x01 0xa2 0x48 0x69`). Response: `[0, [[1, "Hi", false]]]` (`0x92 0x00 0x91 0x93 0x01 0xa2 0x48 0x69 0xc2`).

```sh
printf '\x93\x90\x01\xa2Hi' | curl -sS -X POST \
  -H 'Content-Type: application/msgpack' \
  --data-binary @- \
  http://127.0.0.1:8082/_rpc/todos/add | od -tx1 -An
```
