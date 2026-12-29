use std::fs;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gobln_rt_web::{
    APP_JS, MSGPACK_CONTENT_TYPE, RpcError, RpcRegistry, RpcResponse, ServerConfig, Value,
    WebServer, decode, encode, rpc_msgpack_response, write_bootstrap_assets,
};
use tokio::sync::oneshot;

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

fn send_raw_bytes(addr: SocketAddr, request: &[u8]) -> Vec<u8> {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    stream.write_all(request).expect("write request");
    stream.flush().expect("flush");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).expect("read response");
    buf
}

fn send_raw(addr: SocketAddr, request: &[u8]) -> String {
    String::from_utf8(send_raw_bytes(addr, request)).expect("utf-8 response")
}

fn split_http_response(raw: &[u8]) -> (&str, &[u8]) {
    let pos = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let head = std::str::from_utf8(&raw[..pos]).expect("utf-8 headers");
    (head, &raw[pos + 4..])
}

fn assert_security_headers(head: &str) {
    let lines: Vec<&str> = head.lines().collect();
    assert!(
        lines
            .iter()
            .any(|l| l.eq_ignore_ascii_case("x-content-type-options: nosniff")),
        "missing X-Content-Type-Options: nosniff in:\n{head}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.eq_ignore_ascii_case("x-frame-options: DENY")),
        "missing X-Frame-Options: DENY in:\n{head}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.eq_ignore_ascii_case("referrer-policy: no-referrer")),
        "missing Referrer-Policy: no-referrer in:\n{head}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tcp_loopback_serves_bootstrap_index_and_app_js() {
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
    let (tx, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        server
            .serve_with_shutdown(listener, async move {
                let _ = rx.await;
            })
            .await
            .expect("server ok");
    });

    let (idx_raw, js_raw) = tokio::task::spawn_blocking(move || {
        let idx = send_raw_bytes(
            addr,
            b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        let js = send_raw_bytes(
            addr,
            b"GET /app.js HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        (idx, js)
    })
    .await
    .expect("client ok");

    let (idx_head, idx_body) = split_http_response(&idx_raw);
    assert!(idx_head.starts_with("HTTP/1.1 200 OK\r\n"), "{idx_head}");
    assert_security_headers(idx_head);
    assert!(
        idx_head
            .to_ascii_lowercase()
            .contains("content-type: text/html; charset=utf-8\r\n"),
        "{idx_head}"
    );
    let idx_text = std::str::from_utf8(idx_body).expect("utf-8 index");
    assert!(
        idx_text.contains("<script type=\"module\" src=\"/app.js\"></script>"),
        "{idx_text}"
    );

    let (js_head, js_body) = split_http_response(&js_raw);
    assert!(js_head.starts_with("HTTP/1.1 200 OK\r\n"), "{js_head}");
    assert!(
        js_head
            .to_ascii_lowercase()
            .contains("content-type: text/javascript; charset=utf-8\r\n"),
        "{js_head}"
    );
    assert_eq!(js_body, APP_JS.as_bytes());

    let _ = tx.send(());
    task.await.expect("server task ok");
    let _ = fs::remove_dir_all(&dist);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tcp_loopback_msgpack_counter_increment() {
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
    let (tx, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        server
            .serve_with_shutdown(listener, async move {
                let _ = rx.await;
            })
            .await
            .expect("server ok");
    });

    let req_body = encode(&Value::Array(vec![Value::Int(41)]));
    let mut req = format!(
        "POST /_rpc/counter/increment HTTP/1.1\r\nHost: localhost\r\nContent-Type: {MSGPACK_CONTENT_TYPE}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        req_body.len()
    )
    .into_bytes();
    req.extend_from_slice(&req_body);

    let raw = tokio::task::spawn_blocking(move || send_raw_bytes(addr, &req))
        .await
        .expect("client ok");
    let (head, body) = split_http_response(&raw);
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
    assert_security_headers(head);
    assert!(
        head.to_ascii_lowercase()
            .contains(&format!("content-type: {MSGPACK_CONTENT_TYPE}\r\n")),
        "{head}"
    );
    assert_eq!(
        decode(body).expect("decode response"),
        Value::Array(vec![Value::Int(0), Value::Int(42)])
    );

    let _ = tx.send(());
    task.await.expect("server task ok");
    let _ = fs::remove_dir_all(&dist);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tcp_loopback_serves_wasm_rpc_and_rejects_oversized_or_unsupported_method() {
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
    let (tx, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        server
            .serve_with_shutdown(listener, async move {
                let _ = rx.await;
            })
            .await
            .expect("server ok");
    });

    let (wasm_resp, rpc_resp, big_resp, del_resp) = tokio::task::spawn_blocking(move || {
        let wasm = send_raw(
            addr,
            b"GET /client.wasm HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        let rpc = send_raw(
            addr,
            b"POST /_rpc/counter/increment HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/msgpack\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc",
        );
        let big = send_raw(
            addr,
            b"POST /_rpc/counter/increment HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/msgpack\r\nContent-Length: 64\r\nConnection: close\r\n\r\n",
        );
        let del = send_raw(
            addr,
            b"DELETE /client.wasm HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        (wasm, rpc, big, del)
    })
    .await
    .expect("client ok");

    assert!(wasm_resp.starts_with("HTTP/1.1 200 OK\r\n"), "{wasm_resp}");
    assert!(
        wasm_resp
            .to_ascii_lowercase()
            .contains("content-type: application/wasm\r\n"),
        "{wasm_resp}"
    );
    assert!(wasm_resp.ends_with("\r\n\r\n\x00asm"), "{wasm_resp:?}");

    assert!(rpc_resp.starts_with("HTTP/1.1 200 OK\r\n"), "{rpc_resp}");
    assert!(
        rpc_resp
            .to_ascii_lowercase()
            .contains("content-type: application/msgpack\r\n"),
        "{rpc_resp}"
    );
    assert!(rpc_resp.ends_with("\r\n\r\nabc"), "{rpc_resp:?}");

    assert!(
        big_resp.starts_with("HTTP/1.1 413 Payload Too Large\r\n"),
        "{big_resp}"
    );
    let (big_head, _) = split_http_response(big_resp.as_bytes());
    assert_security_headers(big_head);
    assert!(
        del_resp.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
        "{del_resp}"
    );
    let (del_head, _) = split_http_response(del_resp.as_bytes());
    assert_security_headers(del_head);

    let _ = tx.send(());
    task.await.expect("server task ok");
    let _ = fs::remove_dir_all(&dist);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bind_shutdown_and_immediate_rebind_reuses_same_port() {
    let dist = temp_dist();
    let server1 = WebServer::new(
        ServerConfig {
            bind_addr: "127.0.0.1:0".to_string(),
            static_dir: dist.clone(),
            max_body_bytes: 1024,
        },
        RpcRegistry::new(),
    );
    let (listener1, addr1) = server1.bind_and_local_addr().expect("bind first");
    let (tx1, rx1) = oneshot::channel::<()>();
    let task1 = tokio::spawn(async move {
        server1
            .serve_with_shutdown(listener1, async move {
                let _ = rx1.await;
            })
            .await
            .expect("first server ok");
    });

    let resp1 = tokio::task::spawn_blocking(move || {
        send_raw(
            addr1,
            b"GET /index.html HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
    })
    .await
    .expect("first request ok");
    assert!(resp1.starts_with("HTTP/1.1 200 OK\r\n"), "{resp1}");

    let _ = tx1.send(());
    task1.await.expect("first server shut down cleanly");

    // Immediately re-bind the exact same port with SO_REUSEADDR.
    let server2 = WebServer::new(
        ServerConfig {
            bind_addr: addr1.to_string(),
            static_dir: dist.clone(),
            max_body_bytes: 1024,
        },
        RpcRegistry::new(),
    );
    let (listener2, addr2) = server2
        .bind_and_local_addr()
        .expect("immediate rebind to same port must succeed");
    assert_eq!(addr2, addr1, "port must stay identical across restart");

    let (tx2, rx2) = oneshot::channel::<()>();
    let task2 = tokio::spawn(async move {
        server2
            .serve_with_shutdown(listener2, async move {
                let _ = rx2.await;
            })
            .await
            .expect("second server ok");
    });

    let resp2 = tokio::task::spawn_blocking(move || {
        send_raw(
            addr2,
            b"GET /index.html HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
    })
    .await
    .expect("second request ok");
    assert!(resp2.starts_with("HTTP/1.1 200 OK\r\n"), "{resp2}");

    let _ = tx2.send(());
    task2.await.expect("second server shut down cleanly");
    let _ = fs::remove_dir_all(&dist);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bind_to_active_port_returns_clear_addr_in_use_error() {
    let dist = temp_dist();
    let holder = WebServer::new(
        ServerConfig {
            bind_addr: "127.0.0.1:0".to_string(),
            static_dir: dist.clone(),
            max_body_bytes: 1024,
        },
        RpcRegistry::new(),
    );
    let (_listener, addr) = holder.bind_and_local_addr().expect("bind holder");

    let contender = WebServer::new(
        ServerConfig {
            bind_addr: addr.to_string(),
            static_dir: dist.clone(),
            max_body_bytes: 1024,
        },
        RpcRegistry::new(),
    );
    let err = contender
        .bind_and_local_addr()
        .expect_err("must fail instead of shifting ports");
    assert_eq!(err.kind(), io::ErrorKind::AddrInUse, "{err}");
    let msg = err.to_string();
    assert!(
        msg.contains(&addr.port().to_string()),
        "error message must name port {}: {msg}",
        addr.port()
    );
    assert!(
        msg.contains("already in use"),
        "error message should explain port contention: {msg}"
    );

    let _ = fs::remove_dir_all(&dist);
}
