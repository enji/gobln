//! Transport-agnostic `POST /_rpc/<mod>/<fn>` dispatch registry.

use std::collections::BTreeMap;

use crate::http::HttpResponse;

/// Error returned by an RPC handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcError {
    NotFound,
    BadRequest(String),
    Internal(String),
}

/// Successful response payload returned by an RPC handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcResponse {
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

type RpcHandler =
    Box<dyn Fn(&[u8], Option<&str>) -> Result<RpcResponse, RpcError> + Send + Sync + 'static>;

/// Pluggable registry mapping `(module, func)` pairs to RPC handlers.
#[derive(Default)]
pub struct RpcRegistry {
    handlers: BTreeMap<(String, String), RpcHandler>,
}

fn valid_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains('/')
        && !seg.contains('\\')
        && !seg.contains('%')
        && !seg.contains('\0')
}

impl RpcRegistry {
    /// Creates an empty RPC registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an RPC handler at `/_rpc/<module>/<func>`.
    ///
    /// Rejects any `module` or `func` starting with `_` (matching Gobln's privacy convention),
    /// as well as empty segments or path separators.
    pub fn register(
        &mut self,
        module: &str,
        func: &str,
        handler: impl Fn(&[u8], Option<&str>) -> Result<RpcResponse, RpcError> + Send + Sync + 'static,
    ) -> Result<(), String> {
        if !valid_segment(module) || !valid_segment(func) {
            return Err(format!("invalid RPC route segment `{module}/{func}`"));
        }
        if module.starts_with('_') || func.starts_with('_') {
            return Err(format!(
                "refusing to register private RPC symbol `{module}/{func}` (leading `_` is private)"
            ));
        }
        self.handlers
            .insert((module.to_string(), func.to_string()), Box::new(handler));
        Ok(())
    }

    /// Dispatches a `POST /_rpc/<mod>/<fn>` request to the matching handler.
    pub fn dispatch(&self, path: &str, body: &[u8], content_type: Option<&str>) -> HttpResponse {
        let Some(rest) = path.strip_prefix("/_rpc/") else {
            return HttpResponse::not_found("unknown RPC route");
        };
        let Some((module, func)) = rest.split_once('/') else {
            return HttpResponse::not_found("RPC route must match /_rpc/<mod>/<fn>");
        };
        if func.contains('/') || !valid_segment(module) || !valid_segment(func) {
            return HttpResponse::not_found("RPC route must match /_rpc/<mod>/<fn>");
        }
        if module.starts_with('_') || func.starts_with('_') {
            return HttpResponse::not_found("unknown RPC route");
        }
        let key = (module.to_string(), func.to_string());
        let Some(handler) = self.handlers.get(&key) else {
            return HttpResponse::not_found(format!("unknown RPC endpoint `{module}/{func}`"));
        };
        match handler(body, content_type) {
            Ok(resp) => HttpResponse::ok(resp.content_type, resp.body),
            Err(RpcError::NotFound) => HttpResponse::not_found("not found"),
            Err(RpcError::BadRequest(msg)) => HttpResponse::bad_request(msg),
            Err(RpcError::Internal(msg)) => HttpResponse::internal_error(msg),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_private_underscore_registration() {
        let mut reg = RpcRegistry::new();
        assert!(reg.register("counter", "_secret", |_, _| Err(RpcError::NotFound)).is_err());
        assert!(reg.register("_internal", "ping", |_, _| Err(RpcError::NotFound)).is_err());
    }

    #[test]
    fn dispatches_json_and_msgpack_and_maps_error_statuses() {
        let mut reg = RpcRegistry::new();
        reg.register("counter", "increment", |body, ct| {
            let content_type = match ct {
                Some("application/msgpack") => "application/msgpack",
                _ => "application/json",
            };
            Ok(RpcResponse {
                content_type,
                body: body.to_vec(),
            })
        })
        .expect("register ok");
        reg.register("counter", "bad", |_, _| {
            Err(RpcError::BadRequest("bad input".to_string()))
        })
        .expect("register ok");
        reg.register("counter", "boom", |_, _| {
            Err(RpcError::Internal("oops".to_string()))
        })
        .expect("register ok");

        let json = reg.dispatch("/_rpc/counter/increment", br#"{"n":1}"#, Some("application/json"));
        assert_eq!(json.status, 200);
        assert_eq!(json.content_type, "application/json");
        assert_eq!(json.body, br#"{"n":1}"#);

        let mp = reg.dispatch(
            "/_rpc/counter/increment",
            &[0x91, 0x2a],
            Some("application/msgpack"),
        );
        assert_eq!(mp.status, 200);
        assert_eq!(mp.content_type, "application/msgpack");
        assert_eq!(mp.body, vec![0x91, 0x2a]);

        assert_eq!(reg.dispatch("/_rpc/counter/missing", b"", None).status, 404);
        assert_eq!(reg.dispatch("/_rpc/counter/_secret", b"", None).status, 404);
        assert_eq!(reg.dispatch("/_rpc/counter/a/b", b"", None).status, 404);
        assert_eq!(reg.dispatch("/_rpc/counter/bad", b"", None).status, 400);
        assert_eq!(reg.dispatch("/_rpc/counter/boom", b"", None).status, 500);
    }
}
