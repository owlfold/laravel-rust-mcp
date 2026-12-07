//! A Model Context Protocol (MCP) server core for [Laravel Rust](https://laravel.com/rust/docs),
//! axum or any Rust HTTP stack — with the exact wire format of a PHP Laravel MCP server, so a
//! Rust service can answer next to the PHP one, tool by tool, and take it over.
//!
//! - [`Transport`]: stateless Streamable HTTP (one `POST`, one JSON answer; `202` for
//!   notifications; `405` for `GET`/`DELETE`), the `Origin` guard, size and depth limits.
//! - [`Server`]: JSON-RPC dispatch of `initialize`, `ping`, `tools/list`, `tools/call` and your
//!   own methods, permission checks per tool, an audit hook ([`Context::record`]), and
//!   [`Server::route`] — whether a message is answered here or left to another server.
//! - [`Tool`], [`ToolDefinition`], [`ToolResult`], [`ToolError`].
//! - [`php_json`]: PHP's `json_encode()` byte for byte; [`php`]: how PHP sees decoded JSON.
//!
//! ```
//! use owlfold_laravel_mcp::{
//!     BoxFuture, Context, Incoming, Server, ServerInfo, Tool, ToolDefinition, ToolError,
//!     ToolResult, Transport,
//! };
//! use serde_json::{Map, Value, json};
//!
//! struct Caller;
//! impl Context for Caller {
//!     fn has_scope(&self, scope: &str) -> bool {
//!         scope == "read"
//!     }
//! }
//!
//! struct Hello;
//! impl Tool<Caller> for Hello {
//!     fn call<'a>(&'a self, _: &'a Caller, args: Map<String, Value>) -> BoxFuture<'a, Result<ToolResult, ToolError>> {
//!         Box::pin(async move {
//!             ToolError::reject_unknown(&args, &[])?;
//!             Ok(ToolResult::json(json!({"hello": "world"})))
//!         })
//!     }
//! }
//!
//! let server = Server::new(ServerInfo::new("demo", "Demo", "1.0.0"))
//!     .tool(ToolDefinition::from_json(&json!({
//!         "name": "hello", "title": "Say hello", "description": "Says hello.",
//!         "inputSchema": {"type": "object", "properties": {}}, "scope": "read",
//!     })).unwrap())
//!     .handler("hello", Hello);
//!
//! let transport = Transport::new("https://example.com", 64 * 1024);
//! let body = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"hello"}}"#;
//! let request = Incoming { method: "POST", origin: None, content_length: None, body };
//! let message = transport.read(&request).unwrap();
//! # let outcome = futures_lite(server.handle(&message, &Caller));
//! let reply = outcome.reply().unwrap(); // `.into_http()` for axum or Laravel Rust
//! assert_eq!(reply.status, 200);
//! # fn futures_lite<F: std::future::Future>(f: F) -> F::Output {
//! #     tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(f)
//! # }
//! ```

pub mod jsonrpc;
pub mod php;
pub mod php_json;
mod server;
mod tool;
mod transport;

pub use jsonrpc::Id;
pub use server::{
    Context, Event, Messages, Method, MethodOutcome, Outcome, PROTOCOL_VERSIONS, Route, Server,
    ServerInfo, Status,
};
pub use tool::{BoxFuture, Tool, ToolDefinition, ToolError, ToolResult};
pub use transport::{Incoming, Reply, Transport, url_host};
