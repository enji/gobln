//! Minimal HTTP/1.1 request parser and response writer using Rust `std` only.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;

/// Default maximum HTTP request body size (1 MiB).
pub const DEFAULT_MAX_BODY_BYTES: usize = 1024 * 1024;
/// Maximum HTTP request header section size (64 KiB).
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// Parsed HTTP/1.x request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    /// Performs a case-insensitive lookup of the first matching header value.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Returns the request path without any trailing `?query` or `#fragment`.
    pub fn path_without_query(&self) -> &str {
        let no_frag = self
            .path
            .split_once('#')
            .map_or(self.path.as_str(), |(p, _)| p);
        no_frag.split_once('?').map_or(no_frag, |(p, _)| p)
    }

    /// Returns the `Content-Type` header value, if present.
    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }
}

/// Errors encountered while reading or parsing an HTTP/1.1 request.
#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Stream closed cleanly before any bytes were read.
    Eof,
    /// Malformed request line, header, or `Content-Length`.
    BadRequest(String),
    /// Declared `Content-Length` exceeds `max_body_bytes`.
    PayloadTooLarge { max: usize, actual: usize },
    /// Underlying I/O error.
    Io(String),
}

impl From<io::Error> for ParseError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// HTTP/1.1 response ready to serialize to a socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub reason: &'static str,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Constructs an HTTP response with the given status, reason, MIME type, and body bytes.
    pub fn new(
        status: u16,
        reason: &'static str,
        content_type: &'static str,
        body: Vec<u8>,
    ) -> Self {
        Self {
            status,
            reason,
            content_type,
            body,
        }
    }

    /// `200 OK` response.
    pub fn ok(content_type: &'static str, body: Vec<u8>) -> Self {
        Self::new(200, "OK", content_type, body)
    }

    /// `400 Bad Request` response.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(
            400,
            "Bad Request",
            "text/plain; charset=utf-8",
            message.into().into_bytes(),
        )
    }

    /// `403 Forbidden` response.
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(
            403,
            "Forbidden",
            "text/plain; charset=utf-8",
            message.into().into_bytes(),
        )
    }

    /// `404 Not Found` response.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(
            404,
            "Not Found",
            "text/plain; charset=utf-8",
            message.into().into_bytes(),
        )
    }

    /// `405 Method Not Allowed` response.
    pub fn method_not_allowed(message: impl Into<String>) -> Self {
        Self::new(
            405,
            "Method Not Allowed",
            "text/plain; charset=utf-8",
            message.into().into_bytes(),
        )
    }

    /// `413 Payload Too Large` response.
    pub fn payload_too_large(message: impl Into<String>) -> Self {
        Self::new(
            413,
            "Payload Too Large",
            "text/plain; charset=utf-8",
            message.into().into_bytes(),
        )
    }

    /// `500 Internal Server Error` response.
    pub fn internal_error(message: impl Into<String>) -> Self {
        Self::new(
            500,
            "Internal Server Error",
            "text/plain; charset=utf-8",
            message.into().into_bytes(),
        )
    }

    /// Serializes this response as HTTP/1.1 bytes with `Connection: close`.
    pub fn write_to(&self, writer: &mut impl Write) -> io::Result<()> {
        write!(
            writer,
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.status,
            self.reason,
            self.content_type,
            self.body.len()
        )?;
        writer.write_all(&self.body)?;
        writer.flush()
    }
}

/// Reads and parses a single HTTP/1.x request from `reader`, enforcing `max_body_bytes`.
pub fn read_request(reader: &mut impl Read, max_body_bytes: usize) -> Result<HttpRequest, ParseError> {
    let mut buf_reader = BufReader::new(reader);
    let mut request_line = String::new();
    let n = buf_reader.read_line(&mut request_line)?;
    if n == 0 {
        return Err(ParseError::Eof);
    }
    if request_line.len() > MAX_HEADER_BYTES {
        return Err(ParseError::BadRequest("request line too long".to_string()));
    }
    let trimmed_line = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed_line.split(' ');
    let method = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ParseError::BadRequest("missing HTTP method".to_string()))?;
    let path = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ParseError::BadRequest("missing request path".to_string()))?;
    let version = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ParseError::BadRequest("missing HTTP version".to_string()))?;
    if parts.next().is_some() {
        return Err(ParseError::BadRequest("malformed request line".to_string()));
    }
    if !version.starts_with("HTTP/1.") {
        return Err(ParseError::BadRequest(format!(
            "unsupported HTTP version `{version}`"
        )));
    }

    let mut header_bytes = request_line.len();
    let mut headers = Vec::new();
    let mut content_length: Option<usize> = None;

    loop {
        let mut line = String::new();
        let bytes = buf_reader.read_line(&mut line)?;
        if bytes == 0 {
            return Err(ParseError::BadRequest(
                "unexpected EOF while reading headers".to_string(),
            ));
        }
        header_bytes += bytes;
        if header_bytes > MAX_HEADER_BYTES {
            return Err(ParseError::BadRequest("headers too large".to_string()));
        }
        let h = line.trim_end_matches(['\r', '\n']);
        if h.is_empty() {
            break;
        }
        let (name, val) = h
            .split_once(':')
            .ok_or_else(|| ParseError::BadRequest(format!("malformed header `{h}`")))?;
        let name = name.trim();
        let val = val.trim();
        if name.is_empty() {
            return Err(ParseError::BadRequest("empty header name".to_string()));
        }
        if name.eq_ignore_ascii_case("content-length") {
            let parsed = val.parse::<usize>().map_err(|_| {
                ParseError::BadRequest(format!("invalid Content-Length `{val}`"))
            })?;
            if let Some(prev) = content_length
                && prev != parsed
            {
                return Err(ParseError::BadRequest(
                    "conflicting Content-Length headers".to_string(),
                ));
            }
            content_length = Some(parsed);
        }
        headers.push((name.to_string(), val.to_string()));
    }

    let body_len = content_length.unwrap_or(0);
    if body_len > max_body_bytes {
        return Err(ParseError::PayloadTooLarge {
            max: max_body_bytes,
            actual: body_len,
        });
    }

    let mut body = vec![0u8; body_len];
    if body_len > 0 {
        buf_reader.read_exact(&mut body).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                ParseError::BadRequest("truncated request body".to_string())
            } else {
                ParseError::from(e)
            }
        })?;
    }

    Ok(HttpRequest {
        method: method.to_string(),
        path: path.to_string(),
        version: version.to_string(),
        headers,
        body,
    })
}

/// Reads one HTTP request from `stream`, passes it to `handler`, and writes the response.
pub fn handle_connection(
    stream: &mut TcpStream,
    max_body_bytes: usize,
    handler: impl FnOnce(&HttpRequest) -> HttpResponse,
) -> io::Result<()> {
    let response = match read_request(stream, max_body_bytes) {
        Ok(req) => handler(&req),
        Err(ParseError::Eof) => return Ok(()),
        Err(ParseError::BadRequest(msg)) => HttpResponse::bad_request(msg),
        Err(ParseError::PayloadTooLarge { max, actual }) => HttpResponse::payload_too_large(
            format!("request body {actual} bytes exceeds limit {max} bytes"),
        ),
        Err(ParseError::Io(msg)) => HttpResponse::internal_error(msg),
    };
    response.write_to(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_post_request_with_case_insensitive_headers_and_body() {
        let raw = b"POST /_rpc/counter/increment HTTP/1.1\r\nHost: localhost\r\ncOnTeNt-TyPe: application/json\r\ncOnTeNt-LeNgTh: 9\r\n\r\n{\"n\": 42}";
        let req = read_request(&mut &raw[..], DEFAULT_MAX_BODY_BYTES).expect("parse ok");
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/_rpc/counter/increment");
        assert_eq!(req.version, "HTTP/1.1");
        assert_eq!(req.content_type(), Some("application/json"));
        assert_eq!(req.body, br#"{"n": 42}"#);
    }

    #[test]
    fn rejects_oversized_body_with_payload_too_large() {
        let raw = b"POST /_rpc/a/b HTTP/1.1\r\nContent-Length: 100\r\n\r\nshort";
        let err = read_request(&mut &raw[..], 16).expect_err("must reject oversized body");
        assert_eq!(
            err,
            ParseError::PayloadTooLarge {
                max: 16,
                actual: 100
            }
        );
    }

    #[test]
    fn writes_standard_http_1_1_response() {
        let resp = HttpResponse::ok("application/wasm", vec![0x00, 0x61, 0x73, 0x6d]);
        let mut out = Vec::new();
        resp.write_to(&mut out).expect("write ok");
        let expected = b"HTTP/1.1 200 OK\r\nContent-Type: application/wasm\r\nContent-Length: 4\r\nConnection: close\r\n\r\n\x00asm";
        assert_eq!(out, expected);
    }
}
