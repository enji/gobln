//! Minimal zero-dependency HTTP/1.1 server runtime for Gobln web apps.
//!
//! Serves static assets (including `.wasm` with `application/wasm` and SPA fallback)
//! and dispatches `POST /_rpc/<mod>/<fn>` calls through a pluggable [`RpcRegistry`].

pub mod bootstrap;
pub mod http;
pub mod keyed_diff;
pub mod msgpack;
pub mod rpc;
pub mod static_files;

use std::io;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

pub use bootstrap::{APP_JS, render_index_html, write_bootstrap_assets};
pub use http::{DEFAULT_MAX_BODY_BYTES, HttpRequest, HttpResponse, ParseError};
pub use keyed_diff::{DiffOp, plan_keyed_diff};
pub use msgpack::{
    CodecError, MSGPACK_CONTENT_TYPE, Value, decode, encode, encode_into, rpc_msgpack_response,
};
pub use rpc::{RpcError, RpcRegistry, RpcResponse};
pub use static_files::{mime_type_for_path, serve_static};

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

/// Minimal HTTP/1.1 server combining static file serving and `POST /_rpc/<mod>/<fn>` dispatch.
pub struct WebServer {
    config: ServerConfig,
    registry: RpcRegistry,
}

impl WebServer {
    /// Creates a new server with the given configuration and RPC registry.
    pub fn new(config: ServerConfig, registry: RpcRegistry) -> Self {
        Self { config, registry }
    }

    /// Returns a reference to the server configuration.
    pub fn config(&self) -> &ServerConfig {
        &self.config
    }

    /// Routes a parsed HTTP request to static files (`GET`) or RPC dispatch (`POST`).
    pub fn route(&self, req: &HttpRequest) -> HttpResponse {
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

    /// Binds the configured socket address and returns the listener and its bound address.
    pub fn bind_and_local_addr(&self) -> io::Result<(TcpListener, SocketAddr)> {
        let listener = TcpListener::bind(&self.config.bind_addr)?;
        let addr = listener.local_addr()?;
        Ok((listener, addr))
    }

    /// Accepts and handles a single TCP connection on `listener`.
    pub fn serve_one(&self, listener: &TcpListener) -> io::Result<()> {
        let (mut stream, _) = listener.accept()?;
        http::handle_connection(&mut stream, self.config.max_body_bytes, |req| self.route(req))
    }

    /// Serves connections until `shutdown` becomes `true`.
    pub fn serve_until(&self, listener: &TcpListener, shutdown: &AtomicBool) -> io::Result<()> {
        while !shutdown.load(Ordering::Relaxed) {
            self.serve_one(listener)?;
        }
        Ok(())
    }

    /// Binds `config.bind_addr` and serves incoming connections indefinitely.
    pub fn serve_forever(&self) -> io::Result<()> {
        let (listener, _) = self.bind_and_local_addr()?;
        for incoming in listener.incoming() {
            let mut stream = incoming?;
            let _ =
                http::handle_connection(&mut stream, self.config.max_body_bytes, |req| {
                    self.route(req)
                });
        }
        Ok(())
    }
}
