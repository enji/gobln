//! Optional Rust server host for `examples/web_todomvc_fullstack`.
//!
//! Serves `target/web` (built by `gob build`) and dispatches `/_rpc/todos/*`
//! with identical MessagePack payloads backed by [`store::TodoStore`]
//! (`gobln-rt-sqlite` by default, or `gobln-rt-postgres` when `DATABASE_URL`
//! starts with `postgres://` / `postgresql://`).

mod store;

use std::path::PathBuf;
use std::sync::Arc;

use gobln_rt_web::{
    MSGPACK_CONTENT_TYPE, RpcError, RpcRegistry, RpcResponse, ServerConfig, Value, WebServer,
    decode, rpc_msgpack_response, shutdown_signal,
};
use store::{TodoItem, TodoStore};

fn encode_todos_ok(todos: Vec<TodoItem>) -> RpcResponse {
    let encoded_items: Vec<Value> = todos
        .into_iter()
        .map(|t| {
            Value::Array(vec![
                Value::Int(t.id),
                Value::Str(t.title),
                Value::Bool(t.completed),
            ])
        })
        .collect();
    rpc_msgpack_response(&Value::Array(vec![
        Value::Int(0),
        Value::Array(encoded_items),
    ]))
}

fn parse_rpc_args(body: &[u8], content_type: Option<&str>, expected_arity: usize) -> Result<Vec<Value>, RpcError> {
    if content_type != Some(MSGPACK_CONTENT_TYPE) {
        return Err(RpcError::BadRequest(
            "expected application/msgpack".to_string(),
        ));
    }
    let val = decode(body).map_err(|e| RpcError::BadRequest(e.to_string()))?;
    let Value::Array(args) = val else {
        return Err(RpcError::BadRequest(
            "expected MessagePack argument array".to_string(),
        ));
    };
    if args.len() != expected_arity {
        return Err(RpcError::BadRequest(format!(
            "expected {expected_arity} argument(s), got {}",
            args.len()
        )));
    }
    Ok(args)
}

fn build_registry(
    store: Arc<TodoStore>,
    rt_handle: tokio::runtime::Handle,
) -> Result<RpcRegistry, String> {
    let mut registry = RpcRegistry::new();

    // /_rpc/todos/list([todos]) -> [0, todos]
    {
        let store = Arc::clone(&store);
        let rt = rt_handle.clone();
        registry.register("todos", "list", move |body, ct| {
            let _ = parse_rpc_args(body, ct, 1)?;
            let todos = rt
                .block_on(store.list())
                .map_err(|e| RpcError::Internal(e.to_string()))?;
            Ok(encode_todos_ok(todos))
        })?;
    }

    // /_rpc/todos/add([todos, next_id, title]) -> [0, todos]
    {
        let store = Arc::clone(&store);
        let rt = rt_handle.clone();
        registry.register("todos", "add", move |body, ct| {
            let args = parse_rpc_args(body, ct, 3)?;
            let Value::Str(ref title) = args[2] else {
                return Err(RpcError::BadRequest(
                    "expected string title as argument 3".to_string(),
                ));
            };
            let todos = rt
                .block_on(async {
                    if !title.is_empty() {
                        store.add(title).await?;
                    }
                    store.list().await
                })
                .map_err(|e| RpcError::Internal(e.to_string()))?;
            Ok(encode_todos_ok(todos))
        })?;
    }

    // /_rpc/todos/toggle([todos, target_id]) -> [0, todos]
    {
        let store = Arc::clone(&store);
        let rt = rt_handle.clone();
        registry.register("todos", "toggle", move |body, ct| {
            let args = parse_rpc_args(body, ct, 2)?;
            let Value::Int(target_id) = args[1] else {
                return Err(RpcError::BadRequest(
                    "expected integer id as argument 2".to_string(),
                ));
            };
            let todos = rt
                .block_on(async {
                    let _ = store.toggle(target_id).await?;
                    store.list().await
                })
                .map_err(|e| RpcError::Internal(e.to_string()))?;
            Ok(encode_todos_ok(todos))
        })?;
    }

    // /_rpc/todos/remove([todos, target_id]) -> [0, todos]
    {
        let store = Arc::clone(&store);
        let rt = rt_handle.clone();
        registry.register("todos", "remove", move |body, ct| {
            let args = parse_rpc_args(body, ct, 2)?;
            let Value::Int(target_id) = args[1] else {
                return Err(RpcError::BadRequest(
                    "expected integer id as argument 2".to_string(),
                ));
            };
            let todos = rt
                .block_on(async {
                    let _ = store.remove(target_id).await?;
                    store.list().await
                })
                .map_err(|e| RpcError::Internal(e.to_string()))?;
            Ok(encode_todos_ok(todos))
        })?;
    }

    // /_rpc/todos/clear_completed([todos]) -> [0, todos]
    {
        let store = Arc::clone(&store);
        let rt = rt_handle;
        registry.register("todos", "clear_completed", move |body, ct| {
            let _ = parse_rpc_args(body, ct, 1)?;
            let todos = rt
                .block_on(async {
                    let _ = store.clear_completed().await?;
                    store.list().await
                })
                .map_err(|e| RpcError::Internal(e.to_string()))?;
            Ok(encode_todos_ok(todos))
        })?;
    }

    Ok(registry)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bind_addr = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8082".to_string());
    let static_dir = PathBuf::from(
        std::env::var("DIST_DIR").unwrap_or_else(|_| "target/web".to_string()),
    );

    let store = Arc::new(TodoStore::from_env().await?);
    store.init_schema().await?;

    let registry = build_registry(Arc::clone(&store), tokio::runtime::Handle::current())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let server = WebServer::new(
        ServerConfig {
            bind_addr: bind_addr.clone(),
            static_dir: static_dir.clone(),
            ..ServerConfig::default()
        },
        registry,
    );
    let (listener, local_addr) = server.bind_and_local_addr()?;
    println!(
        "Serving `{}` on http://{local_addr} (TodoStore persistent RPC)",
        static_dir.display()
    );
    server.serve_with_shutdown(listener, shutdown_signal()).await?;
    Ok(())
}
