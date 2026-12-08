//! The standard Streamable HTTP endpoint: everything between an HTTP request and
//! [`Server::handle`], in the order that keeps the server safe.
//!
//! 1. Method: `POST` only (`405`, `Allow: POST`) — no `GET` stream, no session to `DELETE`.
//! 2. `Origin` (DNS rebinding): requests without one pass; with one, it must be allowed (`403`).
//! 3. Size before parsing: `Content-Length` and the body against the limit (`413`).
//! 4. `Content-Type` (`415`) and `Accept` (`406`).
//! 5. Sign-in on every request, before the body is parsed: `401` with
//!    `WWW-Authenticate: Bearer resource_metadata="…"`.
//! 6. JSON with a depth limit (`400` parse error), one message per request (batches: `400`).
//! 7. The `MCP-Protocol-Version`, `Mcp-Method`, `Mcp-Name` and `Mcp-Param-*` headers of a
//!    stateless-era request must match its body (`400`, `HeaderMismatch`).
//! 8. Rate limit ([`RateLimiter`], `429` with `Retry-After`).
//! 9. Dispatch: scopes are checked per tool, prompt and resource (`403 insufficient_scope`).

use std::sync::Arc;

use base64::Engine as _;
use http::HeaderMap;
use serde_json::{Map, Value};

use crate::auth::{AuthError, AuthRequest, Authenticator, ProtectedResourceMetadata, bearer_token};
use crate::jsonrpc::{self, Id, code};
use crate::server::{Outcome, Server, is_stateless_version};
use crate::standard::META_PROTOCOL_VERSION;
use crate::tool::BoxFuture;
use crate::transport::{Reply, depth};

/// The parts of an HTTP request the endpoint reads.
#[derive(Debug, Clone, Copy)]
pub struct HttpRequest<'a> {
    /// The method.
    pub method: &'a http::Method,
    /// The headers.
    pub headers: &'a HeaderMap,
    /// The body, read with at most [`Endpoint::max_body_bytes`] (+1, to tell "too large").
    pub body: &'a [u8],
}

/// A call about to be dispatched, for a [`RateLimiter`].
#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    /// The JSON-RPC method.
    pub method: &'a str,
    /// `params.name` (tools, prompts) or `params.uri` (resources), if any.
    pub name: Option<&'a str>,
}

/// A refusal by a [`RateLimiter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimited {
    /// Seconds until the caller may try again (`Retry-After`).
    pub retry_after_secs: u64,
}

/// Counts calls per caller (per token, per user, per tool) and refuses those over the limit.
/// Runs after sign-in and before dispatch, for every message — notifications included.
pub trait RateLimiter<C>: Send + Sync {
    /// `Ok` to go on; [`RateLimited`] for `429`.
    fn check<'a>(
        &'a self,
        context: &'a C,
        call: Call<'a>,
    ) -> BoxFuture<'a, Result<(), RateLimited>>;
}

/// An MCP endpoint for one URL: a standard-mode [`Server`], an [`Authenticator`], and the
/// transport's limits.
///
/// ```
/// use owlfold_laravel_mcp::{Endpoint, HttpRequest, NoAuth, Server};
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let endpoint = Endpoint::new(Server::builder("demo", "1.0.0").build(), NoAuth);
/// let mut headers = http::HeaderMap::new();
/// headers.insert("content-type", "application/json".parse().unwrap());
/// let body = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#;
/// let reply = endpoint
///     .handle(HttpRequest { method: &http::Method::POST, headers: &headers, body })
///     .await;
/// assert_eq!(reply.status, 200);
/// # });
/// ```
pub struct Endpoint<A: Authenticator> {
    server: Arc<Server<A::Context>>,
    auth: A,
    allowed_origins: Vec<String>,
    max_body_bytes: usize,
    max_depth: usize,
    metadata: Option<ProtectedResourceMetadata>,
    rate_limiter: Option<Arc<dyn RateLimiter<A::Context>>>,
    check_headers: bool,
}

impl<A: Authenticator> std::fmt::Debug for Endpoint<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("server", &self.server)
            .field("allowed_origins", &self.allowed_origins)
            .field("max_body_bytes", &self.max_body_bytes)
            .field("max_depth", &self.max_depth)
            .finish_non_exhaustive()
    }
}

impl<A: Authenticator> Endpoint<A> {
    /// An endpoint with safe defaults: 1 MiB bodies, JSON depth 64, no browser origins, header
    /// checks on.
    pub fn new(server: Server<A::Context>, auth: A) -> Self {
        Self {
            server: Arc::new(server),
            auth,
            allowed_origins: Vec::new(),
            max_body_bytes: 1024 * 1024,
            max_depth: 64,
            metadata: None,
            rate_limiter: None,
            check_headers: true,
        }
    }

    /// Allow browser requests from this origin (`https://app.example.com`; scheme, host and
    /// port compared, default ports ignored). Requests without `Origin` (agents, desktop
    /// clients) always pass. Add every origin a browser-based client runs on — and nothing
    /// else.
    #[must_use]
    pub fn allow_origin(mut self, origin: &str) -> Self {
        if let Some(origin) = normalize_origin(origin) {
            self.allowed_origins.push(origin);
        }
        self
    }

    /// The largest request body, in bytes (default 1 MiB).
    #[must_use]
    pub fn max_body_bytes(mut self, bytes: usize) -> Self {
        self.max_body_bytes = bytes;
        self
    }

    /// The deepest JSON nesting accepted (default 64; arrays and objects count one level
    /// each).
    #[must_use]
    pub fn max_depth(mut self, depth: usize) -> Self {
        self.max_depth = depth;
        self
    }

    /// The OAuth Protected Resource Metadata of this endpoint: its URL goes into every
    /// `WWW-Authenticate` challenge, and `axum::router` (feature `axum`) serves the document.
    #[must_use]
    pub fn oauth(mut self, metadata: ProtectedResourceMetadata) -> Self {
        self.metadata = Some(metadata);
        self
    }

    /// A rate limiter.
    #[must_use]
    pub fn rate_limiter(mut self, limiter: impl RateLimiter<A::Context> + 'static) -> Self {
        self.rate_limiter = Some(Arc::new(limiter));
        self
    }

    /// Whether stateless-era requests must carry matching `Mcp-*` headers (default `true`, as
    /// the specification requires; turn off only behind a gateway that strips them).
    #[must_use]
    pub fn check_headers(mut self, check: bool) -> Self {
        self.check_headers = check;
        self
    }

    /// The server.
    pub fn server(&self) -> &Server<A::Context> {
        &self.server
    }

    /// The body limit, for reading the body before [`handle`](Self::handle).
    pub fn body_limit(&self) -> usize {
        self.max_body_bytes
    }

    /// The Protected Resource Metadata, if set.
    pub fn metadata(&self) -> Option<&ProtectedResourceMetadata> {
        self.metadata.as_ref()
    }

    /// The checks that need only the method and the headers (1–4 above): call this before
    /// reading the body; `Some` is the answer.
    pub fn precheck(&self, method: &http::Method, headers: &HeaderMap) -> Option<Reply> {
        if method != http::Method::POST {
            return Some(Reply::empty(405).with_header("allow", "POST"));
        }
        if let Some(origin) = headers.get(http::header::ORIGIN) {
            let allowed = origin
                .to_str()
                .ok()
                .and_then(normalize_origin)
                .is_some_and(|o| self.allowed_origins.contains(&o));
            if !allowed {
                return Some(refusal(403, code::INVALID_REQUEST, "Origin not allowed."));
            }
        }
        if let Some(length) = headers.get(http::header::CONTENT_LENGTH) {
            match length
                .to_str()
                .ok()
                .and_then(|l| l.trim().parse::<u64>().ok())
            {
                Some(length) if length <= self.max_body_bytes as u64 => {}
                Some(_) => {
                    return Some(refusal(
                        413,
                        code::INVALID_REQUEST,
                        "Request body too large.",
                    ));
                }
                None => {
                    return Some(refusal(
                        400,
                        code::INVALID_REQUEST,
                        "Invalid Content-Length.",
                    ));
                }
            }
        }
        if let Some(content_type) = headers.get(http::header::CONTENT_TYPE) {
            let json = content_type
                .to_str()
                .ok()
                .and_then(|t| t.split(';').next())
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"));
            if !json {
                return Some(refusal(
                    415,
                    code::INVALID_REQUEST,
                    "Content-Type must be application/json.",
                ));
            }
        }
        if let Some(accept) = headers.get(http::header::ACCEPT) {
            let ok = accept.to_str().is_ok_and(|accept| {
                accept.split(',').any(|item| {
                    let media = item.split(';').next().unwrap_or("").trim();
                    ["application/json", "application/*", "*/*"]
                        .iter()
                        .any(|m| media.eq_ignore_ascii_case(m))
                })
            });
            if !ok {
                return Some(refusal(
                    406,
                    code::INVALID_REQUEST,
                    "Accept must allow application/json.",
                ));
            }
        }
        None
    }

    /// Answer one HTTP request.
    pub async fn handle(&self, request: HttpRequest<'_>) -> Reply {
        if let Some(reply) = self.precheck(request.method, request.headers) {
            return reply;
        }
        if request.body.len() > self.max_body_bytes {
            return refusal(413, code::INVALID_REQUEST, "Request body too large.");
        }

        let auth = AuthRequest {
            bearer: bearer_token(request.headers),
            headers: request.headers,
        };
        let context = match self.auth.authenticate(auth).await {
            Ok(context) => context,
            Err(error) => return self.unauthorized(error),
        };

        let value: Value = match serde_json::from_slice(request.body) {
            Ok(value) if depth(&value) <= self.max_depth => value,
            _ => return refusal(400, code::PARSE_ERROR, "Parse error."),
        };
        let message = match value {
            Value::Object(map) => map,
            Value::Array(_) => {
                return refusal(
                    400,
                    code::INVALID_REQUEST,
                    "Batch requests are not supported.",
                );
            }
            _ => return refusal(400, code::INVALID_REQUEST, "Invalid Request."),
        };

        if let Err(reply) = self.check_message_headers(&message, request.headers) {
            return reply;
        }

        let method = message.get("method").and_then(Value::as_str);
        if let (Some(limiter), Some(method)) = (&self.rate_limiter, method) {
            let params = message.get("params");
            let name = params
                .and_then(|p| p.get("name").or_else(|| p.get("uri")))
                .and_then(Value::as_str);
            if let Err(limited) = limiter.check(&context, Call { method, name }).await {
                let id = message.get("id").and_then(Id::from_value);
                return Reply::standard(
                    429,
                    &jsonrpc::error(id.as_ref(), code::RATE_LIMITED, "Rate limit exceeded."),
                )
                .with_header("retry-after", limited.retry_after_secs.to_string());
            }
        }

        match self.server.handle(&message, &context).await {
            Outcome::Accepted => Reply::empty(202),
            Outcome::Defer => Reply::empty(503),
            Outcome::Forbidden { message, scopes } => {
                let scope = scopes.join(" ");
                let mut params = vec![("error", "insufficient_scope"), ("scope", scope.as_str())];
                let url = self.metadata.as_ref().map(ProtectedResourceMetadata::url);
                if let Some(url) = &url {
                    params.push(("resource_metadata", url));
                }
                Reply::standard(403, &message)
                    .with_header("www-authenticate", crate::auth::www_authenticate(&params))
            }
            outcome => outcome.reply().unwrap_or_else(|| Reply::empty(503)),
        }
    }

    fn unauthorized(&self, error: AuthError) -> Reply {
        let url = self.metadata.as_ref().map(ProtectedResourceMetadata::url);
        let challenge = |extra: &[(&str, &str)]| {
            let mut params: Vec<(&str, &str)> = extra.to_vec();
            if let Some(url) = &url {
                params.push(("resource_metadata", url));
            }
            crate::auth::www_authenticate(&params)
        };
        match error {
            AuthError::Missing => refusal(401, code::UNAUTHORIZED, "Authentication required.")
                .with_header("www-authenticate", challenge(&[])),
            AuthError::Invalid => refusal(401, code::UNAUTHORIZED, "Invalid or expired token.")
                .with_header("www-authenticate", challenge(&[("error", "invalid_token")])),
            AuthError::Forbidden => refusal(403, code::UNAUTHORIZED, "Access denied."),
            AuthError::Unavailable => refusal(503, code::INTERNAL_ERROR, "Try again later."),
        }
    }

    /// Step 7: headers of a stateless-era request must mirror its body; a handshake-era
    /// `MCP-Protocol-Version` must be one this server speaks.
    fn check_message_headers(
        &self,
        message: &Map<String, Value>,
        headers: &HeaderMap,
    ) -> Result<(), Reply> {
        let id = message.get("id").and_then(Id::from_value);
        let mismatch = |text: &str| {
            Reply::standard(
                400,
                &jsonrpc::error(
                    id.as_ref(),
                    code::HEADER_MISMATCH,
                    &format!("Header mismatch: {text}"),
                ),
            )
        };
        let header = |name: &str| -> Result<Option<&str>, Reply> {
            match headers.get(name) {
                None => Ok(None),
                Some(value) => value
                    .to_str()
                    .map(Some)
                    .map_err(|_| mismatch(&format!("{name} has invalid characters"))),
            }
        };
        let params = message.get("params");
        let body_version = params
            .and_then(|p| p.get("_meta"))
            .and_then(|m| m.get(META_PROTOCOL_VERSION))
            .and_then(Value::as_str);
        let header_version = header("mcp-protocol-version")?;

        let Some(version) = body_version.filter(|v| is_stateless_version(v)) else {
            if let Some(version) = header_version
                && !self
                    .server
                    .info()
                    .protocol_versions
                    .iter()
                    .any(|v| v == version)
            {
                return Err(Reply::standard(
                    400,
                    &jsonrpc::error(
                        id.as_ref(),
                        code::INVALID_REQUEST,
                        "Unsupported protocol version.",
                    ),
                ));
            }
            return Ok(());
        };
        if !self.check_headers
            || !self
                .server
                .info()
                .protocol_versions
                .iter()
                .any(|v| v == version)
        {
            // An unsupported version is answered by the server (UnsupportedProtocolVersion).
            return Ok(());
        }
        if header_version != Some(version) {
            return Err(mismatch("MCP-Protocol-Version does not match the body"));
        }
        let method = message.get("method").and_then(Value::as_str);
        if method.is_some() && header("mcp-method")? != method {
            return Err(mismatch("Mcp-Method does not match the body"));
        }
        let name = match method {
            Some("tools/call" | "prompts/get") => params.and_then(|p| p.get("name")),
            Some("resources/read") => params.and_then(|p| p.get("uri")),
            _ => None,
        };
        if let Some(name) = name {
            let given = header("mcp-name")?.map(decode_header);
            match (given, name.as_str()) {
                (Some(Some(given)), Some(name)) if given == name => {}
                _ => return Err(mismatch("Mcp-Name does not match the body")),
            }
        }
        if method == Some("tools/call")
            && let Some(Value::String(tool)) = params.and_then(|p| p.get("name"))
            && let Some(definition) = self.server.tool_definition(tool)
        {
            let arguments = params.and_then(|p| p.get("arguments"));
            if let Some(text) = param_mismatch(&definition.input_schema, arguments, headers) {
                return Err(mismatch(&text));
            }
        }
        Ok(())
    }
}

/// Why the `Mcp-Param-*` headers of a `tools/call` do not mirror its arguments, if they do not.
fn param_mismatch(
    schema: &Value,
    arguments: Option<&Value>,
    headers: &HeaderMap,
) -> Option<String> {
    let mut annotated = Vec::new();
    mirrored_params(schema, &mut Vec::new(), &mut annotated, 0);
    for (path, header_name) in annotated {
        let value = path
            .iter()
            .try_fold(arguments.unwrap_or(&Value::Null), |v, key| v.get(key));
        let expected = match value {
            None | Some(Value::Null) => continue,
            Some(Value::String(s)) => s.clone(),
            Some(Value::Bool(b)) => b.to_string(),
            Some(Value::Number(n)) if n.is_i64() || n.is_u64() => n.to_string(),
            Some(_) => return Some(format!("Mcp-Param-{header_name} has no primitive value")),
        };
        let name = format!("mcp-param-{}", header_name.to_ascii_lowercase());
        let given = headers
            .get(name.as_str())
            .and_then(|v| v.to_str().ok())
            .and_then(decode_header);
        let same = match (&given, value) {
            (Some(given), Some(Value::Number(n))) => given.parse::<f64>().ok() == n.as_f64(),
            (Some(given), _) => *given == expected,
            _ => false,
        };
        if !same {
            return Some(format!("Mcp-Param-{header_name} does not match the body"));
        }
    }
    None
}

/// The properties of a schema annotated with `x-mcp-header`, reachable through `properties`
/// alone, with their paths.
fn mirrored_params(
    schema: &Value,
    path: &mut Vec<String>,
    out: &mut Vec<(Vec<String>, String)>,
    level: usize,
) {
    if level > 16 {
        return;
    }
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    for (key, property) in properties {
        path.push(key.clone());
        if let Some(name) = property.get("x-mcp-header").and_then(Value::as_str) {
            out.push((path.clone(), name.to_owned()));
        }
        mirrored_params(property, path, out, level + 1);
        path.pop();
    }
}

/// A header value, decoded from `=?base64?…?=` when it uses that form; `None` when the
/// encoded form does not decode to UTF-8.
fn decode_header(value: &str) -> Option<String> {
    match value
        .strip_prefix("=?base64?")
        .and_then(|v| v.strip_suffix("?="))
    {
        Some(encoded) => base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok()),
        None => Some(value.to_owned()),
    }
}

/// A JSON-RPC error without an id, with an HTTP status.
fn refusal(status: u16, code: i64, text: &str) -> Reply {
    Reply::standard(status, &jsonrpc::error(None, code, text))
}

/// `scheme://host[:port]` in lowercase, without a default port; `None` for anything that is
/// not such an origin (including `null`).
pub fn normalize_origin(origin: &str) -> Option<String> {
    let origin = origin.trim().trim_end_matches('/');
    let (scheme, rest) = origin.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") || rest.is_empty() {
        return None;
    }
    if rest.contains(['/', '@', '?', '#', ' ']) {
        return None;
    }
    let rest = rest.to_ascii_lowercase();
    let default_port = if scheme == "https" { "443" } else { "80" };
    let host_port = match rest.rsplit_once(':') {
        Some((host, port)) if port == default_port => host.to_owned(),
        _ => rest,
    };
    Some(format!("{scheme}://{host_port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_origins() {
        assert_eq!(
            normalize_origin("https://App.Example.com"),
            Some("https://app.example.com".into())
        );
        assert_eq!(
            normalize_origin("https://a.example:443"),
            Some("https://a.example".into())
        );
        assert_eq!(
            normalize_origin("http://localhost:3000"),
            Some("http://localhost:3000".into())
        );
        assert_eq!(
            normalize_origin("http://[::1]:80"),
            Some("http://[::1]".into())
        );
        assert_eq!(normalize_origin("null"), None);
        assert_eq!(normalize_origin("file://x"), None);
        assert_eq!(normalize_origin("https://a@b"), None);
    }

    #[test]
    fn decodes_header_values() {
        assert_eq!(decode_header("plain"), Some("plain".into()));
        assert_eq!(
            decode_header("=?base64?SGVsbG8sIOS4lueVjA==?="),
            Some("Hello, 世界".into())
        );
        assert_eq!(decode_header("=?base64?!!?="), None);
    }
}
