# owlfold-laravel-mcp

A **Model Context Protocol (MCP) server core** for **[Laravel Rust](https://laravel.com/rust/docs)**, axum or any Rust HTTP stack — with the **exact wire format of a PHP Laravel MCP server**, so a Rust service can answer next to the PHP one, tool by tool, and take it over without a single client noticing.

This is a community package. It is not part of Laravel and is not maintained by the Laravel team.

## Why

Moving a live Laravel application to Rust one route at a time works well behind nginx: Rust answers what it can, and answers `503` for the rest, which nginx hands to PHP. An MCP endpoint is one route, though, with dozens of tools behind it. This crate lets the Rust side:

- answer the protocol itself — `initialize`, `ping`, `tools/list`, notifications, errors — byte for byte as the PHP server does;
- run the tools already ported, and **leave every other call to PHP** ([`Server::route`](#serving-next-to-php)), decided from the message alone, before any sign-in, rate limit or query, so a deferred request is counted once, by the server that answers it;
- keep one source of truth for tool names, descriptions and JSON Schemas: load them from a JSON export of the PHP server ([`ToolDefinition::from_json`](#tools)).

It works just as well for a new MCP server written in Rust from the start.

## Installation

```toml
[dependencies]
owlfold-laravel-mcp = "0.1"
```

Dependencies: `serde_json` (with `preserve_order` — PHP arrays keep their key order, and so must the answers; this feature applies to your whole build) and `http`.

## Usage

```rust
use owlfold_laravel_mcp::{
    BoxFuture, Context, Incoming, Route, Server, ServerInfo, Tool, ToolDefinition, ToolError,
    ToolResult, Transport,
};
use serde_json::{Map, Value, json};

/// Who is calling — after your own sign-in (a bearer token, say).
struct Caller { scopes: Vec<String> }

impl Context for Caller {
    fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|s| s == scope)
    }
    // fn record(&self, event) — write your audit log here (initialize and every tools/call).
}

struct ListSkills;

impl Tool<Caller> for ListSkills {
    fn call<'a>(&'a self, _: &'a Caller, args: Map<String, Value>)
        -> BoxFuture<'a, Result<ToolResult, ToolError>> {
        Box::pin(async move {
            ToolError::reject_unknown(&args, &[])?;           // "Unknown argument(s): …"
            Ok(ToolResult::json(json!({"count": 0, "groups": {}})))
        })
    }
}

let mut info = ServerInfo::new("my-server", "My Server", "1.0.0");
info.website_url = Some("https://example.com".into());
info.instructions = Some("Call list_skills first.".into());

let server = Server::new(info)
    .tool(ToolDefinition::from_json(&json!({
        "name": "list_skills", "title": "List skills", "description": "…",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        "annotations": {"readOnlyHint": true}, "scope": "profile:read",
    })).unwrap())
    .handler("list_skills", ListSkills);

let transport = Transport::new("https://example.com", 8 * 1024 * 1024);
```

In a handler (Laravel Rust shown; axum is the same with its request type):

```rust
async fn mcp(request: Request) -> Response {
    let incoming = Incoming {
        method: request.method().as_str(),
        origin: request.header("origin"),
        content_length: request.header("content-length"),
        body: request.content().unwrap_or_default(),
    };
    let message = match transport.read(&incoming) {
        Ok(message) => message,
        Err(reply) => return reply.into_http().into_response(),
    };
    let caller = /* your sign-in */;
    match server.handle(&message, &caller).await.reply() {
        Some(reply) => reply.into_http().into_response(),
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(), // deferred
    }
}
```

`Reply::into_http()` is an `http::Response<String>`, which both axum and Laravel Rust accept as a response — so there is no framework feature to enable.

## Serving next to PHP

List every tool the PHP server has, and add a handler only for the ones ported to Rust:

```rust
match server.route(&message) {
    Route::Defer => return StatusCode::SERVICE_UNAVAILABLE.into_response(), // nginx → PHP
    Route::Serve => { /* sign in, rate limits, then server.handle(…) */ }
}
```

With nginx in front:

```nginx
location = /api/mcp {
    proxy_pass http://rust_app;
    proxy_intercept_errors on;
    error_page 502 503 504 = @php;   # a named location keeps the method and the request body
}
```

nginx buffers the request body before proxying (`proxy_request_buffering on`, the default), so the same `POST` body reaches PHP after Rust's `503`.

A tool can also defer at run time with `ToolError::Defer` — for a case it does not handle exactly as PHP — as long as it has not changed anything yet.

The transport is stateless (no `Mcp-Session-Id`, no server-sent events): any instance, Rust or PHP, can answer any request.

## What exactly is reproduced

The checks, their order and their texts are those of a PHP Laravel MCP server built on plain controllers (the [DevSense](https://devsense.work) portfolio server):

- **Transport**: `405` + `Allow: POST` for other methods; `403 Origin not allowed.` unless the `Origin` host is the app's; `413` above the size limit (by `Content-Length` and by the body); `400 Parse error.` (also beyond `json_decode`'s depth of 64); `400 Invalid Request.` for an empty or scalar body; `400 Batch requests are not supported.` for lists. These error bodies use Laravel's default JSON flags (`\/`, `é`).
- **JSON-RPC**: an id must be a string or an integer (`1.0` is not); `jsonrpc` must be `"2.0"`; a message without `method` is a client response (`202`); a notification gets `202`; `params` must be an object — or a list, as PHP's `is_array()` allows; `params: null` counts as missing.
- **tools/call**: `name` is required; `arguments` must be an object (`[]` passes, `{"0": …}` does not: it is a PHP list); the name is cut to 128 characters (`Str::limit($name, 128, '')`) before lookup; unknown tool → `-32602 Unknown tool: …`; missing permission → `-32602` (text configurable in `Messages`); bad input → result with `isError: true`; a failure → generic `isError` text.
- **Output**: PHP's `json_encode()` with `JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES` — U+2028/U+2029 escaped, `1.0` as `1`, `1e25` as `1.0e+25`; tool text pretty-printed with four spaces; `content`, `isError`, `structuredContent` in that order.

`tests/php_wire.rs` replays 31 requests recorded from the PHP server — `initialize` in three forms, `tools/list` for two tokens (54 KB), tool calls, every error above — and compares each answer **byte for byte**.

Not included: sign-in, rate limits and the audit log's storage — they belong to your application (see `Context`). Batches, sessions, server-sent events and resources/prompts helpers are not implemented; add your own methods with `Server::method`.

## License

MIT
