//! Minimal async HTTP/1.1 server runtime for Gobln web apps (`tokio` + `hyper`, no `tower`).
//!
//! Serves static assets (including `.wasm` with `application/wasm` and SPA fallback)
//! and dispatches `POST /_rpc/<mod>/<fn>` calls through a pluggable [`RpcRegistry`].

pub mod bootstrap;
pub mod http;
pub mod keyed_diff;
pub mod msgpack;
pub mod rpc;
pub mod static_files;

use std::future::Future;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;

pub use bootstrap::{APP_JS, render_index_html, write_bootstrap_assets};
pub use http::{DEFAULT_MAX_BODY_BYTES, HttpRequest, HttpResponse, ParseError};
pub use keyed_diff::{DiffOp, plan_keyed_diff};
pub use msgpack::{
    CodecError, MSGPACK_CONTENT_TYPE, Value, decode, encode, encode_into, rpc_msgpack_response,
};
pub use rpc::{RpcError, RpcRegistry, RpcResponse};
pub use static_files::{mime_type_for_path, serve_static};

/// Default timeout for draining in-flight HTTP requests after a shutdown signal.
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
/// Default listen backlog for the HTTP socket.
const LISTEN_BACKLOG: i32 = 128;

/// Configuration for [`WebServer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub bind_addr: String,
    pub static_dir: PathBuf,
    pub max_body_bytes: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: "127.0.0.1:8080".to_string(),
            static_dir: PathBuf::from("dist"),
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
        }
    }
}

struct ServerInner {
    config: ServerConfig,
    registry: RpcRegistry,
}

impl ServerInner {
    fn route(&self, req: &HttpRequest) -> HttpResponse {
        let path = req.path_without_query();
        match req.method.as_str() {
            "GET" => serve_static(&self.config.static_dir, path),
            "POST" => {
                if path.starts_with("/_rpc/") {
                    self.registry.dispatch(path, &req.body, req.content_type())
                } else {
                    HttpResponse::not_found("not found")
                }
            }
            _ => HttpResponse::method_not_allowed("only GET and POST are supported"),
        }
    }
}

/// Binds a non-blocking `std::net::TcpListener` with `SO_REUSEADDR` enabled.
///
/// Never sets `SO_REUSEPORT` and never increments the port on `AddrInUse`; if another live
/// listener already owns the port, returns a clear error naming the port.
pub fn bind_reusable_std_listener(addr: &str) -> io::Result<(std::net::TcpListener, SocketAddr)> {
    let resolved: Vec<SocketAddr> = addr
        .to_socket_addrs()
        .map_err(|e| io::Error::new(e.kind(), format!("invalid bind address `{addr}`: {e}")))?
        .collect();
    if resolved.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("bind address `{addr}` resolved to no socket addresses"),
        ));
    }

    let mut last_err: Option<io::Error> = None;
    for sock_addr in resolved {
        let domain = Domain::for_address(sock_addr);
        let socket = match Socket::new(domain, Type::STREAM, Some(Protocol::TCP)) {
            Ok(s) => s,
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        socket.set_reuse_address(true)?;
        socket.set_nonblocking(true)?;
        match socket.bind(&sock_addr.into()) {
            Ok(()) => {
                socket.listen(LISTEN_BACKLOG)?;
                let std_listener: std::net::TcpListener = socket.into();
                let local_addr = std_listener.local_addr()?;
                return Ok((std_listener, local_addr));
            }
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!(
                        "port {} (`{sock_addr}`) is already in use by another process",
                        sock_addr.port()
                    ),
                ));
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("failed to bind `{addr}`"),
        )
    }))
}

/// Binds a `tokio::net::TcpListener` with `SO_REUSEADDR` enabled.
///
/// Must be called from within a Tokio runtime context.
pub fn bind_reusable_listener(addr: &str) -> io::Result<(TcpListener, SocketAddr)> {
    let (std_listener, local_addr) = bind_reusable_std_listener(addr)?;
    let listener = TcpListener::from_std(std_listener)?;
    Ok((listener, local_addr))
}

/// Resolves on `Ctrl-C` (`SIGINT`) or, on Unix, `SIGTERM`.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

fn to_hyper_response(resp: HttpResponse) -> Response<Full<Bytes>> {
    let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, resp.content_type)
        .body(Full::new(Bytes::from(resp.body)))
        .unwrap_or_else(|_| {
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header(CONTENT_TYPE, "text/plain; charset=utf-8")
                .body(Full::new(Bytes::from_static(b"response build failed")))
                .expect("static response")
        })
}

async fn handle_hyper_request(
    inner: Arc<ServerInner>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, std::convert::Infallible> {
    let max_body_bytes = inner.config.max_body_bytes;

    // Reject declared oversized bodies before reading payload bytes.
    if let Some(cl) = req.headers().get(CONTENT_LENGTH) {
        let Ok(cl_str) = cl.to_str() else {
            return Ok(to_hyper_response(HttpResponse::bad_request(
                "invalid Content-Length header",
            )));
        };
        let Ok(declared) = cl_str.trim().parse::<usize>() else {
            return Ok(to_hyper_response(HttpResponse::bad_request(format!(
                "invalid Content-Length `{cl_str}`"
            ))));
        };
        if declared > max_body_bytes {
            return Ok(to_hyper_response(HttpResponse::payload_too_large(format!(
                "request body {declared} bytes exceeds limit {max_body_bytes} bytes"
            ))));
        }
    }

    let method = req.method().as_str().to_string();
    let path = req
        .uri()
        .path_and_query()
        .map_or_else(|| req.uri().path().to_string(), |pq| pq.as_str().to_string());
    let version = format!("{:?}", req.version());
    let headers: Vec<(String, String)> = req
        .headers()
        .iter()
        .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.as_str().to_string(), s.to_string())))
        .collect();

    let body = match Limited::new(req.into_body(), max_body_bytes)
        .collect()
        .await
    {
        Ok(collected) => collected.to_bytes().to_vec(),
        Err(_) => {
            return Ok(to_hyper_response(HttpResponse::payload_too_large(format!(
                "request body exceeds limit {max_body_bytes} bytes"
            ))));
        }
    };

    let http_req = HttpRequest {
        method,
        path,
        version,
        headers,
        body,
    };

    let resp = match tokio::task::spawn_blocking(move || inner.route(&http_req)).await {
        Ok(r) => r,
        Err(e) => HttpResponse::internal_error(format!("handler task failed: {e}")),
    };
    Ok(to_hyper_response(resp))
}

async fn serve_connection(
    stream: tokio::net::TcpStream,
    inner: Arc<ServerInner>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let io = TokioIo::new(stream);
    let svc = service_fn(move |req| handle_hyper_request(Arc::clone(&inner), req));
    let conn = http1::Builder::new().serve_connection(io, svc);
    tokio::pin!(conn);

    tokio::select! {
        _ = conn.as_mut() => {}
        _ = shutdown_rx.changed() => {
            conn.as_mut().graceful_shutdown();
            let _ = conn.await;
        }
    }
}

/// Async HTTP/1.1 server combining static file serving and `POST /_rpc/<mod>/<fn>` dispatch.
pub struct WebServer {
    inner: Arc<ServerInner>,
}

impl WebServer {
    /// Creates a new server with the given configuration and RPC registry.
    pub fn new(config: ServerConfig, registry: RpcRegistry) -> Self {
        Self {
            inner: Arc::new(ServerInner { config, registry }),
        }
    }

    /// Returns a reference to the server configuration.
    pub fn config(&self) -> &ServerConfig {
        &self.inner.config
    }

    /// Routes a parsed HTTP request to static files (`GET`) or RPC dispatch (`POST`).
    pub fn route(&self, req: &HttpRequest) -> HttpResponse {
        self.inner.route(req)
    }

    /// Binds the configured socket address with `SO_REUSEADDR` and returns the listener and address.
    pub fn bind_and_local_addr(&self) -> io::Result<(TcpListener, SocketAddr)> {
        bind_reusable_listener(&self.inner.config.bind_addr)
    }

    /// Accepts and handles a single TCP connection on `listener`.
    pub async fn serve_one(&self, listener: &TcpListener) -> io::Result<()> {
        let (stream, _) = listener.accept().await?;
        let (_tx, rx) = watch::channel(false);
        serve_connection(stream, Arc::clone(&self.inner), rx).await;
        Ok(())
    }

    /// Serves connections until `shutdown` resolves, then stops accepting new connections and
    /// drains in-flight requests for up to a short bounded timeout before dropping the listener.
    pub async fn serve_with_shutdown<F>(
        &self,
        listener: TcpListener,
        shutdown: F,
    ) -> io::Result<()>
    where
        F: Future<Output = ()>,
    {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut tasks = JoinSet::new();
        tokio::pin!(shutdown);

        loop {
            while tasks.try_join_next().is_some() {}
            tokio::select! {
                () = &mut shutdown => {
                    break;
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _)) => {
                            let inner = Arc::clone(&self.inner);
                            let rx = shutdown_rx.clone();
                            tasks.spawn(serve_connection(stream, inner, rx));
                        }
                        Err(e) => {
                            // Transient connection errors shouldn't kill the server.
                            let _ = e;
                        }
                    }
                }
            }
        }

        // Release the listening socket before waiting for in-flight requests to drain.
        drop(listener);
        let _ = shutdown_tx.send(true);

        let drain = async {
            while tasks.join_next().await.is_some() {}
        };
        if tokio::time::timeout(GRACEFUL_SHUTDOWN_TIMEOUT, drain)
            .await
            .is_err()
        {
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
        }

        Ok(())
    }

    /// Binds `config.bind_addr` with `SO_REUSEADDR` and serves until `SIGINT`/`SIGTERM`.
    pub async fn serve_forever_async(&self) -> io::Result<()> {
        let (listener, _) = self.bind_and_local_addr()?;
        self.serve_with_shutdown(listener, shutdown_signal()).await
    }

    /// Blocking convenience entry point running [`WebServer::serve_forever_async`] on a Tokio runtime.
    pub fn serve_forever(&self) -> io::Result<()> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        rt.block_on(self.serve_forever_async())
    }
}
