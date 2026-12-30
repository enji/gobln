use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gobln_rt_web::{MSGPACK_CONTENT_TYPE, Value, decode, encode};

static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

fn free_local_addr() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local_addr").to_string()
}

fn send_http(addr: &str, request: &[u8]) -> (String, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).expect("connect to gob run");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set read timeout");
    let sep_pos = request
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("request HTTP separator");
    let req_head = &request[..sep_pos];
    let has_connection = req_head
        .windows(11)
        .any(|w| w.eq_ignore_ascii_case(b"connection:"));
    if has_connection {
        stream.write_all(request).expect("write HTTP request");
    } else {
        stream.write_all(req_head).expect("write request head");
        stream
            .write_all(b"\r\nConnection: close")
            .expect("write Connection: close");
        stream
            .write_all(&request[sep_pos..])
            .expect("write request body");
    }
    stream.flush().expect("flush");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read HTTP response");
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP separator");
    let head = String::from_utf8(raw[..sep].to_vec()).expect("utf-8 head");
    (head, raw[sep + 4..].to_vec())
}

fn wait_for_server(addr: &str, child: &mut Child) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("try_wait") {
            let mut err = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                let _ = stderr.read_to_string(&mut err);
            }
            panic!("gob run exited early ({status}):\n{err}");
        }
        if TcpStream::connect(addr).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    panic!("timed out waiting for gob run on {addr}");
}

fn temp_project(tag: &str) -> PathBuf {
    let id = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_web_fullstack_e2e_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src/client")).expect("mkdir client");
    fs::create_dir_all(dir.join("src/server")).expect("mkdir server");
    dir
}

#[test]
fn gob_build_web_fullstack_emits_index_app_js_client_wasm_and_rpc_server() {
    let proj = temp_project("build_ok");
    let addr = free_local_addr();
    fs::write(
        proj.join("gob.toml"),
        format!(
            r#"
[package]
name = "counter"
version = "0.1.0"
kind = "web-fullstack"

[web]
bind = "{addr}"
client_entry = "src/client/app.gob"
server_dir = "src/server"
dist_dir = "target/web"
"#
        ),
    )
    .expect("write gob.toml");
    fs::write(
        proj.join("src/server/counter.gob"),
        r#"
fn _helper(x: i64) -> i64 {
  x
}

fn increment(n: i64) -> i64 {
  _helper(n + 1)
}
"#,
    )
    .expect("write counter.gob");
    fs::write(
        proj.join("src/server/types.gob"),
        r#"
type Todo = (id: i64, title: String);

enum Status {
  Idle,
  Label(code: i64, text: String),
}

enum RpcError {
  NotFound,
  BadRequest(String),
  Internal(String),
}

fn echo_opt(v: Option[i64]) -> Option[i64] {
  v
}

fn echo_vec(xs: Vec[i64]) -> Vec[i64] {
  xs
}

fn echo_todo(t: Todo) -> Todo {
  t
}

fn echo_status(s: Status) -> Status {
  s
}

fn checked_inc(n: i64) -> Result[i64, RpcError] {
  if n < 0 {
    Err(RpcError::BadRequest("negative"))
  } else {
    Ok(n + 1)
  }
}
"#,
    )
    .expect("write types.gob");
    fs::write(
        proj.join("src/client/app.gob"),
        r#"
use web::dom::{h1, text, render_html};

fn gob_mount() -> Vec[u8] {
  let _html = render_html(h1([], [text("Counter")]));
  [0x92u8, 0x00u8, 0x90u8]
}
"#,
    )
    .expect("write app.gob");

    let gob = env!("CARGO_BIN_EXE_gob");
    let out = Command::new(gob)
        .args(["build"])
        .current_dir(&proj)
        .output()
        .expect("run gob build");
    assert!(
        out.status.success(),
        "gob build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("6 RPC endpoint(s)"), "{stdout}");

    let dist = proj.join("target/web");
    let index_html = fs::read_to_string(dist.join("index.html")).expect("read index.html");
    let app_js = fs::read_to_string(dist.join("app.js")).expect("read app.js");
    let wasm = fs::read(dist.join("client.wasm")).expect("read client.wasm");
    let rpc_gob = fs::read_to_string(dist.join("__rpc_dispatch.gob")).expect("read dispatcher");
    let rpc_bin = dist.join("rpc_server");

    assert!(index_html.contains("<title>counter</title>"), "{index_html}");
    assert!(
        index_html.contains("<script type=\"module\" src=\"/app.js\"></script>"),
        "{index_html}"
    );
    assert!(app_js.contains("rpc_call"), "{app_js}");
    assert!(app_js.contains("gob_mount"), "{app_js}");
    assert!(wasm.starts_with(b"\0asm"), "invalid wasm header");
    assert!(rpc_gob.contains("counter/increment"), "{rpc_gob}");
    assert!(rpc_bin.is_file(), "expected rpc_server binary");

    // Start `gob run` and verify real MessagePack RPC round trip + validation errors.
    let mut child = Command::new(gob)
        .args(["run"])
        .current_dir(&proj)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn gob run");
    wait_for_server(&addr, &mut child);

    // 1. Consecutive real RPC round trips on the persistent worker: [41] -> [0, 42], [42] -> [0, 43]
    for (input_n, expected_n) in [(41, 42), (42, 43)] {
        let ok_body = encode(&Value::Array(vec![Value::Int(input_n)]));
        let mut ok_req = format!(
            "POST /_rpc/counter/increment HTTP/1.1\r\nHost: localhost\r\nContent-Type: {MSGPACK_CONTENT_TYPE}\r\nContent-Length: {}\r\n\r\n",
            ok_body.len()
        )
        .into_bytes();
        ok_req.extend_from_slice(&ok_body);
        let (head, body) = send_http(&addr, &ok_req);
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "head={head}\nbody={body:?}");
        assert!(
            head.to_ascii_lowercase()
                .contains(&format!("content-type: {MSGPACK_CONTENT_TYPE}\r\n")),
            "{head}"
        );
        assert_eq!(
            decode(&body).expect("decode RPC response"),
            Value::Array(vec![Value::Int(0), Value::Int(expected_n)])
        );
    }
    let ok_body = encode(&Value::Array(vec![Value::Int(41)]));

    // 2. Wrong Content-Type -> 415 Unsupported Media Type (CSRF guard)
    let mut bad_ct_req = format!(
        "POST /_rpc/counter/increment HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        ok_body.len()
    )
    .into_bytes();
    bad_ct_req.extend_from_slice(&ok_body);
    let (bad_ct_head, _) = send_http(&addr, &bad_ct_req);
    assert!(
        bad_ct_head.starts_with("HTTP/1.1 415 Unsupported Media Type\r\n"),
        "{bad_ct_head}"
    );

    // 3. Non-array body -> 400
    let non_arr = encode(&Value::Int(41));
    let mut non_arr_req = format!(
        "POST /_rpc/counter/increment HTTP/1.1\r\nHost: localhost\r\nContent-Type: {MSGPACK_CONTENT_TYPE}\r\nContent-Length: {}\r\n\r\n",
        non_arr.len()
    )
    .into_bytes();
    non_arr_req.extend_from_slice(&non_arr);
    let (non_arr_head, _) = send_http(&addr, &non_arr_req);
    assert!(non_arr_head.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{non_arr_head}");

    // 4. Wrong arity -> 400
    let wrong_arity = encode(&Value::Array(vec![Value::Int(1), Value::Int(2)]));
    let mut arity_req = format!(
        "POST /_rpc/counter/increment HTTP/1.1\r\nHost: localhost\r\nContent-Type: {MSGPACK_CONTENT_TYPE}\r\nContent-Length: {}\r\n\r\n",
        wrong_arity.len()
    )
    .into_bytes();
    arity_req.extend_from_slice(&wrong_arity);
    let (arity_head, _) = send_http(&addr, &arity_req);
    assert!(arity_head.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{arity_head}");

    // 5. Private function -> 404
    let mut priv_req = format!(
        "POST /_rpc/counter/_helper HTTP/1.1\r\nHost: localhost\r\nContent-Type: {MSGPACK_CONTENT_TYPE}\r\nContent-Length: {}\r\n\r\n",
        ok_body.len()
    )
    .into_bytes();
    priv_req.extend_from_slice(&ok_body);
    let (priv_head, _) = send_http(&addr, &priv_req);
    assert!(priv_head.starts_with("HTTP/1.1 404 Not Found\r\n"), "{priv_head}");

    let call_rpc = |route: &str, args: Vec<Value>| -> Value {
        let payload = encode(&Value::Array(args));
        let mut req = format!(
            "POST /_rpc/{route} HTTP/1.1\r\nHost: localhost\r\nContent-Type: {MSGPACK_CONTENT_TYPE}\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        )
        .into_bytes();
        req.extend_from_slice(&payload);
        let (head, resp_body) = send_http(&addr, &req);
        assert!(
            head.starts_with("HTTP/1.1 200 OK\r\n"),
            "route={route} head={head} body={}",
            String::from_utf8_lossy(&resp_body)
        );
        assert!(
            head.to_ascii_lowercase()
                .contains(&format!("content-type: {MSGPACK_CONTENT_TYPE}\r\n")),
            "{head}"
        );
        decode(&resp_body).expect("decode RPC response")
    };

    // 6. Option[i64]: Some(41) -> [0, 41], None -> [0, Nil]
    assert_eq!(
        call_rpc("types/echo_opt", vec![Value::Int(41)]),
        Value::Array(vec![Value::Int(0), Value::Int(41)])
    );
    assert_eq!(
        call_rpc("types/echo_opt", vec![Value::Nil]),
        Value::Array(vec![Value::Int(0), Value::Nil])
    );

    // 7. Vec[i64]: [] and [1, 2, 3]
    assert_eq!(
        call_rpc("types/echo_vec", vec![Value::Array(vec![])]),
        Value::Array(vec![Value::Int(0), Value::Array(vec![])])
    );
    assert_eq!(
        call_rpc(
            "types/echo_vec",
            vec![Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)])]
        ),
        Value::Array(vec![
            Value::Int(0),
            Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)])
        ])
    );

    // 8. Named tuple: Todo(1, "buy milk") -> [1, "buy milk"]
    let todo = Value::Array(vec![Value::Int(1), Value::Str("buy milk".to_string())]);
    assert_eq!(
        call_rpc("types/echo_todo", vec![todo.clone()]),
        Value::Array(vec![Value::Int(0), todo])
    );

    // 9. Local enum: Idle -> [0], Label(42, "ok") -> [1, 42, "ok"]
    let idle = Value::Array(vec![Value::Int(0)]);
    let label = Value::Array(vec![
        Value::Int(1),
        Value::Int(42),
        Value::Str("ok".to_string()),
    ]);
    assert_eq!(
        call_rpc("types/echo_status", vec![idle.clone()]),
        Value::Array(vec![Value::Int(0), idle])
    );
    assert_eq!(
        call_rpc("types/echo_status", vec![label.clone()]),
        Value::Array(vec![Value::Int(0), label])
    );

    // 10. Result[i64, RpcError]: Ok(42) -> [0, 42], Err(BadRequest("negative")) -> [1, [1, "negative"]] (no double-wrap!)
    assert_eq!(
        call_rpc("types/checked_inc", vec![Value::Int(41)]),
        Value::Array(vec![Value::Int(0), Value::Int(42)])
    );
    assert_eq!(
        call_rpc("types/checked_inc", vec![Value::Int(-1)]),
        Value::Array(vec![
            Value::Int(1),
            Value::Array(vec![Value::Int(1), Value::Str("negative".to_string())]),
        ])
    );

    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_dir_all(&proj);
}

#[test]
fn gob_build_web_fullstack_rejects_client_fs_and_server_closure_rpc() {
    // 1. Client using `Fs` must fail.
    let proj_fs = temp_project("client_fs");
    fs::write(
        proj_fs.join("gob.toml"),
        "[package]\nname = \"bad\"\nkind = \"web-fullstack\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj_fs.join("src/client/app.gob"),
        "fn main() with(Fs) { let _ = Fs::exists(\"x\"); }\n",
    )
    .expect("write app.gob");

    let gob = env!("CARGO_BIN_EXE_gob");
    let out_fs = Command::new(gob)
        .args(["build"])
        .current_dir(&proj_fs)
        .output()
        .expect("run gob build");
    assert!(!out_fs.status.success(), "client Fs must fail");
    let err_fs = String::from_utf8_lossy(&out_fs.stderr);
    assert!(err_fs.contains("server-only effect `Fs`"), "{err_fs}");
    let _ = fs::remove_dir_all(&proj_fs);

    // 2. Server RPC taking closure must fail.
    let proj_cb = temp_project("server_cb");
    fs::write(
        proj_cb.join("gob.toml"),
        "[package]\nname = \"bad\"\nkind = \"web-fullstack\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj_cb.join("src/server/api.gob"),
        "fn run(f: fn(i64) -> i64) -> i64 { f(1) }\n",
    )
    .expect("write api.gob");
    fs::write(
        proj_cb.join("src/client/app.gob"),
        "fn gob_mount() -> Vec[u8] { [0x92u8, 0xc0u8, 0x90u8] }\n",
    )
    .expect("write app.gob");

    let out_cb = Command::new(gob)
        .args(["build"])
        .current_dir(&proj_cb)
        .output()
        .expect("run gob build");
    assert!(!out_cb.status.success(), "closure RPC must fail");
    let err_cb = String::from_utf8_lossy(&out_cb.stderr);
    assert!(err_cb.contains("not MessagePack-serializable"), "{err_cb}");
    let _ = fs::remove_dir_all(&proj_cb);

    // 3. `fn main()` in a web-fullstack client must fail (reactor mode required).
    let proj_main = temp_project("client_main");
    fs::write(
        proj_main.join("gob.toml"),
        "[package]\nname = \"bad\"\nkind = \"web-fullstack\"\n",
    )
    .expect("write gob.toml");
    fs::write(proj_main.join("src/client/app.gob"), "fn main() {}\n").expect("write app.gob");
    let out_main = Command::new(gob)
        .args(["build"])
        .current_dir(&proj_main)
        .output()
        .expect("run gob build");
    assert!(!out_main.status.success(), "client fn main() must fail");
    let err_main = String::from_utf8_lossy(&out_main.stderr);
    assert!(err_main.contains("must use reactor mode"), "{err_main}");
    let _ = fs::remove_dir_all(&proj_main);
}

fn read_uleb128(bytes: &[u8], pos: &mut usize) -> u32 {
    let mut result = 0u32;
    let mut shift = 0u32;
    loop {
        let byte = bytes[*pos];
        *pos += 1;
        result |= ((byte & 0x7f) as u32) << shift;
        if byte & 0x80 == 0 {
            return result;
        }
        shift += 7;
    }
}

fn parse_wasm_export_names(wasm: &[u8]) -> Vec<String> {
    assert!(wasm.len() >= 8 && &wasm[..4] == b"\0asm", "invalid wasm header");
    let mut pos = 8usize;
    let mut names = Vec::new();
    while pos < wasm.len() {
        let section_id = wasm[pos];
        pos += 1;
        let section_len = read_uleb128(wasm, &mut pos) as usize;
        let section_end = pos + section_len;
        if section_id == 7 {
            let count = read_uleb128(wasm, &mut pos);
            for _ in 0..count {
                let name_len = read_uleb128(wasm, &mut pos) as usize;
                let name = std::str::from_utf8(&wasm[pos..pos + name_len])
                    .expect("utf-8 export name")
                    .to_string();
                pos += name_len;
                let _kind = wasm[pos];
                pos += 1;
                let _index = read_uleb128(wasm, &mut pos);
                names.push(name);
            }
            break;
        }
        pos = section_end;
    }
    names
}

#[test]
fn gob_build_web_fullstack_reactor_exports_lifecycle_hooks() {
    let proj = temp_project("reactor_exports");
    fs::write(
        proj.join("gob.toml"),
        "[package]\nname = \"reactor_app\"\nversion = \"0.1.0\"\nkind = \"web-fullstack\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj.join("src/client/app.gob"),
        r#"
fn gob_mount() -> i32 { 0 }
fn gob_dispatch(ptr: i32, len: i32) -> i32 { ptr + len }
fn gob_on_rpc(req_id: i32, status: i32, ptr: i32, len: i32) -> i32 { req_id + status + ptr + len }
"#,
    )
    .expect("write reactor app.gob");

    let gob = env!("CARGO_BIN_EXE_gob");
    let out = Command::new(gob)
        .args(["build"])
        .current_dir(&proj)
        .output()
        .expect("run gob build");
    assert!(
        out.status.success(),
        "gob build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let wasm = fs::read(proj.join("target/web/client.wasm")).expect("read client.wasm");
    assert!(wasm.starts_with(b"\0asm"), "invalid wasm header");
    let imports = parse_wasm_imports(&wasm);
    assert!(
        !imports.iter().any(|(m, _)| m == "wasi_snapshot_preview1"),
        "reactor client.wasm must not import wasi_snapshot_preview1: {imports:?}"
    );
    let exports = parse_wasm_export_names(&wasm);
    for expected in [
        "gob_mount",
        "gob_dispatch",
        "gob_on_rpc",
        "gob_alloc",
        "gob_free",
        "memory",
    ] {
        assert!(
            exports.iter().any(|name| name == expected),
            "missing Wasm export `{expected}` in {exports:?}"
        );
    }

    let _ = fs::remove_dir_all(&proj);
}

fn parse_wasm_export_signature(wasm: &[u8], export_name: &str) -> (Vec<u8>, Vec<u8>) {
    assert!(wasm.len() >= 8 && &wasm[..4] == b"\0asm", "invalid wasm header");
    let mut pos = 8usize;
    let mut types: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut import_func_count = 0u32;
    let mut func_type_indices: Vec<u32> = Vec::new();
    let mut target_func_idx: Option<u32> = None;

    while pos < wasm.len() {
        let section_id = wasm[pos];
        pos += 1;
        let section_len = read_uleb128(wasm, &mut pos) as usize;
        let section_end = pos + section_len;
        match section_id {
            1 => {
                let count = read_uleb128(wasm, &mut pos);
                for _ in 0..count {
                    let form = wasm[pos];
                    pos += 1;
                    assert_eq!(form, 0x60, "expected functype 0x60");
                    let pcount = read_uleb128(wasm, &mut pos) as usize;
                    let params = wasm[pos..pos + pcount].to_vec();
                    pos += pcount;
                    let rcount = read_uleb128(wasm, &mut pos) as usize;
                    let results = wasm[pos..pos + rcount].to_vec();
                    pos += rcount;
                    types.push((params, results));
                }
            }
            2 => {
                let count = read_uleb128(wasm, &mut pos);
                for _ in 0..count {
                    let mlen = read_uleb128(wasm, &mut pos) as usize;
                    pos += mlen;
                    let flen = read_uleb128(wasm, &mut pos) as usize;
                    pos += flen;
                    let kind = wasm[pos];
                    pos += 1;
                    match kind {
                        0 => {
                            let _ty_idx = read_uleb128(wasm, &mut pos);
                            import_func_count += 1;
                        }
                        1 => {
                            pos += 1; // elem_type
                            let flags = wasm[pos];
                            pos += 1;
                            let _min = read_uleb128(wasm, &mut pos);
                            if flags & 1 != 0 {
                                let _max = read_uleb128(wasm, &mut pos);
                            }
                        }
                        2 => {
                            let flags = wasm[pos];
                            pos += 1;
                            let _min = read_uleb128(wasm, &mut pos);
                            if flags & 1 != 0 {
                                let _max = read_uleb128(wasm, &mut pos);
                            }
                        }
                        3 => {
                            pos += 2; // val_type + mutability
                        }
                        other => panic!("unexpected import kind {other}"),
                    }
                }
            }
            3 => {
                let count = read_uleb128(wasm, &mut pos);
                for _ in 0..count {
                    func_type_indices.push(read_uleb128(wasm, &mut pos));
                }
            }
            7 => {
                let count = read_uleb128(wasm, &mut pos);
                for _ in 0..count {
                    let nlen = read_uleb128(wasm, &mut pos) as usize;
                    let name = std::str::from_utf8(&wasm[pos..pos + nlen]).expect("utf-8 export");
                    pos += nlen;
                    let kind = wasm[pos];
                    pos += 1;
                    let idx = read_uleb128(wasm, &mut pos);
                    if kind == 0 && name == export_name {
                        target_func_idx = Some(idx);
                    }
                }
            }
            _ => {}
        }
        pos = section_end;
    }

    let func_idx = target_func_idx.unwrap_or_else(|| panic!("missing export `{export_name}`"));
    let local_idx = (func_idx - import_func_count) as usize;
    let ty_idx = func_type_indices[local_idx] as usize;
    types[ty_idx].clone()
}

#[test]
fn gob_build_web_fullstack_reactor_vec_u8_export_returns_packed_i64() {
    let proj = temp_project("reactor_vec_u8");
    fs::write(
        proj.join("gob.toml"),
        "[package]\nname = \"reactor_vec_app\"\nversion = \"0.1.0\"\nkind = \"web-fullstack\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj.join("src/client/app.gob"),
        r#"
fn gob_mount() -> Vec[u8] { [0x92u8, 0x00u8, 0x90u8] }
fn ping(x: i32) -> i32 { x + 1 }
"#,
    )
    .expect("write reactor vec app.gob");

    let gob = env!("CARGO_BIN_EXE_gob");
    let out = Command::new(gob)
        .args(["build"])
        .current_dir(&proj)
        .output()
        .expect("run gob build");
    assert!(
        out.status.success(),
        "gob build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let wasm = fs::read(proj.join("target/web/client.wasm")).expect("read client.wasm");
    assert!(wasm.starts_with(b"\0asm"), "invalid wasm header");
    let imports = parse_wasm_imports(&wasm);
    assert!(
        !imports.iter().any(|(m, _)| m == "wasi_snapshot_preview1"),
        "reactor client.wasm must not import wasi_snapshot_preview1: {imports:?}"
    );
    let exports = parse_wasm_export_names(&wasm);
    for expected in ["gob_mount", "gob_alloc", "gob_free", "memory"] {
        assert!(
            exports.iter().any(|name| name == expected),
            "missing Wasm export `{expected}` in {exports:?}"
        );
    }

    // `Vec[u8]` export is wrapped end-to-end into `() -> i64` (0x7e = Wasm i64).
    assert_eq!(
        parse_wasm_export_signature(&wasm, "gob_mount"),
        (vec![], vec![0x7e])
    );

    let _ = fs::remove_dir_all(&proj);
}

fn parse_wasm_imports(wasm: &[u8]) -> Vec<(String, String)> {
    assert!(wasm.len() >= 8 && &wasm[..4] == b"\0asm", "invalid wasm header");
    let mut pos = 8usize;
    let mut imports = Vec::new();
    while pos < wasm.len() {
        let section_id = wasm[pos];
        pos += 1;
        let section_len = read_uleb128(wasm, &mut pos) as usize;
        let section_end = pos + section_len;
        if section_id == 2 {
            let count = read_uleb128(wasm, &mut pos);
            for _ in 0..count {
                let mlen = read_uleb128(wasm, &mut pos) as usize;
                let module = std::str::from_utf8(&wasm[pos..pos + mlen])
                    .expect("utf-8 import module")
                    .to_string();
                pos += mlen;
                let flen = read_uleb128(wasm, &mut pos) as usize;
                let field = std::str::from_utf8(&wasm[pos..pos + flen])
                    .expect("utf-8 import field")
                    .to_string();
                pos += flen;
                let kind = wasm[pos];
                pos += 1;
                match kind {
                    0 => {
                        let _ty_idx = read_uleb128(wasm, &mut pos);
                    }
                    1 => {
                        pos += 1;
                        let flags = wasm[pos];
                        pos += 1;
                        let _min = read_uleb128(wasm, &mut pos);
                        if flags & 1 != 0 {
                            let _max = read_uleb128(wasm, &mut pos);
                        }
                    }
                    2 => {
                        let flags = wasm[pos];
                        pos += 1;
                        let _min = read_uleb128(wasm, &mut pos);
                        if flags & 1 != 0 {
                            let _max = read_uleb128(wasm, &mut pos);
                        }
                    }
                    3 => {
                        pos += 2;
                    }
                    other => panic!("unexpected import kind {other}"),
                }
                imports.push((module, field));
            }
            break;
        }
        pos = section_end;
    }
    imports
}

#[test]
fn gob_build_web_fullstack_reactor_tea_vec_u8_abi_signatures() {
    let proj = temp_project("reactor_tea_abi");
    fs::write(
        proj.join("gob.toml"),
        "[package]\nname = \"reactor_tea_app\"\nversion = \"0.1.0\"\nkind = \"web-fullstack\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj.join("src/client/app.gob"),
        r#"
fn gob_mount() -> Vec[u8] {
  [0x92u8, 0x00u8, 0x90u8]
}

fn gob_dispatch(state: Vec[u8], ev: Vec[u8]) -> Vec[u8] {
  let _ = ev;
  state
}

fn gob_on_rpc(req_id: i32, status: i32, state: Vec[u8], body: Vec[u8]) -> Vec[u8] {
  let _ = req_id;
  let _ = status;
  let _ = body;
  state
}
"#,
    )
    .expect("write reactor tea app.gob");

    let gob = env!("CARGO_BIN_EXE_gob");
    let out = Command::new(gob)
        .args(["build"])
        .current_dir(&proj)
        .output()
        .expect("run gob build");
    assert!(
        out.status.success(),
        "gob build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let wasm = fs::read(proj.join("target/web/client.wasm")).expect("read client.wasm");
    assert!(wasm.starts_with(b"\0asm"), "invalid wasm header");
    let imports = parse_wasm_imports(&wasm);
    assert!(
        !imports.iter().any(|(m, _)| m == "wasi_snapshot_preview1"),
        "reactor client.wasm must not import wasi_snapshot_preview1: {imports:?}"
    );
    let exports = parse_wasm_export_names(&wasm);
    for expected in [
        "gob_mount",
        "gob_dispatch",
        "gob_on_rpc",
        "gob_alloc",
        "gob_free",
        "memory",
    ] {
        assert!(
            exports.iter().any(|name| name == expected),
            "missing Wasm export `{expected}` in {exports:?}"
        );
    }

    // Wasm valtype bytes: 0x7f = i32, 0x7e = i64.
    assert_eq!(
        parse_wasm_export_signature(&wasm, "gob_mount"),
        (vec![], vec![0x7e])
    );
    assert_eq!(
        parse_wasm_export_signature(&wasm, "gob_dispatch"),
        (vec![0x7f, 0x7f, 0x7f, 0x7f], vec![0x7e])
    );
    assert_eq!(
        parse_wasm_export_signature(&wasm, "gob_on_rpc"),
        (vec![0x7f, 0x7f, 0x7f, 0x7f, 0x7f, 0x7f], vec![0x7e])
    );

    let _ = fs::remove_dir_all(&proj);
}

#[test]
fn gob_build_web_frontend_primary_fallback_and_rejects_main_or_server() {
    let gob = env!("CARGO_BIN_EXE_gob");

    // 1. Primary default `src/app.gob`: builds index.html, app.js, client.wasm only (no rpc_server / __rpc_dispatch.gob).
    let proj_primary = temp_project("frontend_primary");
    let _ = fs::remove_dir_all(proj_primary.join("src/client"));
    fs::write(
        proj_primary.join("gob.toml"),
        "[package]\nname = \"fe_app\"\nversion = \"0.1.0\"\nkind = \"web-frontend\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj_primary.join("src/app.gob"),
        "fn gob_mount() -> Vec[u8] { [0x92u8, 0xc0u8, 0x90u8] }\n",
    )
    .expect("write src/app.gob");
    let out = Command::new(gob)
        .args(["build"])
        .current_dir(&proj_primary)
        .output()
        .expect("run gob build");
    assert!(
        out.status.success(),
        "web-frontend primary build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Built web-frontend app:"), "{stdout}");
    let dist = proj_primary.join("target/web");
    assert!(dist.join("index.html").is_file());
    assert!(dist.join("app.js").is_file());
    assert!(dist.join("client.wasm").is_file());
    assert!(!dist.join("rpc_server").exists());
    assert!(!dist.join("__rpc_dispatch.gob").exists());
    let wasm = fs::read(dist.join("client.wasm")).expect("read client.wasm");
    let imports = parse_wasm_imports(&wasm);
    assert!(
        !imports.iter().any(|(m, _)| m == "wasi_snapshot_preview1"),
        "web-frontend client.wasm must not import wasi_snapshot_preview1: {imports:?}"
    );
    let _ = fs::remove_dir_all(&proj_primary);

    // 2. Fallback `src/client/app.gob` when `src/app.gob` is absent.
    let proj_fb = temp_project("frontend_fallback");
    fs::write(
        proj_fb.join("gob.toml"),
        "[package]\nname = \"fe_fb\"\nversion = \"0.1.0\"\nkind = \"web-frontend\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj_fb.join("src/client/app.gob"),
        "fn gob_mount() -> Vec[u8] { [0x92u8, 0xc0u8, 0x90u8] }\n",
    )
    .expect("write src/client/app.gob");
    let out_fb = Command::new(gob)
        .args(["build"])
        .current_dir(&proj_fb)
        .output()
        .expect("run gob build");
    assert!(
        out_fb.status.success(),
        "web-frontend fallback build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out_fb.stdout),
        String::from_utf8_lossy(&out_fb.stderr)
    );
    let _ = fs::remove_dir_all(&proj_fb);

    // 3. Reject `fn main()` in web-frontend client.
    let proj_main = temp_project("frontend_main");
    fs::write(
        proj_main.join("gob.toml"),
        "[package]\nname = \"fe_main\"\nkind = \"web-frontend\"\n",
    )
    .expect("write gob.toml");
    fs::write(proj_main.join("src/app.gob"), "fn main() {}\n").expect("write src/app.gob");
    let out_main = Command::new(gob)
        .args(["build"])
        .current_dir(&proj_main)
        .output()
        .expect("run gob build");
    assert!(!out_main.status.success(), "web-frontend fn main() must fail");
    let err_main = String::from_utf8_lossy(&out_main.stderr);
    assert!(err_main.contains("must use reactor mode"), "{err_main}");
    let _ = fs::remove_dir_all(&proj_main);

    // 4. Reject `.gob` files under `src/server/` in web-frontend project.
    let proj_srv = temp_project("frontend_server");
    fs::write(
        proj_srv.join("gob.toml"),
        "[package]\nname = \"fe_srv\"\nkind = \"web-frontend\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj_srv.join("src/app.gob"),
        "fn gob_mount() -> Vec[u8] { [0x92u8, 0xc0u8, 0x90u8] }\n",
    )
    .expect("write src/app.gob");
    fs::write(
        proj_srv.join("src/server/api.gob"),
        "fn ping() -> i64 { 1 }\n",
    )
    .expect("write src/server/api.gob");
    let out_srv = Command::new(gob)
        .args(["build"])
        .current_dir(&proj_srv)
        .output()
        .expect("run gob build");
    assert!(!out_srv.status.success(), "web-frontend src/server/*.gob must fail");
    let err_srv = String::from_utf8_lossy(&out_srv.stderr);
    assert!(err_srv.contains("web-fullstack"), "{err_srv}");
    let _ = fs::remove_dir_all(&proj_srv);
}

#[test]
fn gob_build_web_frontend_autogen_client_entry_and_rejects_unsupported_model() {
    let gob = env!("CARGO_BIN_EXE_gob");

    // 1. Auto-generated __client_entry.gob for a TEA app omitting gob_mount/gob_dispatch/gob_on_rpc.
    let proj = temp_project("frontend_autogen");
    let _ = fs::remove_dir_all(proj.join("src/client"));
    fs::write(
        proj.join("gob.toml"),
        "[package]\nname = \"fe_auto\"\nversion = \"0.1.0\"\nkind = \"web-frontend\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj.join("src/app.gob"),
        r#"
use web::tea::Cmd;

enum Mode {
  Idle,
  Active,
}

type Model = (count: i64, mode: Mode, items: Vec[String], busy: bool);

enum Msg {
  Inc,
}

fn parse_msg(s: String) -> Option[Msg] {
  if s == "inc" { Some(Msg::Inc) } else { None }
}

fn view(m: Model) -> String {
  "count={m.count}"
}

fn init() -> (Model, Vec[Cmd]) {
  let empty: Vec[String] = vec::new[String]();
  let m = Model(count: 0, mode: Mode::Idle, items: empty, busy: false);
  let cmds: Vec[Cmd] = [Cmd::DomMount(view(m))];
  (m, cmds)
}

fn update(msg: Msg, m: Model) -> (Model, Vec[Cmd]) {
  match msg {
    Msg::Inc -> {
      let next = Model(count: m.count + 1, mode: Mode::Active, items: m.items, busy: m.busy);
      let cmds: Vec[Cmd] = [Cmd::DomSetText("count", next.count.to_string())];
      (next, cmds)
    },
  }
}
"#,
    )
    .expect("write src/app.gob");

    let out = Command::new(gob)
        .args(["build"])
        .current_dir(&proj)
        .output()
        .expect("run gob build");
    assert!(
        out.status.success(),
        "autogen web-frontend build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let dist = proj.join("target/web");
    assert!(dist.join("__client_entry.gob").is_file());
    let wasm = fs::read(dist.join("client.wasm")).expect("read client.wasm");
    let imports = parse_wasm_imports(&wasm);
    assert!(
        !imports.iter().any(|(m, _)| m == "wasi_snapshot_preview1"),
        "autogen client.wasm must not import wasi_snapshot_preview1: {imports:?}"
    );
    assert_eq!(
        parse_wasm_export_signature(&wasm, "gob_mount"),
        (vec![], vec![0x7e])
    );
    assert_eq!(
        parse_wasm_export_signature(&wasm, "gob_dispatch"),
        (vec![0x7f, 0x7f, 0x7f, 0x7f], vec![0x7e])
    );
    assert_eq!(
        parse_wasm_export_signature(&wasm, "gob_on_rpc"),
        (vec![0x7f, 0x7f, 0x7f, 0x7f, 0x7f, 0x7f], vec![0x7e])
    );
    let _ = fs::remove_dir_all(&proj);

    // 2. Reject unsupported type (f64) inside Model codec generation.
    let proj_bad = temp_project("frontend_bad_model");
    let _ = fs::remove_dir_all(proj_bad.join("src/client"));
    fs::write(
        proj_bad.join("gob.toml"),
        "[package]\nname = \"fe_bad\"\nkind = \"web-frontend\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj_bad.join("src/app.gob"),
        r#"
use web::tea::Cmd;
type Model = (ratio: f64);
enum Msg { Nop }
fn view(m: Model) -> String { "" }
fn init() -> (Model, Vec[Cmd]) {
  let empty: Vec[Cmd] = vec::new[Cmd]();
  (Model(ratio: 1.0), empty)
}
fn update(msg: Msg, m: Model) -> (Model, Vec[Cmd]) {
  let _ = msg;
  let empty: Vec[Cmd] = vec::new[Cmd]();
  (m, empty)
}
"#,
    )
    .expect("write bad src/app.gob");

    let out_bad = Command::new(gob)
        .args(["build"])
        .current_dir(&proj_bad)
        .output()
        .expect("run gob build");
    assert!(!out_bad.status.success(), "unsupported Model type must fail");
    let err_bad = String::from_utf8_lossy(&out_bad.stderr);
    assert!(
        err_bad.contains("unsupported type in Model codec generation"),
        "{err_bad}"
    );
    let _ = fs::remove_dir_all(&proj_bad);
}

#[test]
fn rpc_stderr_logging_and_typed_result_failed_roundtrip() {
    let gob = env!("CARGO_BIN_EXE_gob");
    let proj = temp_project("rpc_stderr_typed_err");
    fs::create_dir_all(proj.join("src/client")).expect("mkdir client");
    fs::create_dir_all(proj.join("src/server")).expect("mkdir server");
    fs::write(
        proj.join("gob.toml"),
        r#"[package]
name = "stderr_err_demo"
version = "0.1.0"
kind = "web-fullstack"

[web]
bind = "127.0.0.1:0"
client_entry = "src/client/app.gob"
server_dir = "src/server"
dist_dir = "target/web"
"#,
    )
    .expect("write gob.toml");
    fs::write(
        proj.join("src/client/app.gob"),
        r#"
use web::tea::Cmd;
enum ApiErr {
  Invalid(String),
  DivZero,
}
type Model = (val: i64);
enum Msg { Nop }
fn view(m: Model) -> String { "" }
fn init() -> (Model, Vec[Cmd]) {
  let empty: Vec[Cmd] = vec::new[Cmd]();
  (Model(val: 0), empty)
}
fn update(msg: Msg, m: Model) -> (Model, Vec[Cmd]) {
  let _ = msg;
  let empty: Vec[Cmd] = vec::new[Cmd]();
  (m, empty)
}
"#,
    )
    .expect("write client");
    fs::write(
        proj.join("src/server/api.gob"),
        r#"
enum ApiErr {
  Invalid(String),
  DivZero,
}

fn safe_div(a: i64, b: i64) -> Result[i64, ApiErr] with(Console) {
  Console::eprintln("[api] safe_div called");
  if b == 0 {
    Console::eprintln("[api] divide by zero");
    Err(ApiErr::DivZero)
  } else {
    Ok(a / b)
  }
}

fn checked_pos(n: i64) -> i64 with(Console, Failed[ApiErr]) {
  Console::eprintln("[api] checked_pos called");
  if n < 0 {
    Failed::fail(ApiErr::Invalid("negative"))
  } else {
    n * 2
  }
}
"#,
    )
    .expect("write server api");

    let out = Command::new(gob)
        .args(["build"])
        .current_dir(&proj)
        .output()
        .expect("run gob build");
    assert!(
        out.status.success(),
        "gob build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // 1. Verify generated client entry emits typed Result[Result[T, E], String] decoders.
    let client_entry = fs::read_to_string(proj.join("target/web/__client_entry.gob"))
        .expect("read __client_entry.gob");
    assert!(
        client_entry.contains(
            "fn _rpc_dec_resp_api_safe_div(bytes: Vec[u8]) -> Result[Result[i64, ApiErr], String]"
        ),
        "missing typed Result decoder in __client_entry.gob:\n{client_entry}"
    );
    assert!(
        client_entry.contains(
            "fn _rpc_dec_resp_api_checked_pos(bytes: Vec[u8]) -> Result[Result[i64, ApiErr], String]"
        ),
        "missing typed Failed decoder in __client_entry.gob:\n{client_entry}"
    );

    // 2. Drive the compiled rpc_server worker directly: verify stdout frames remain uncorrupted
    // while stderr receives handler logs and protocol diagnostics.
    let worker_bin = proj.join("target/web/rpc_server");
    let mut child = std::process::Command::new(&worker_bin)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn rpc_server");

    let requests = vec![
        Value::Array(vec![
            Value::Str("api/safe_div".to_string()),
            Value::Array(vec![Value::Int(10), Value::Int(2)]),
        ]),
        Value::Array(vec![
            Value::Str("api/safe_div".to_string()),
            Value::Array(vec![Value::Int(10), Value::Int(0)]),
        ]),
        Value::Array(vec![
            Value::Str("api/checked_pos".to_string()),
            Value::Array(vec![Value::Int(21)]),
        ]),
        Value::Array(vec![
            Value::Str("api/checked_pos".to_string()),
            Value::Array(vec![Value::Int(-5)]),
        ]),
        Value::Array(vec![
            Value::Str("api/nope".to_string()),
            Value::Array(vec![]),
        ]),
    ];
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().expect("stdin");
        for req in &requests {
            let bytes = encode(req);
            stdin.write_all(&(bytes.len() as u32).to_le_bytes()).unwrap();
            stdin.write_all(&bytes).unwrap();
        }
    }
    let output = child.wait_with_output().expect("wait rpc_server");
    assert!(
        output.status.success(),
        "rpc_server failed:\nstderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let mut pos = 0usize;
    let mut decoded = Vec::new();
    while pos < output.stdout.len() {
        let len = u32::from_le_bytes(output.stdout[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        decoded.push(decode(&output.stdout[pos..pos + len]).expect("valid msgpack response"));
        pos += len;
    }
    assert_eq!(pos, output.stdout.len(), "trailing bytes on stdout");
    assert_eq!(decoded[0], Value::Array(vec![Value::Int(0), Value::Int(5)]));
    assert_eq!(
        decoded[1],
        Value::Array(vec![Value::Int(1), Value::Array(vec![Value::Int(1)])])
    );
    assert_eq!(decoded[2], Value::Array(vec![Value::Int(0), Value::Int(42)]));
    assert_eq!(
        decoded[3],
        Value::Array(vec![
            Value::Int(1),
            Value::Array(vec![Value::Int(0), Value::Str("negative".to_string())])
        ])
    );
    assert_eq!(
        decoded[4],
        Value::Array(vec![
            Value::Int(2),
            Value::Str("unknown RPC route".to_string())
        ])
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[api] safe_div called"), "stderr:\n{stderr}");
    assert!(stderr.contains("[api] divide by zero"), "stderr:\n{stderr}");
    assert!(
        stderr.contains("[api] checked_pos called"),
        "stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("[rpc] api/nope: unknown RPC route"),
        "stderr:\n{stderr}"
    );

    let _ = fs::remove_dir_all(&proj);

    // 3. Reject non-serializable Failed[fn(i64) -> i64] error type at build time.
    let proj_bad = temp_project("rpc_bad_failed_err");
    fs::create_dir_all(proj_bad.join("src/client")).expect("mkdir client");
    fs::create_dir_all(proj_bad.join("src/server")).expect("mkdir server");
    fs::write(
        proj_bad.join("gob.toml"),
        r#"[package]
name = "bad_failed_demo"
version = "0.1.0"
kind = "web-fullstack"

[web]
bind = "127.0.0.1:0"
client_entry = "src/client/app.gob"
server_dir = "src/server"
dist_dir = "target/web"
"#,
    )
    .expect("write gob.toml");
    fs::write(
        proj_bad.join("src/client/app.gob"),
        "fn main() {}\n",
    )
    .expect("write client");
    fs::write(
        proj_bad.join("src/server/bad.gob"),
        "fn boom() -> i64 with(Failed[fn(i64) -> i64]) { 0 }\n",
    )
    .expect("write bad server");
    let out_bad = Command::new(gob)
        .args(["build"])
        .current_dir(&proj_bad)
        .output()
        .expect("run gob build");
    assert!(!out_bad.status.success(), "non-serializable Failed error must fail");
    let err_bad = String::from_utf8_lossy(&out_bad.stderr);
    assert!(
        err_bad.contains("`Failed` error type is not MessagePack-serializable"),
        "unexpected error:\n{err_bad}"
    );
    let _ = fs::remove_dir_all(&proj_bad);
}

#[test]
fn rpc_startup_init_runs_once_and_fails_fast_on_error() {
    let gob = env!("CARGO_BIN_EXE_gob");

    // 1. init() runs exactly once across multiple RPC requests and is NOT exposed as a route.
    let proj = temp_project("rpc_init_once");
    fs::create_dir_all(proj.join("src/client")).expect("mkdir client");
    fs::create_dir_all(proj.join("src/server")).expect("mkdir server");
    fs::write(
        proj.join("gob.toml"),
        "[package]\nname = \"init_once\"\nversion = \"0.1.0\"\nkind = \"web-fullstack\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj.join("src/client/app.gob"),
        r#"
use web::tea::Cmd;
type Model = (n: i64);
enum Msg { Nop }
fn view(m: Model) -> String { "" }
fn init() -> (Model, Vec[Cmd]) {
  let empty: Vec[Cmd] = vec::new[Cmd]();
  (Model(n: 0), empty)
}
fn update(msg: Msg, m: Model) -> (Model, Vec[Cmd]) {
  let _ = msg;
  let empty: Vec[Cmd] = vec::new[Cmd]();
  (m, empty)
}
"#,
    )
    .expect("write client");
    fs::write(
        proj.join("src/server/api.gob"),
        r#"
fn init() with(Console) {
  Console::eprintln("[init] started");
}

fn ping(n: i64) -> i64 {
  n + 1
}
"#,
    )
    .expect("write server");

    let out = Command::new(gob)
        .args(["build"])
        .current_dir(&proj)
        .output()
        .expect("run gob build");
    assert!(
        out.status.success(),
        "gob build failed:\nstderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    let mut child = std::process::Command::new(proj.join("target/web/rpc_server"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn rpc_server");
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().expect("stdin");
        for req in [
            Value::Array(vec![
                Value::Str("api/ping".to_string()),
                Value::Array(vec![Value::Int(1)]),
            ]),
            Value::Array(vec![
                Value::Str("api/ping".to_string()),
                Value::Array(vec![Value::Int(2)]),
            ]),
            Value::Array(vec![
                Value::Str("api/init".to_string()),
                Value::Array(vec![]),
            ]),
        ] {
            let bytes = encode(&req);
            stdin.write_all(&(bytes.len() as u32).to_le_bytes()).unwrap();
            stdin.write_all(&bytes).unwrap();
        }
    }
    let output = child.wait_with_output().expect("wait rpc_server");
    assert!(
        output.status.success(),
        "rpc_server failed:\nstderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut pos = 0usize;
    let mut decoded = Vec::new();
    while pos < output.stdout.len() {
        let len = u32::from_le_bytes(output.stdout[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        decoded.push(decode(&output.stdout[pos..pos + len]).expect("valid msgpack"));
        pos += len;
    }
    assert_eq!(decoded[0], Value::Array(vec![Value::Int(0), Value::Int(2)]));
    assert_eq!(decoded[1], Value::Array(vec![Value::Int(0), Value::Int(3)]));
    assert_eq!(
        decoded[2],
        Value::Array(vec![
            Value::Int(2),
            Value::Str("unknown RPC route".to_string())
        ])
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.matches("[init] started").count(),
        1,
        "init() must run exactly once, stderr:\n{stderr}"
    );
    let _ = fs::remove_dir_all(&proj);

    // 2. Failing init() (both Result[(), String] and Failed[String]) logs and exits non-zero.
    for (tag, server_src, expected_msg) in [
        (
            "rpc_init_err_result",
            "fn init() -> Result[(), String] { Err(\"bad config\") }\nfn ping() -> i64 { 1 }\n",
            "[rpc] init failed: bad config",
        ),
        (
            "rpc_init_err_failed",
            "fn init() with(Failed[String]) { Failed::fail(\"db down\"); }\nfn ping() -> i64 { 1 }\n",
            "[rpc] init failed: db down",
        ),
    ] {
        let p = temp_project(tag);
        fs::create_dir_all(p.join("src/client")).expect("mkdir client");
        fs::create_dir_all(p.join("src/server")).expect("mkdir server");
        fs::write(
            p.join("gob.toml"),
            "[package]\nname = \"init_fail\"\nversion = \"0.1.0\"\nkind = \"web-fullstack\"\n",
        )
        .expect("write gob.toml");
        fs::write(
            p.join("src/client/app.gob"),
            r#"
use web::tea::Cmd;
type Model = (n: i64);
enum Msg { Nop }
fn view(m: Model) -> String { "" }
fn init() -> (Model, Vec[Cmd]) {
  let empty: Vec[Cmd] = vec::new[Cmd]();
  (Model(n: 0), empty)
}
fn update(msg: Msg, m: Model) -> (Model, Vec[Cmd]) {
  let _ = msg;
  let empty: Vec[Cmd] = vec::new[Cmd]();
  (m, empty)
}
"#,
        )
        .expect("write client");
        fs::write(p.join("src/server/api.gob"), server_src).expect("write server");

        let b = Command::new(gob)
            .args(["build"])
            .current_dir(&p)
            .output()
            .expect("run gob build");
        assert!(
            b.status.success(),
            "{tag}: gob build failed:\nstderr={}",
            String::from_utf8_lossy(&b.stderr)
        );
        let run = std::process::Command::new(p.join("target/web/rpc_server"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .expect("run rpc_server");
        assert_eq!(run.status.code(), Some(1), "{tag}: must exit with code 1");
        assert!(
            run.stdout.is_empty(),
            "{tag}: failed init must not write to stdout"
        );
        let err_s = String::from_utf8_lossy(&run.stderr);
        assert!(
            err_s.contains(expected_msg),
            "{tag}: expected `{expected_msg}` in stderr:\n{err_s}"
        );
        let _ = fs::remove_dir_all(&p);
    }
}
