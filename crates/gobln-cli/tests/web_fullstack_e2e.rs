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
    stream.write_all(request).expect("write HTTP request");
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
        proj.join("src/client/app.gob"),
        r#"
use web::dom::{h1, text, render_html};

fn main() {
  let _html = render_html(h1([], [text("Counter")]));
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
    assert!(stdout.contains("1 RPC endpoint(s)"), "{stdout}");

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
            head.contains(&format!("Content-Type: {MSGPACK_CONTENT_TYPE}\r\n")),
            "{head}"
        );
        assert_eq!(
            decode(&body).expect("decode RPC response"),
            Value::Array(vec![Value::Int(0), Value::Int(expected_n)])
        );
    }
    let ok_body = encode(&Value::Array(vec![Value::Int(41)]));

    // 2. Wrong Content-Type -> 400
    let mut bad_ct_req = format!(
        "POST /_rpc/counter/increment HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        ok_body.len()
    )
    .into_bytes();
    bad_ct_req.extend_from_slice(&ok_body);
    let (bad_ct_head, _) = send_http(&addr, &bad_ct_req);
    assert!(bad_ct_head.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{bad_ct_head}");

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
    fs::write(proj_cb.join("src/client/app.gob"), "fn main() {}\n").expect("write app.gob");

    let out_cb = Command::new(gob)
        .args(["build"])
        .current_dir(&proj_cb)
        .output()
        .expect("run gob build");
    assert!(!out_cb.status.success(), "closure RPC must fail");
    let err_cb = String::from_utf8_lossy(&out_cb.stderr);
    assert!(err_cb.contains("not MessagePack-serializable"), "{err_cb}");
    let _ = fs::remove_dir_all(&proj_cb);
}
