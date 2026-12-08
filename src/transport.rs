//! Stateless Streamable HTTP: one JSON-RPC message per `POST`, one JSON answer (or `202` with no
//! body for notifications). No server-sent events and no `Mcp-Session-Id`, so any instance of
//! the server — Rust or PHP — can answer any request.

use serde_json::{Map, Value};

use crate::jsonrpc::{self, code};
use crate::php_json::{self, Flags};

/// The parts of an HTTP request the transport looks at. Build it from any framework's request.
#[derive(Debug, Clone, Copy)]
pub struct Incoming<'a> {
    /// The HTTP method, such as `POST`.
    pub method: &'a str,
    /// The `Origin` header, if any.
    pub origin: Option<&'a str>,
    /// The `Content-Length` header, if any.
    pub content_length: Option<&'a str>,
    /// The request body.
    pub body: &'a [u8],
}

/// The transport's checks and their limits.
#[derive(Debug, Clone)]
pub struct Transport {
    /// The largest body accepted, in bytes (`413` above it).
    pub max_body_bytes: usize,
    /// The host a browser `Origin` must have (the DNS-rebinding guard the MCP specification asks
    /// for). Requests without an `Origin` header — agents, desktop clients — always pass; with
    /// `None`, any `Origin` is refused.
    pub allowed_host: Option<String>,
    /// The deepest nesting accepted, as PHP's `json_decode($raw, true, $depth)` counts it.
    pub max_depth: usize,
}

impl Transport {
    /// Limits of a server reachable at `app_url` (such as `https://example.com`): its host is the
    /// one allowed `Origin`.
    pub fn new(app_url: &str, max_body_bytes: usize) -> Self {
        Self {
            max_body_bytes,
            allowed_host: url_host(app_url).map(str::to_owned),
            max_depth: 64,
        }
    }

    /// The one JSON-RPC message of a `POST`, or the HTTP answer that refuses the request — in
    /// the order and with the texts of a PHP Laravel MCP controller: method (`405`), `Origin`
    /// (`403`), size (`413`), JSON (`400` parse error), an object that is not empty and not a
    /// batch (`400`).
    ///
    /// # Errors
    ///
    /// The [`Reply`] to send instead.
    pub fn read(&self, request: &Incoming<'_>) -> Result<Map<String, Value>, Reply> {
        if !request.method.eq_ignore_ascii_case("POST") {
            return Err(Reply::method_not_allowed());
        }
        if !self.origin_allowed(request.origin) {
            return Err(Reply::rpc_error(
                403,
                code::INVALID_REQUEST,
                "Origin not allowed.",
            ));
        }
        let declared = request.content_length.map_or(0, php_int);
        if declared > self.max_body_bytes || request.body.len() > self.max_body_bytes {
            return Err(Reply::rpc_error(
                413,
                code::INVALID_REQUEST,
                "Request body too large.",
            ));
        }
        let value: Value = match serde_json::from_slice(request.body) {
            Ok(value) if depth(&value) <= self.max_depth => value,
            _ => return Err(Reply::rpc_error(400, code::PARSE_ERROR, "Parse error.")),
        };
        let empty = match &value {
            Value::Array(items) => items.is_empty(),
            Value::Object(map) => map.is_empty(),
            _ => true,
        };
        if empty {
            return Err(Reply::rpc_error(
                400,
                code::INVALID_REQUEST,
                "Invalid Request.",
            ));
        }
        if crate::php::is_list(&value) {
            return Err(Reply::rpc_error(
                400,
                code::INVALID_REQUEST,
                "Batch requests are not supported.",
            ));
        }
        match value {
            Value::Object(map) => Ok(map),
            _ => Err(Reply::rpc_error(
                400,
                code::INVALID_REQUEST,
                "Invalid Request.",
            )),
        }
    }

    /// The DNS-rebinding guard: no `Origin`, or one whose host is the allowed host.
    pub fn origin_allowed(&self, origin: Option<&str>) -> bool {
        match origin {
            None | Some("") => true,
            Some(origin) => match (url_host(origin), self.allowed_host.as_deref()) {
                (Some(host), Some(allowed)) => host.eq_ignore_ascii_case(allowed),
                _ => false,
            },
        }
    }
}

/// An HTTP answer: status, headers and body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The status code.
    pub status: u16,
    /// Headers, in order.
    pub headers: Vec<(&'static str, String)>,
    /// The body.
    pub body: String,
}

impl Reply {
    /// `200` with a JSON-RPC message, encoded as `json_encode($message, JSON_UNESCAPED_UNICODE |
    /// JSON_UNESCAPED_SLASHES)`.
    pub fn message(message: &Value) -> Self {
        Self::json(200, php_json::to_string(message))
    }

    /// `202` without a body: a notification or a client's response was received.
    pub fn accepted() -> Self {
        Self {
            status: 202,
            headers: vec![("content-type", "text/html; charset=utf-8".to_owned())],
            body: String::new(),
        }
    }

    /// `405` with `Allow: POST`: this transport has no `GET` stream and no session to `DELETE`.
    pub fn method_not_allowed() -> Self {
        Self {
            status: 405,
            headers: vec![
                ("content-type", "text/html; charset=utf-8".to_owned()),
                ("allow", "POST".to_owned()),
            ],
            body: String::new(),
        }
    }

    /// A JSON-RPC error without an id and with an HTTP error status (transport or sign-in
    /// failures), encoded as Laravel's `response()->json()` does without options.
    pub fn rpc_error(status: u16, code: i64, message: &str) -> Self {
        Self::json(
            status,
            php_json::encode(&jsonrpc::error(None, code, message), Flags::DEFAULT),
        )
    }

    /// Any JSON body.
    pub fn json(status: u16, body: String) -> Self {
        Self {
            status,
            headers: vec![("content-type", "application/json".to_owned())],
            body,
        }
    }

    /// A JSON-RPC message with a status, encoded by `serde_json` (standard mode); never stored
    /// by caches (`cache-control: no-store`): MCP answers are per caller.
    pub fn standard(status: u16, message: &Value) -> Self {
        Self::json(status, message.to_string()).with_header("cache-control", "no-store")
    }

    /// A status without a body.
    pub fn empty(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: String::new(),
        }
    }

    /// Add a header.
    #[must_use]
    pub fn with_header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    /// The `http` crate's response: return it from an axum or Laravel Rust handler as it is.
    /// A header whose value is not a valid HTTP header value is left out (never a panic); an
    /// invalid status becomes `500`.
    pub fn into_http(self) -> http::Response<String> {
        let mut response = http::Response::new(self.body);
        *response.status_mut() = http::StatusCode::from_u16(self.status)
            .unwrap_or(http::StatusCode::INTERNAL_SERVER_ERROR);
        let headers = response.headers_mut();
        for (name, value) in self.headers {
            if let (Ok(name), Ok(value)) = (
                http::HeaderName::from_bytes(name.as_bytes()),
                http::HeaderValue::from_str(&value),
            ) {
                headers.append(name, value);
            }
        }
        response
    }
}

/// PHP's `(int) $header`: leading digits, anything else is 0.
fn php_int(header: &str) -> usize {
    let digits: String = header
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits
        .parse()
        .unwrap_or(if digits.is_empty() { 0 } else { usize::MAX })
}

/// Nesting as PHP's JSON parser counts it: each array or object is one level.
pub(crate) fn depth(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
        Value::Object(map) => 1 + map.values().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// The host of `scheme://[user@]host[:port]/…` (`[…]` for IPv6), like `parse_url($url,
/// PHP_URL_HOST)` for the URLs browsers send as `Origin`.
pub fn url_host(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(v6) = host_port.strip_prefix('[') {
        &host_port[..=v6.find(']')? + 1]
    } else {
        host_port.split(':').next()?
    };
    (!host.is_empty()).then_some(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(body: &str) -> Incoming<'_> {
        Incoming {
            method: "POST",
            origin: None,
            content_length: None,
            body: body.as_bytes(),
        }
    }

    #[test]
    fn reads_one_message() {
        let t = Transport::new("https://devsense.work", 1024);
        assert!(
            t.read(&post(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
                .is_ok()
        );
        let status = |body: &str| t.read(&post(body)).unwrap_err().status;
        assert_eq!(status("{"), 400);
        assert_eq!(status("{}"), 400);
        assert_eq!(status("[]"), 400);
        assert_eq!(status("5"), 400);
        assert_eq!(
            t.read(&post(r#"[{"id":1}]"#)).unwrap_err().body,
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Batch requests are not supported."}}"#
        );
        assert_eq!(status(&"[".repeat(65)), 400);
        let deep = format!("{{\"a\":{}1{}}}", "[".repeat(63), "]".repeat(63));
        assert!(t.read(&post(&deep)).is_ok());
        let deeper = format!("{{\"a\":{}1{}}}", "[".repeat(64), "]".repeat(64));
        assert_eq!(status(&deeper), 400);
    }

    #[test]
    fn refuses_other_methods_big_bodies_and_foreign_origins() {
        let t = Transport::new("https://devsense.work/", 10);
        let get = Incoming {
            method: "GET",
            ..post("")
        };
        assert_eq!(t.read(&get).unwrap_err(), Reply::method_not_allowed());
        let big = Incoming {
            content_length: Some("11"),
            ..post("{}")
        };
        assert_eq!(t.read(&big).unwrap_err().status, 413);
        assert_eq!(t.read(&post("{\"aaaaaaaaaa\":1}")).unwrap_err().status, 413);
        let foreign = Incoming {
            origin: Some("https://evil.example"),
            ..post("{}")
        };
        assert_eq!(t.read(&foreign).unwrap_err().status, 403);
        assert!(t.origin_allowed(Some("https://DevSense.work:443")));
        assert!(!t.origin_allowed(Some("null")));
    }

    #[test]
    fn finds_the_host_of_a_url() {
        assert_eq!(url_host("https://a.example:8080/x"), Some("a.example"));
        assert_eq!(url_host("http://u:p@b.example"), Some("b.example"));
        assert_eq!(url_host("http://[::1]:80"), Some("[::1]"));
        assert_eq!(url_host("null"), None);
    }
}
