//! A Model Context Protocol (MCP) server library for Rust web applications — axum, [Laravel
//! Rust](https://laravel.com/rust/docs) or any stack that speaks the `http` crate.
//!
//! **Standard mode** (new projects): [`Server::builder`] and an [`Endpoint`].
//!
//! - Protocol: the stateless `2026-07-28` revision (`server/discover`, per-request `_meta`,
//!   `resultType`, caching hints, `Mcp-*` header checks) and the `initialize`-based
//!   `2025-11-25`, `2025-06-18` and `2025-03-26` revisions on the same endpoint, without
//!   sessions: any instance answers any request.
//! - Tools ([`ToolDefinition`], [`Tool`]; typed with [`TypedTool`] and, with the `schemars`
//!   feature, JSON Schemas from your types), resources and resource templates
//!   ([`Resource`], [`ResourceTemplate`]), prompts ([`Prompt`]), completion ([`Completer`]),
//!   cursor pagination.
//! - Security: size and depth limits before and while parsing, the `Origin` check, sign-in
//!   before anything is parsed ([`Authenticator`], OAuth 2.1 resource-server challenges,
//!   [`ProtectedResourceMetadata`]), scopes per tool, prompt and resource, a rate-limit hook
//!   ([`RateLimiter`]), an audit hook ([`Context::record`]), [`content::untrusted`] for text
//!   other people wrote.
//! - Integrations: the `axum` module (feature `axum`) and the `laravel` module
//!   (feature `laravel`).
//!
//! **PHP-compatible mode**: [`Server::new`] with a [`Transport`] answers byte for byte as a PHP
//! Laravel MCP server does, and [`Server::route`] lets a Rust service answer next to the PHP
//! one, tool by tool ([`php_json`], [`php`]).
//!
//! ```
//! use owlfold_laravel_mcp::{Endpoint, HttpRequest, NoAuth, Server, ToolDefinition, ToolResult};
//! use owlfold_laravel_mcp::{Anonymous, BoxFuture, Tool, ToolError};
//! use serde_json::{Map, Value, json};
//!
//! struct Hello;
//! impl Tool<Anonymous> for Hello {
//!     fn call<'a>(&'a self, _: &'a Anonymous, _: Map<String, Value>)
//!         -> BoxFuture<'a, Result<ToolResult, ToolError>> {
//!         Box::pin(async { Ok(ToolResult::structured(json!({"hello": "world"}))) })
//!     }
//! }
//!
//! let server = Server::builder("demo", "1.0.0")
//!     .tool(ToolDefinition::new("hello").description("Says hello.").read_only(), Hello)
//!     .build();
//! let endpoint = Endpoint::new(server, NoAuth);
//!
//! let mut headers = http::HeaderMap::new();
//! for (name, value) in [
//!     ("mcp-protocol-version", "2026-07-28"),
//!     ("mcp-method", "tools/call"),
//!     ("mcp-name", "hello"),
//! ] {
//!     headers.insert(name, value.parse().unwrap());
//! }
//! let body = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"hello",
//!   "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
//!            "io.modelcontextprotocol/clientCapabilities":{}}}}"#;
//! # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
//! let reply = endpoint
//!     .handle(HttpRequest { method: &http::Method::POST, headers: &headers, body })
//!     .await;
//! assert_eq!(reply.status, 200);
//! let answer: Value = serde_json::from_str(&reply.body).unwrap();
//! assert_eq!(answer["result"]["structuredContent"]["hello"], "world");
//! assert_eq!(answer["result"]["resultType"], "complete");
//! # });
//! ```

#![forbid(unsafe_code)]

pub mod auth;
#[cfg(feature = "axum")]
pub mod axum;
pub mod content;
mod endpoint;
pub mod jsonrpc;
#[cfg(feature = "laravel")]
pub mod laravel;
pub mod php;
pub mod php_json;
mod primitives;
mod server;
mod standard;
mod tool;
mod transport;
mod typed;

pub use auth::{
    Anonymous, AuthError, AuthRequest, Authenticator, FnAuthenticator, NoAuth, Principal,
    ProtectedResourceMetadata, StaticTokens, bearer_token, constant_time_eq,
};
pub use endpoint::{Call, Endpoint, HttpRequest, RateLimited, RateLimiter, normalize_origin};
pub use http;
pub use jsonrpc::Id;
pub use primitives::{
    Completer, Prompt, PromptArgument, PromptHandler, PromptResult, Resource, ResourceContents,
    ResourceHandler, ResourceTemplate, StaticResource, TextPrompt,
};
pub use server::{
    CachePolicy, CacheScope, Context, Event, LATEST_PROTOCOL_VERSION, Messages, Method,
    MethodOutcome, Mode, Outcome, PROTOCOL_VERSIONS, Route, STANDARD_PROTOCOL_VERSIONS, Server,
    ServerBuilder, ServerInfo, Status, is_stateless_version,
};
pub use standard::{
    META_CLIENT_CAPABILITIES, META_CLIENT_INFO, META_PROTOCOL_VERSION, META_SERVER_INFO,
};
pub use tool::{BoxFuture, Tool, ToolDefinition, ToolError, ToolResult};
pub use transport::{Incoming, Reply, Transport, url_host};
pub use typed::TypedTool;
#[cfg(feature = "schemars")]
pub use typed::schema_for;
