use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use gobln_rt_web::{
    APP_JS, MSGPACK_CONTENT_TYPE, RpcError, RpcRegistry, RpcResponse, ServerConfig, Value,
    WebServer, decode, encode, rpc_msgpack_response, write_bootstrap_assets,
};

static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dist() -> PathBuf {
    let id = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_rt_web_loopback_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir dist");
    fs::write(dir.join("index.html"), "<!doctype html>ok").expect("write index");
    fs::write(dir.join("client.wasm"), [0x00, 0x61, 0x73, 0x6d]).expect("write wasm");
    dir
}

fn send_raw(addr: std::net::SocketAddr, request: &[u8]) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.write_all(request).expect("write request");
    stream.flush().expect("flush");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).expect("read response");
    String::from_utf8(buf).expect("utf-8 response")
}

fn send_raw_bytes(addr: std::net::SocketAddr, request: &[u8]) -> Vec<u8> {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.write_all(request).expect("write request");
    stream.flush().expect("flush");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).expect("read response");
    buf
}

fn split_http_response(raw: &[u8]) -> (&str, &[u8]) {
    let pos = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let head = std::str::from_utf8(&raw[..pos]).expect("utf-8 headers");
    (head, &raw[pos + 4..])
}

#[test]
fn tcp_loopback_serves_bootstrap_index_and_app_js() {
    let dist = temp_dist();
    let _ = fs::remove_dir_all(&dist);
    write_bootstrap_assets(&dist, "Gobln Web").expect("write bootstrap assets");

    let server = WebServer::new(
        ServerConfig {
            bind_addr: "127.0.0.1:0".to_string(),
            static_dir: dist.clone(),
            max_body_bytes: 1024,
        },
        RpcRegistry::new(),
    );
    let (listener, addr) = server.bind_and_local_addr().expect("bind loopback");
    let handle = thread::spawn(move || {
        server.serve_one(&listener).expect("serve index");
        server.serve_one(&listener).expect("serve app.js");
    });

    let idx_raw = send_raw_bytes(addr, b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    let (idx_head, idx_body) = split_http_response(&idx_raw);
    assert!(idx_head.starts_with("HTTP/1.1 200 OK\r\n"), "{idx_head}");
    assert!(
        idx_head.contains("Content-Type: text/html; charset=utf-8\r\n"),
        "{idx_head}"
    );
    let idx_text = std::str::from_utf8(idx_body).expect("utf-8 index");
    assert!(
        idx_text.contains("<script type=\"module\" src=\"/app.js\"></script>"),
        "{idx_text}"
    );

    let js_raw = send_raw_bytes(addr, b"GET /app.js HTTP/1.1\r\nHost: localhost\r\n\r\n");
    let (js_head, js_body) = split_http_response(&js_raw);
    assert!(js_head.starts_with("HTTP/1.1 200 OK\r\n"), "{js_head}");
    assert!(
        js_head.contains("Content-Type: text/javascript; charset=utf-8\r\n"),
        "{js_head}"
    );
    assert_eq!(js_body, APP_JS.as_bytes());

    handle.join().expect("server thread ok");
    let _ = fs::remove_dir_all(&dist);
}

#[test]
fn tcp_loopback_msgpack_counter_increment() {
    let dist = temp_dist();
    let mut registry = RpcRegistry::new();
    registry
        .register("counter", "increment", |body, ct| {
            assert_eq!(ct, Some(MSGPACK_CONTENT_TYPE));
            let val = decode(body).map_err(|e| RpcError::BadRequest(e.to_string()))?;
            let Value::Array(args) = val else {
                return Err(RpcError::BadRequest("expected argument array".to_string()));
            };
            let Some(Value::Int(n)) = args.first() else {
                return Err(RpcError::BadRequest("expected i64 arg".to_string()));
            };
            // Ok(n + 1) -> [0, n + 1]
            Ok(rpc_msgpack_response(&Value::Array(vec![
                Value::Int(0),
                Value::Int(n + 1),
            ])))
        })
        .expect("register counter/increment");

    let server = WebServer::new(
        ServerConfig {
            bind_addr: "127.0.0.1:0".to_string(),
            static_dir: dist.clone(),
            max_body_bytes: 1024,
        },
        registry,
    );
    let (listener, addr) = server.bind_and_local_addr().expect("bind loopback");
    let handle = thread::spawn(move || {
        server.serve_one(&listener).expect("serve_one");
    });

    let req_body = encode(&Value::Array(vec![Value::Int(41)]));
    let mut req = format!(
        "POST /_rpc/counter/increment HTTP/1.1\r\nHost: localhost\r\nContent-Type: {MSGPACK_CONTENT_TYPE}\r\nContent-Length: {}\r\n\r\n",
        req_body.len()
    )
    .into_bytes();
    req.extend_from_slice(&req_body);

    let raw = send_raw_bytes(addr, &req);
    let (head, body) = split_http_response(&raw);
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
    assert!(
        head.contains(&format!("Content-Type: {MSGPACK_CONTENT_TYPE}\r\n")),
        "{head}"
    );
    assert_eq!(
        decode(body).expect("decode response"),
        Value::Array(vec![Value::Int(0), Value::Int(42)])
    );

    handle.join().expect("server thread ok");
    let _ = fs::remove_dir_all(&dist);
}

#[test]
fn tcp_loopback_serves_wasm_rpc_and_rejects_oversized_or_unsupported_method() {
    let dist = temp_dist();
    let mut registry = RpcRegistry::new();
    registry
        .register("counter", "increment", |body, ct| {
            assert_eq!(ct, Some("application/msgpack"));
            Ok(RpcResponse {
                content_type: "application/msgpack",
                body: body.to_vec(),
            })
        })
        .expect("register counter/increment");

    let server = WebServer::new(
        ServerConfig {
            bind_addr: "127.0.0.1:0".to_string(),
            static_dir: dist.clone(),
            max_body_bytes: 32,
        },
        registry,
    );
    let (listener, addr) = server.bind_and_local_addr().expect("bind loopback");

    let handle = thread::spawn(move || {
        // Serve exactly 4 requests: .wasm GET, RPC POST, oversized POST (413), DELETE (405).
        for _ in 0..4 {
            server.serve_one(&listener).expect("serve_one");
        }
    });

    // 1. Static .wasm serving
    let wasm_resp = send_raw(addr, b"GET /client.wasm HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(wasm_resp.starts_with("HTTP/1.1 200 OK\r\n"), "{wasm_resp}");
    assert!(
        wasm_resp.contains("Content-Type: application/wasm\r\n"),
        "{wasm_resp}"
    );
    assert!(wasm_resp.ends_with("\r\n\r\n\x00asm"), "{wasm_resp:?}");

    // 2. RPC POST dispatch preserving content_type
    let rpc_resp = send_raw(
        addr,
        b"POST /_rpc/counter/increment HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/msgpack\r\nContent-Length: 3\r\n\r\nabc",
    );
    assert!(rpc_resp.starts_with("HTTP/1.1 200 OK\r\n"), "{rpc_resp}");
    assert!(
        rpc_resp.contains("Content-Type: application/msgpack\r\n"),
        "{rpc_resp}"
    );
    assert!(rpc_resp.ends_with("\r\n\r\nabc"), "{rpc_resp:?}");

    // 3. Oversized body (413)
    let big_resp = send_raw(
        addr,
        b"POST /_rpc/counter/increment HTTP/1.1\r\nHost: localhost\r\nContent-Length: 64\r\n\r\n",
    );
    assert!(
        big_resp.starts_with("HTTP/1.1 413 Payload Too Large\r\n"),
        "{big_resp}"
    );

    // 4. Unsupported method (405)
    let del_resp = send_raw(addr, b"DELETE /client.wasm HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(
        del_resp.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
        "{del_resp}"
    );

    handle.join().expect("server thread ok");
    let _ = fs::remove_dir_all(&dist);
}
