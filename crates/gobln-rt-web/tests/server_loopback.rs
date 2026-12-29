use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use gobln_rt_web::{RpcRegistry, RpcResponse, ServerConfig, WebServer};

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
