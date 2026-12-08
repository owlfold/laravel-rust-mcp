//! Sign-in for the standard [`Endpoint`](crate::Endpoint): an MCP server is an OAuth 2.1
//! resource server. It validates a bearer token on **every** request, before the body is
//! parsed, answers `401` with `WWW-Authenticate: Bearer resource_metadata="…"` when the token
//! is missing or invalid, `403 insufficient_scope` when a tool needs more, and publishes a
//! Protected Resource Metadata document (RFC 9728) that points clients to the authorization
//! server.
//!
//! This crate does not issue or decode tokens: an [`Authenticator`] does that — look an API
//! token up in your database (hash it first), introspect it at the authorization server, or
//! verify a JWT with the library of your choice (check `aud` against your resource URI).

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;

use http::HeaderMap;
use serde_json::{Map, Value, json};

use crate::server::{Context, Event};
use crate::tool::BoxFuture;

/// What an [`Authenticator`] sees of the request: its headers and its bearer token. The body
/// is not parsed yet.
#[derive(Debug, Clone, Copy)]
pub struct AuthRequest<'a> {
    /// The `Authorization: Bearer …` token, if any (see [`bearer_token`]).
    pub bearer: Option<&'a str>,
    /// All request headers (for an agent name header, a tenant, …).
    pub headers: &'a HeaderMap,
}

/// Why a request was not signed in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    /// No token: `401` with `WWW-Authenticate: Bearer resource_metadata="…"`.
    Missing,
    /// A token that is unknown, expired, revoked or meant for another resource: `401` with
    /// `error="invalid_token"`.
    Invalid,
    /// A valid token that may not use this server at all (a blocked account): `403`.
    Forbidden,
    /// The check itself failed (database down): `503`. Nothing of the cause is sent.
    Unavailable,
}

impl std::fmt::Debug for AuthError {
    // Never prints a token: there is none to print.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Missing => "Missing",
            Self::Invalid => "Invalid",
            Self::Forbidden => "Forbidden",
            Self::Unavailable => "Unavailable",
        })
    }
}

/// Signs a request in and gives the [`Context`] its calls run with.
pub trait Authenticator: Send + Sync {
    /// The signed-in caller.
    type Context: Context;

    /// Validate the request's credentials.
    fn authenticate<'a>(
        &'a self,
        request: AuthRequest<'a>,
    ) -> BoxFuture<'a, Result<Self::Context, AuthError>>;
}

/// No sign-in: every request runs as [`Anonymous`] (local tools, a public read-only server).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoAuth;

impl Authenticator for NoAuth {
    type Context = Anonymous;

    fn authenticate<'a>(
        &'a self,
        _: AuthRequest<'a>,
    ) -> BoxFuture<'a, Result<Anonymous, AuthError>> {
        Box::pin(async { Ok(Anonymous) })
    }
}

/// A caller without scopes: it sees and calls only what needs no scope.
#[derive(Debug, Clone, Copy, Default)]
pub struct Anonymous;

impl Context for Anonymous {
    fn has_scope(&self, _: &str) -> bool {
        false
    }
}

/// A signed-in caller: who (`subject`), with which token, from which agent, with which scopes.
///
/// [`has_scope`](Context::has_scope) honours a simple hierarchy, as the MCP authorization
/// specification asks: the scope `board` grants `board:read` and `board:write`; `board:read`
/// grants only itself.
#[derive(Clone, PartialEq, Eq)]
pub struct Principal {
    /// The user (or service) the token belongs to.
    pub subject: String,
    /// Your token's id (never the token itself), for audit rows and rate-limit keys.
    pub token_id: Option<String>,
    /// The agent acting for the user, when you know it (say, from an `X-Agent-Name` header
    /// you read in your authenticator). Self-reported: use it for display and routing, not for
    /// permissions.
    pub agent: Option<String>,
    /// Granted scopes.
    pub scopes: HashSet<String>,
}

impl std::fmt::Debug for Principal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Principal")
            .field("subject", &self.subject)
            .field("token_id", &self.token_id)
            .field("agent", &self.agent)
            .field("scopes", &self.scopes)
            .finish()
    }
}

impl Principal {
    /// A caller with these scopes.
    pub fn new(
        subject: impl Into<String>,
        scopes: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            subject: subject.into(),
            token_id: None,
            agent: None,
            scopes: scopes.into_iter().map(Into::into).collect(),
        }
    }

    /// With a token id.
    #[must_use]
    pub fn token_id(mut self, id: impl Into<String>) -> Self {
        self.token_id = Some(id.into());
        self
    }

    /// With an agent name.
    #[must_use]
    pub fn agent(mut self, agent: impl Into<String>) -> Self {
        self.agent = Some(agent.into());
        self
    }
}

/// Whether `granted` covers `required`: equal, or a parent (`board` covers `board:read`).
pub fn scope_covers(granted: &str, required: &str) -> bool {
    granted == required
        || (required.len() > granted.len()
            && required.starts_with(granted)
            && required.as_bytes()[granted.len()] == b':')
}

impl Context for Principal {
    fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|g| scope_covers(g, scope))
    }

    fn record<'a>(&'a self, _: Event<'a>) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// A fixed set of tokens (an internal server, tests, a single-user tool). Tokens are compared
/// in constant time; keep them long and random (32+ bytes).
pub struct StaticTokens {
    tokens: Vec<(Vec<u8>, Principal)>,
}

impl std::fmt::Debug for StaticTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticTokens")
            .field("tokens", &self.tokens.len())
            .finish()
    }
}

impl StaticTokens {
    /// No tokens yet.
    pub fn new() -> Self {
        Self { tokens: Vec::new() }
    }

    /// Accept `token` as `principal`.
    #[must_use]
    pub fn token(mut self, token: impl AsRef<[u8]>, principal: Principal) -> Self {
        self.tokens.push((token.as_ref().to_vec(), principal));
        self
    }
}

impl Default for StaticTokens {
    fn default() -> Self {
        Self::new()
    }
}

impl Authenticator for StaticTokens {
    type Context = Principal;

    fn authenticate<'a>(
        &'a self,
        request: AuthRequest<'a>,
    ) -> BoxFuture<'a, Result<Principal, AuthError>> {
        Box::pin(async move {
            let token = request.bearer.ok_or(AuthError::Missing)?;
            // Compare with every token, so the time does not tell which one matched.
            let mut found = None;
            for (known, principal) in &self.tokens {
                if constant_time_eq(known, token.as_bytes()) && found.is_none() {
                    found = Some(principal.clone());
                }
            }
            found.ok_or(AuthError::Invalid)
        })
    }
}

/// An [`Authenticator`] from an async function of the owned request parts.
///
/// ```
/// use owlfold_laravel_mcp::{AuthError, FnAuthenticator, Principal};
///
/// let auth = FnAuthenticator::new(|bearer: Option<String>, _headers| async move {
///     match bearer.as_deref() {
///         Some("secret-token-for-tests-only") => Ok(Principal::new("user-1", ["board:read"])),
///         Some(_) => Err(AuthError::Invalid),
///         None => Err(AuthError::Missing),
///     }
/// });
/// ```
pub struct FnAuthenticator<F> {
    f: F,
}

impl<F> std::fmt::Debug for FnAuthenticator<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FnAuthenticator")
    }
}

impl<F> FnAuthenticator<F> {
    /// Wrap `f(bearer, headers)`.
    pub fn new<Fut, C>(f: F) -> Self
    where
        F: Fn(Option<String>, HeaderMap) -> Fut + Send + Sync,
        Fut: Future<Output = Result<C, AuthError>> + Send + 'static,
        C: Context + 'static,
    {
        Self { f }
    }
}

impl<F, Fut, C> Authenticator for FnAuthenticator<F>
where
    F: Fn(Option<String>, HeaderMap) -> Fut + Send + Sync,
    Fut: Future<Output = Result<C, AuthError>> + Send + 'static,
    C: Context + 'static,
{
    type Context = C;

    fn authenticate<'a>(&'a self, request: AuthRequest<'a>) -> BoxFuture<'a, Result<C, AuthError>> {
        Box::pin((self.f)(
            request.bearer.map(str::to_owned),
            request.headers.clone(),
        ))
    }
}

impl<T: Authenticator> Authenticator for Arc<T> {
    type Context = T::Context;

    fn authenticate<'a>(
        &'a self,
        request: AuthRequest<'a>,
    ) -> BoxFuture<'a, Result<T::Context, AuthError>> {
        (**self).authenticate(request)
    }
}

/// The token of an `Authorization: Bearer <token>` header (the scheme is case-insensitive).
/// `None` without one, with another scheme, with an empty token, or with more than one
/// `Authorization` header. Tokens in the query string are never read (OAuth 2.1).
pub fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(http::header::AUTHORIZATION).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let value = value.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() && !token.contains(' '))
        .then_some(token)
}

/// Compare two secrets in time that depends only on their lengths, not on where they differ.
/// (Better still: store a hash of each token, look it up by hash, and compare hashes.)
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

/// OAuth 2.0 Protected Resource Metadata (RFC 9728), the document an MCP server publishes at
/// [`ProtectedResourceMetadata::well_known_path`] so that clients find its authorization
/// server.
///
/// ```
/// use owlfold_laravel_mcp::ProtectedResourceMetadata;
///
/// let meta = ProtectedResourceMetadata::new("https://example.com/mcp")
///     .authorization_server("https://auth.example.com")
///     .scopes(["board:read", "board:write"]);
/// assert_eq!(meta.well_known_path(), "/.well-known/oauth-protected-resource/mcp");
/// assert_eq!(meta.url(), "https://example.com/.well-known/oauth-protected-resource/mcp");
/// assert_eq!(meta.to_json()["resource"], "https://example.com/mcp");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedResourceMetadata {
    /// The resource identifier: the MCP endpoint's canonical URL (no fragment, no trailing
    /// slash). Tokens must be issued for exactly this audience.
    pub resource: String,
    /// Issuer URLs of the authorization servers.
    pub authorization_servers: Vec<String>,
    /// The scopes needed for basic use (more are asked for step by step with `403`).
    pub scopes_supported: Vec<String>,
    /// A human name.
    pub resource_name: Option<String>,
    /// A documentation URL.
    pub resource_documentation: Option<String>,
}

impl ProtectedResourceMetadata {
    /// Metadata of the MCP endpoint at `resource`.
    pub fn new(resource: impl Into<String>) -> Self {
        Self {
            resource: resource.into(),
            authorization_servers: Vec::new(),
            scopes_supported: Vec::new(),
            resource_name: None,
            resource_documentation: None,
        }
    }

    /// Add an authorization server (its issuer URL).
    #[must_use]
    pub fn authorization_server(mut self, issuer: impl Into<String>) -> Self {
        self.authorization_servers.push(issuer.into());
        self
    }

    /// The scopes for basic use.
    #[must_use]
    pub fn scopes(mut self, scopes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.scopes_supported = scopes.into_iter().map(Into::into).collect();
        self
    }

    /// A human name.
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.resource_name = Some(name.into());
        self
    }

    /// A documentation URL.
    #[must_use]
    pub fn documentation(mut self, url: impl Into<String>) -> Self {
        self.resource_documentation = Some(url.into());
        self
    }

    /// The path to serve the document at: `/.well-known/oauth-protected-resource` followed by
    /// the resource's path (RFC 9728 §3.1), e.g. `/.well-known/oauth-protected-resource/mcp`.
    pub fn well_known_path(&self) -> String {
        let path = split_url(&self.resource).map_or("", |(_, path)| path);
        let path = path.trim_end_matches('/');
        format!("/.well-known/oauth-protected-resource{path}")
    }

    /// The document's full URL, for `WWW-Authenticate: Bearer resource_metadata="…"`.
    pub fn url(&self) -> String {
        let origin = split_url(&self.resource).map_or(self.resource.as_str(), |(o, _)| o);
        format!("{origin}{}", self.well_known_path())
    }

    /// The JSON document.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("resource".into(), self.resource.clone().into());
        out.insert(
            "authorization_servers".into(),
            self.authorization_servers.clone().into(),
        );
        if !self.scopes_supported.is_empty() {
            out.insert(
                "scopes_supported".into(),
                self.scopes_supported.clone().into(),
            );
        }
        out.insert("bearer_methods_supported".into(), json!(["header"]));
        if let Some(name) = &self.resource_name {
            out.insert("resource_name".into(), name.clone().into());
        }
        if let Some(url) = &self.resource_documentation {
            out.insert("resource_documentation".into(), url.clone().into());
        }
        Value::Object(out)
    }

    /// The HTTP answer for [`well_known_path`](Self::well_known_path): `200`, JSON, cacheable
    /// for an hour, readable from any origin (it is public).
    pub fn response(&self) -> http::Response<String> {
        http::Response::builder()
            .status(200)
            .header("content-type", "application/json")
            .header("cache-control", "public, max-age=3600")
            .header("access-control-allow-origin", "*")
            .body(self.to_json().to_string())
            .unwrap_or_default()
    }
}

/// `(scheme://authority, /path)` of an absolute URL, without query and fragment.
fn split_url(url: &str) -> Option<(&str, &str)> {
    let scheme_end = url.find("://")? + 3;
    let rest = &url[scheme_end..];
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let path_start = rest.find('/').unwrap_or(rest.len());
    Some((&url[..scheme_end + path_start], &rest[path_start..]))
}

/// A `WWW-Authenticate: Bearer …` value. Parameters are quoted; `"` and `\` in values are
/// escaped, and control characters dropped, so no value can break the header.
pub fn www_authenticate(params: &[(&str, &str)]) -> String {
    let mut out = String::from("Bearer");
    for (i, (name, value)) in params.iter().enumerate() {
        out.push_str(if i == 0 { " " } else { ", " });
        out.push_str(name);
        out.push_str("=\"");
        for c in value.chars() {
            match c {
                '"' | '\\' => {
                    out.push('\\');
                    out.push(c);
                }
                c if c.is_control() => {}
                c if c.is_ascii() => out.push(c),
                _ => {}
            }
        }
        out.push('"');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bearer_tokens() {
        let mut h = HeaderMap::new();
        assert_eq!(bearer_token(&h), None);
        h.insert("authorization", "Bearer abc".parse().unwrap());
        assert_eq!(bearer_token(&h), Some("abc"));
        h.insert("authorization", "bearer  abc ".parse().unwrap());
        assert_eq!(bearer_token(&h), Some("abc"));
        h.insert("authorization", "Basic abc".parse().unwrap());
        assert_eq!(bearer_token(&h), None);
        h.insert("authorization", "Bearer ".parse().unwrap());
        assert_eq!(bearer_token(&h), None);
        h.insert("authorization", "Bearer a b".parse().unwrap());
        assert_eq!(bearer_token(&h), None);
        h.insert("authorization", "Bearer a".parse().unwrap());
        h.append("authorization", "Bearer b".parse().unwrap());
        assert_eq!(bearer_token(&h), None);
    }

    #[test]
    fn compares_in_constant_time() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn scopes_have_a_hierarchy() {
        let p = Principal::new("u", ["board", "files:read"]);
        assert!(p.has_scope("board"));
        assert!(p.has_scope("board:read"));
        assert!(p.has_scope("files:read"));
        assert!(!p.has_scope("files:write"));
        assert!(!p.has_scope("files"));
        assert!(!p.has_scope("boards"));
        assert!(!p.has_scope("board-x"));
    }

    #[test]
    fn builds_metadata_urls() {
        let root = ProtectedResourceMetadata::new("https://example.com");
        assert_eq!(
            root.well_known_path(),
            "/.well-known/oauth-protected-resource"
        );
        assert_eq!(
            root.url(),
            "https://example.com/.well-known/oauth-protected-resource"
        );
        let port = ProtectedResourceMetadata::new("http://localhost:3000/api/mcp/");
        assert_eq!(
            port.url(),
            "http://localhost:3000/.well-known/oauth-protected-resource/api/mcp"
        );
    }

    #[test]
    fn quotes_header_parameters() {
        assert_eq!(
            www_authenticate(&[("error", "insufficient_scope"), ("scope", "a\"b\r\nc")]),
            r#"Bearer error="insufficient_scope", scope="a\"bc""#
        );
    }

    #[test]
    fn debug_never_prints_tokens() {
        let tokens = StaticTokens::new().token("s3cr3t-token", Principal::new("u", ["x"]));
        assert!(!format!("{tokens:?}").contains("s3cr3t"));
    }
}
