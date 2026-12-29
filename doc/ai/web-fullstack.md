# gobln Web-Fullstack Reference (AI Edition)

Concise reference for `kind = "web-fullstack"` projects combining a Wasm client, a Native MessagePack RPC worker, and a zero-dependency HTTP server (`gobln-rt-web`).

## 1. `gob.toml` Configuration

Set `kind = "web-fullstack"` under `[package]` (default `"bin"` / `"lib"` is unchanged). All `[web]` keys are optional:

```toml
[package]
name = "web_counter"
version = "0.1.0"
kind = "web-fullstack"

[web]
bind = "127.0.0.1:8080"
client_entry = "src/client/app.gob"
server_dir = "src/server"
dist_dir = "target/web"
```

| Key            | Default                | Meaning                                                      |
| :------------- | :--------------------- | :----------------------------------------------------------- |
| `bind`         | `"127.0.0.1:8080"`     | HTTP bind address for `gob run`.                             |
| `client_entry` | `"src/client/app.gob"` | Client root compiled to `<dist_dir>/client.wasm`.            |
| `server_dir`   | `"src/server"`         | Directory scanned recursively for `*.gob` RPC modules.       |
| `dist_dir`     | `"target/web"`         | Output directory for Wasm, bootstrap assets, and RPC worker. |

## 2. Directory Layout & Build Split

- **`src/client/app.gob` -> `<dist_dir>/client.wasm`**
  - Emits standalone Wasm if `main` is present, or a reactor module otherwise.
  - Build rejects server-only effects (`Fs`, `Db`, `Shell`, `Io`, `Sys`) in client imports or `with(...)` clauses.
- **`src/server/*.gob` -> `<dist_dir>/__rpc_dispatch.gob` -> `<dist_dir>/rpc_server`**
  - Compiled as a Native LLVM (`-O2`) binary.
  - Nested file paths map to module names joined with `_` (e.g., `src/server/api/user.gob` -> `api_user`).
  - Modules or top-level functions starting with `_` are private and excluded from RPC (`404`).

```gobln
// src/server/counter.gob
fn _helper(n: i64) -> i64 {
  n * 2
}

fn increment(n: i64) -> i64 {
  n + 1
}
```

## 3. MessagePack RPC Wire Conventions (`POST /_rpc/<mod>/<fn>`)

- **Header:** Requires `Content-Type: application/msgpack` (`400` on wrong content type, malformed MessagePack, non-array body, or wrong arity).
- **Request body:** Positional MessagePack array of arguments (e.g., `[41]` for `increment(n: i64)`).
- **Response envelope:**
  - `[0, value]` — `Ok` (`200`, `application/msgpack`).
  - `[1, err]` — `Err` (`200`, `application/msgpack`).
  - `[2, message]` — protocol or internal worker error (`500`).
  - Top-level `Result[T, E]` (including `Result[T, RpcError]`) emits `[0, v]` / `[1, e]` directly without double-wrapping.
- **Supported wire types:**
  - `()` -> `nil`, `bool`, `i64`, `f64`, `String` -> `str`, `Vec[u8]` -> raw `bin`, `Vec[T]` -> array.
  - `Option[T]` -> `nil` or `T`; nested `Option[Option[T]]` wraps `Some(v)` as `[v]`.
  - `Result[T, E]` -> `[0, v]` or `[1, e]`.
  - Tuples and local named `type` records -> positional array in declaration order.
  - Local `enum` -> `[tag]` or `[tag, field0, ...]` using 0-based variant tag.
- **Rejected boundary types:** `Fs`, `Db`, `Shell`, `Console`, `Sys`, `Io`, `Clock`, `Async`, `Regex`, `BigInt`, `RawPtr`, `File`, `Path`, function/closure types, and `!`.

## 4. Persistent Worker Framing (`stdin` / `stdout`)

- Host keeps `<dist_dir>/rpc_server` resident and exchanges frames prefixed with a **4-byte little-endian `u32` length** (`MAX_FRAME_LEN = 16 MiB`).
- Request frame payload: `[route, args]` (`route` = `"<mod>/<fn>"`, `args` = validated MessagePack argument array).
- Worker exits cleanly on `stdin` EOF; on frame or process failure the host resets the worker and auto-restarts it on the next request.

## 5. UI Layer (`web::dom`, `web::tea`) & Bootstrap Assets

- **`web::dom`** (pure, XSS-safe HTML rendering):
  - Tags: `main`, `div`, `section`, `header`, `footer`, `h1`, `h2`, `h3`, `p`, `span`, `ul`, `li`, `button`, `a`, `text`, `empty`.
  - Attributes: `attr(name, value)`, `class(v)`, `id(v)`, `disabled(enabled)`.
  - Dynamic comment-anchored slots:
    - `when(slot_id, cond, || node)` / `switch_branch(slot_id, branch_key, || node)` -> `<!--when:<slot>:<branch>-->...<!--/when:<slot>-->`.
    - `each_keyed(slot_id, items, key_of, render)` -> `<!--each:<slot>-->` with `<!--key:<k>-->...<!--/key:<k>-->` entries (paired with LIS diffing via `gobln-rt-web`'s `plan_keyed_diff`: `Keep`, `Insert`, `Move`, `Remove`).
  - `render_html(node)` escapes text and attribute values.
- **`web::tea`**:
  - `effect Tea { fn dispatch(msg: String); }` and dirty-tracking `Cell[T]` (`cell`, `get`, `set`, `is_dirty`, `clear_dirty`, `map`).
- **Generated `<dist_dir>/index.html` and `<dist_dir>/app.js`**:
  - ES module loading `WebAssembly.instantiateStreaming(fetch("/client.wasm"), imports)`.
  - Host imports under `env`: `rpc_call`, `dom_replace_anchor`, `console_error`.
  - Click delegation on `#app` forwards `[data-gob-click]` values to `gob_dispatch`; expects exports `memory`, `gob_alloc`, `gob_free`, `gob_mount`, `gob_dispatch`, and `gob_on_rpc`.

```gobln
// src/client/app.gob
use web::dom::{main, h1, p, button, text, class, id, when, render_html};
use web::tea::{cell, get, set};

fn render_counter(count: i64, loading: bool) -> String {
  let tree = main(
    [id("app"), class("counter")],
    [
      h1([], [text("Gobln Counter")]),
      p([class("count")], [text("Count: {count}")]),
      when("loading", loading, || p([class("loading")], [text("Updating...")])),
      button([], [text("+1")]),
    ],
  );
  render_html(tree)
}

fn main() {
  let c0 = cell(0);
  let c1 = set(c0, get(c0) + 1);
  let _html = render_counter(get(c1), false);
}
```

## 6. CLI Workflow & Reference Example

- **`gob build`** — validates RPC boundaries and client effects, compiles `client.wasm` and `rpc_server`, and writes `index.html`, `app.js`, and `__rpc_dispatch.gob` to `<dist_dir>`.
- **`gob run`** — builds and starts `gobln-rt-web` serving static files from `<dist_dir>` (with SPA fallback for extensionless `GET` routes) and dispatching `POST /_rpc/<mod>/<fn>`.
- **Reference example:** `examples/web_counter/`.
