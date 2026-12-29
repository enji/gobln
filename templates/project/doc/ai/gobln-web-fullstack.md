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
  - Emits standalone Wasm if `fn main()` is present; without `fn main()`, reactor mode auto-exports any defined `gob_mount`, `gob_dispatch`, and `gob_on_rpc` alongside `gob_alloc(size, 1)`, `gob_free(ptr, size, 1)`, and `memory`.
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

## 5. UI Layer (`web::dom`, `web::tea`) & Pure-TEA Host ABI (`APP_JS`)

- **`web::dom`** (pure, XSS-safe HTML rendering):
  - Tags: `main`, `div`, `section`, `header`, `footer`, `h1`, `h2`, `h3`, `p`, `span`, `ul`, `li`, `button`, `a`, `text`, `empty`; attrs: `attr`, `class`, `id`, `disabled`.
  - Anchors: `when` / `switch_branch` (`<!--when:<slot>:<branch>-->...<!--/when:<slot>-->`) and `each_keyed` (`<!--each:<slot>-->` with `<!--key:<k>-->...<!--/key:<k>-->`, paired with LIS `plan_keyed_diff`: `Keep`, `Insert`, `Move`, `Remove`).
  - `render_html(node)` escapes text and attribute values.
- **`web::tea`**: `effect Tea { fn dispatch(msg: String); }` and `Cell[T]` (`cell`, `get`, `set`, `is_dirty`, `clear_dirty`, `map`).
- **Bootstrap (`<dist_dir>/index.html`, `<dist_dir>/app.js`):**
  - Loads `WebAssembly.instantiateStreaming(fetch("/client.wasm"), imports)` and delegates `#app` clicks on `[data-gob-click]` to `gob_dispatch`.
  - `imports.env` hooks: `dom_mount(ptr, len)`, `dom_set_text(slotPtr, slotLen, textPtr, textLen)` (`[data-gob-slot]`, `textContent`), `dom_replace_anchor`, `rpc_call`, `console_error`.
  - Allocator ABI: `gob_alloc(size, 1)` and `gob_free(ptr, size, 1)` (byte alignment `1`).
  - Host state & command dispatcher: `stateBytes` (`Uint8Array | null`) holds opaque serialized TEA state across calls; `applyResult(nextState, cmds)` / `runTeaResult([nextState, cmds])` dispatch commands via `dispatchCmd`:

| Tag | Command            | Shape                           | Host Action                                    |
| :-- | :----------------- | :------------------------------ | :--------------------------------------------- |
| `0` | `DomMount`         | `[0, html]`                     | `root.innerHTML = html; indexComments(root);`  |
| `1` | `DomSetText`       | `[1, slot, text]`               | Updates `[data-gob-slot]` `textContent = text` |
| `2` | `DomReplaceAnchor` | `[2, slot, branch, html]`       | Replaces `<!--when:<slot>:<branch>-->` slot    |
| `3` | `RpcCall`          | `[3, req_id, path, body_bytes]` | `POST` MessagePack -> invokes `gob_on_rpc`     |
| `4` | `ConsoleError`     | `[4, message]`                  | `console.error(message)`                       |

```gobln
// Pure TEA skeleton (src/client/app.gob)
type Model = (count: i64, loading: bool);
enum Msg { Inc }
enum Cmd {
  DomMount(String),
  DomSetText(String, String),
  DomReplaceAnchor(String, String, String),
  RpcCall(i64, String, Vec[u8]),
  ConsoleError(String),
}

fn init() -> (Model, Vec[Cmd]) {
  let m = Model(count: 0, loading: false);
  let cmds: Vec[Cmd] = [Cmd::DomMount(view(m))];
  (m, cmds)
}

fn update(msg: Msg, model: Model) -> (Model, Vec[Cmd]) {
  match msg {
    Msg::Inc -> if model.loading {
      let empty: Vec[Cmd] = vec::new[Cmd]();
      (model, empty)
    } else {
      let next = Model(count: model.count, loading: true);
      let cmds: Vec[Cmd] = [
        Cmd::DomReplaceAnchor("loading", "true", _loading_html()),
        Cmd::RpcCall(1, "/_rpc/counter/increment", _encode_i64_arg(model.count)),
      ];
      (next, cmds)
    },
  }
}
```

## 6. CLI Workflow & Reference Example

- **`gob build`** — validates RPC boundaries and client effects, compiles `client.wasm` and `rpc_server`, and writes `index.html`, `app.js`, and `__rpc_dispatch.gob` to `<dist_dir>`.
- **`gob run`** — builds and starts `gobln-rt-web` serving static files from `<dist_dir>` (with SPA fallback for extensionless `GET` routes) and dispatching `POST /_rpc/<mod>/<fn>`.
- **Reference example:** `examples/web_counter/`.
