//! Static asset serving with MIME detection, SPA fallback, and path-traversal protection.

use std::fs;
use std::path::Path;

use crate::http::HttpResponse;

/// Returns the MIME type for a file path based on its extension.
pub fn mime_type_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("html") => "text/html; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        _ => "application/octet-stream",
    }
}

/// Decodes `%XX` hex escapes in a URL path segment so encoded traversal attempts
/// such as `/%2e%2e/Cargo.toml` are detected and rejected.
fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn has_traversal_or_invalid_chars(decoded_path: &str) -> bool {
    if decoded_path.contains('\0') || decoded_path.contains('\\') {
        return true;
    }
    decoded_path.split('/').any(|seg| seg == "..")
}

/// Serves a static file for a `GET` request path relative to `static_dir`.
///
/// - Rejects any path containing `..` (raw or percent-encoded), `\`, or NUL bytes with `403`.
/// - Verifies the canonicalized target stays inside canonicalized `static_dir`.
/// - Falls back to `index.html` for `/` or extensionless routes not starting with `/_rpc/`.
pub fn serve_static(static_dir: &Path, raw_path: &str) -> HttpResponse {
    if !raw_path.starts_with('/') {
        return HttpResponse::bad_request("request path must start with `/`");
    }
    let Some(decoded) = percent_decode(raw_path) else {
        return HttpResponse::bad_request("invalid percent-encoding in path");
    };
    if has_traversal_or_invalid_chars(&decoded) {
        return HttpResponse::forbidden("path traversal is forbidden");
    }

    let Ok(canon_root) = fs::canonicalize(static_dir) else {
        return HttpResponse::not_found("static directory not found");
    };

    let rel = decoded.trim_start_matches('/');
    let is_root = rel.is_empty();
    let is_rpc_prefix = decoded == "/_rpc" || decoded.starts_with("/_rpc/");
    let candidate = if is_root {
        canon_root.join("index.html")
    } else {
        canon_root.join(rel)
    };

    let has_extension = Path::new(rel).extension().is_some();
    let target = match fs::canonicalize(&candidate) {
        Ok(canon_target) => {
            if !canon_target.starts_with(&canon_root) {
                return HttpResponse::forbidden("path escapes static root");
            }
            if canon_target.is_dir() {
                let index = canon_target.join("index.html");
                match fs::canonicalize(&index) {
                    Ok(ci) if ci.starts_with(&canon_root) && ci.is_file() => ci,
                    _ => return HttpResponse::not_found("directory index not found"),
                }
            } else {
                canon_target
            }
        }
        Err(_) => {
            if !is_rpc_prefix && (is_root || !has_extension) {
                let fallback = canon_root.join("index.html");
                match fs::canonicalize(&fallback) {
                    Ok(cf) if cf.starts_with(&canon_root) && cf.is_file() => cf,
                    _ => return HttpResponse::not_found("not found"),
                }
            } else {
                return HttpResponse::not_found("not found");
            }
        }
    };

    match fs::read(&target) {
        Ok(bytes) => HttpResponse::ok(mime_type_for_path(&target), bytes),
        Err(_) => HttpResponse::not_found("not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dist(tag: &str) -> PathBuf {
        let id = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "gobln_rt_web_static_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir dist");
        fs::write(dir.join("index.html"), "<!doctype html><h1>ok</h1>").expect("write index");
        fs::write(dir.join("client.wasm"), [0x00, 0x61, 0x73, 0x6d]).expect("write wasm");
        dir
    }

    #[test]
    fn serves_index_wasm_and_spa_fallback() {
        let dist = temp_dist("basic");

        let index = serve_static(&dist, "/");
        assert_eq!(index.status, 200);
        assert_eq!(index.content_type, "text/html; charset=utf-8");
        assert_eq!(index.body, b"<!doctype html><h1>ok</h1>");

        let wasm = serve_static(&dist, "/client.wasm");
        assert_eq!(wasm.status, 200);
        assert_eq!(wasm.content_type, "application/wasm");
        assert_eq!(wasm.body, vec![0x00, 0x61, 0x73, 0x6d]);

        let spa = serve_static(&dist, "/users/42");
        assert_eq!(spa.status, 200);
        assert_eq!(spa.content_type, "text/html; charset=utf-8");
        assert_eq!(spa.body, b"<!doctype html><h1>ok</h1>");

        let missing_asset = serve_static(&dist, "/missing.js");
        assert_eq!(missing_asset.status, 404);

        let _ = fs::remove_dir_all(&dist);
    }

    #[test]
    fn rejects_raw_and_encoded_path_traversal() {
        let dist = temp_dist("traversal");
        for bad in [
            "/../Cargo.toml",
            "/%2e%2e/Cargo.toml",
            "/%2E%2E/Cargo.toml",
            "/sub/../../Cargo.toml",
            "/a%5cb",
        ] {
            let resp = serve_static(&dist, bad);
            assert_eq!(resp.status, 403, "expected 403 for {bad}, got {}", resp.status);
        }
        let _ = fs::remove_dir_all(&dist);
    }
}
