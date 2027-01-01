# owlfold-laravel-mcp

A **Model Context Protocol (MCP) server library** for Rust web applications — **axum**,
**[Laravel Rust](https://laravel.com/rust/docs)**, or anything that speaks the `http` crate.

- **Spec-current**: MCP `2026-07-28` (stateless, `server/discover`) and the
  `initialize`-based `2025-11-25` / `2025-06-18` / `2025-03-26` on one endpoint, no sessions —
  any instance answers any request.
- **Tools, resources, resource templates, prompts, completion, pagination**; typed tools whose
  JSON Schemas come from your Rust types (`schemars`).
- **Secure by default**: size and depth limits before parsing, `Origin` allow-list, sign-in
  before anything is parsed, OAuth 2.1 resource-server challenges, scopes per tool, rate-limit
  and audit hooks, no `unsafe`, no panics on malformed input.
- **PHP-compatible mode**: answer byte for byte as a PHP Laravel MCP server does, and take one
  over tool by tool ([below](#php-compatible-mode)).

This is a community package. It is not part of Laravel and is not maintained by the Laravel team.

## Install

```toml
[dependencies]
owlfold-laravel-mcp = { version = "0.7", features = ["axum", "schemars"] }
```

Features: `axum` (router helpers), `laravel` (Laravel Rust routes; implies `axum`), `schemars`
(JSON Schemas from types). The core needs only `serde_json`, `serde`, `http` and `base64`.

The `laravel` feature follows Laravel Rust's minor version: 0.7 of this crate is for Laravel Rust
0.7 (use 0.5 for Laravel Rust 0.5, 0.4 for 0.4; there is none for 0.6). Without that feature any version works.
The crate needs Rust 1.88; with the `laravel` feature, Rust 1.99, as Laravel Rust does.

## Quick start

```rust
use std::sync::Arc;
use owlfold_laravel_mcp::{Anonymous, Endpoint, NoAuth, Server, ToolDefinition, ToolError, TypedTool};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)] struct AddIn { a: i64, b: i64 }
#[derive(Serialize, JsonSchema)] struct AddOut { sum: i64 }
struct Add;

impl TypedTool<Anonymous> for Add {
    type Input = AddIn;
    type Output = AddOut;
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("add").description("Add two integers.").read_only().typed::<AddIn, AddOut>()
    }
    async fn call(&self, _: &Anonymous, i: AddIn) -> Result<AddOut, ToolError> {
        Ok(AddOut { sum: i.a.checked_add(i.b).ok_or_else(|| ToolError::input("Overflow."))? })
    }
}

#[tokio::main]
async fn main() {
    let server = Server::builder("calculator", "0.1.0").typed(Add).build();
    let app = owlfold_laravel_mcp::axum::router(Arc::new(Endpoint::new(server, NoAuth)), "/mcp");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
```

Then `claude mcp add --transport http calc http://127.0.0.1:3000/mcp`, or open it in the MCP
Inspector. Full examples: [`examples/axum_minimal.rs`](examples/axum_minimal.rs) (tool,
resource, prompt), [`examples/with_oauth.rs`](examples/with_oauth.rs) (bearer tokens, scopes,
rate limit, audit, untrusted content), [`examples/laravel_rust.rs`](examples/laravel_rust.rs).

## Building a server

```rust
let server = Server::<Caller>::builder("board", "1.0.0")
    .title("Team board")
    .instructions("Call team_brief first. ".to_owned() + owlfold_laravel_mcp::content::UNTRUSTED_NOTE)
    .typed(TeamBrief)                                   // a TypedTool
    .tool(ToolDefinition::new("post").scope("board:write").destructive(), Post) // a Tool
    .resource(Resource::new("board://rules", "rules").mime_type("text/markdown"),
              StaticResource::text("text/markdown", RULES))
    .resource_template(ResourceTemplate::new("board://post/{id}", "post").scope("board:read"), Posts)
    .prompt(Prompt::new("team_setup").argument("project", "Project name", true),
            TextPrompt(SETUP_TEXT.into()))
    .completer(ProjectNames)
    .page_size(50)
    .build();
```

- **`Tool<C>`** is the untyped trait (`Map<String, Value>` in, `ToolResult` out);
  **`TypedTool<C>`** deserializes the arguments into your struct (a mismatch is a tool error the
  model can fix) and serializes the output into `structuredContent` plus its JSON text. Use
  `#[serde(deny_unknown_fields)]` to refuse unknown arguments.
- **Errors**: `ToolError::Input(text)` → a result with `isError: true` the model can act on;
  `ToolError::Internal(e)` (any `std::error::Error` via `?`) → a generic text, the details are
  never sent; `ToolError::Defer` → another server answers (see the PHP mode).
- **`Context`** is your caller type: `has_scope()` and `record()` (the audit hook, called for
  `initialize`, `tools/call`, `prompts/get`, `resources/read` — including scope refusals). The
  ready-made `Principal` has a subject, a token id, an agent name and scopes, with a hierarchy
  (`board` grants `board:read`).
- **Lists** are paginated (opaque cursors), filtered by scope, and carry caching hints
  (`ServerBuilder::cache`; default `ttlMs: 0`, `private`).

## Serving it

`Endpoint::new(server, authenticator)` is the HTTP side; mount it with
`owlfold_laravel_mcp::axum::router(endpoint, "/mcp")`, with
`owlfold_laravel_mcp::laravel::route(router, "/mcp", endpoint)` in Laravel Rust's API routes,
or call `endpoint.handle(HttpRequest { method, headers, body })` from any framework and return
`reply.into_http()`.

```rust
let endpoint = Endpoint::new(server, auth)
    .oauth(ProtectedResourceMetadata::new("https://example.com/mcp")
        .authorization_server("https://auth.example.com")
        .scopes(["board:read"]))
    .allow_origin("https://app.example.com")   // only if a browser client calls it
    .rate_limiter(PerToken::default())
    .max_body_bytes(512 * 1024);
```

**Authenticators**: `NoAuth` (local tools), `StaticTokens` (a fixed set, compared in constant
time), `FnAuthenticator::new(|bearer, headers| async { … })` (look the token's hash up in your
database, introspect it, or verify a JWT — checking that `aud` is exactly your resource URL), or
your own `impl Authenticator`.

## Protocol support

| | |
|---|---|
| Revisions | `2026-07-28` (stateless), `2025-11-25`, `2025-06-18`, `2025-03-26` (`initialize`, no session) |
| Lifecycle | `server/discover`, `initialize`, `ping`, notifications (`202`) |
| Tools | `tools/list` (paged), `tools/call`; `inputSchema`, `outputSchema`, `structuredContent`, annotations, `_meta`; `x-mcp-header` validation |
| Resources | `resources/list`, `resources/templates/list`, `resources/read` (text and blob) |
| Prompts | `prompts/list`, `prompts/get` |
| Utilities | `completion/complete`, cursor pagination, caching hints (`ttlMs`, `cacheScope`) |
| Transport | Streamable HTTP, JSON responses; `405` for `GET`/`DELETE`; `Mcp-Session-Id` ignored, never minted |
| Errors | JSON-RPC codes, `HeaderMismatch` `-32020`, `UnsupportedProtocolVersion` `-32022` (`400`), unknown method `404` (2026-07-28) |
| Auth | OAuth 2.1 resource server: `401` + `resource_metadata`, `403 insufficient_scope`, RFC 9728 metadata |

Not implemented (yet): SSE response streams (so no `notifications/progress` or
`notifications/message`; every answer is one JSON object, which the specification allows),
`subscriptions/listen` and `list_changed` notifications (lists advertise `listChanged: false`
and use caching hints instead), multi round-trip requests (`input_required`: elicitation,
sampling), the tasks extension, logging (deprecated in 2026-07-28), JSON Schema validation of
untyped tools' arguments (typed tools are validated by serde). Cancellation works by the
transport: when a client drops the connection, axum drops the call's future.

## Security

- **Limits before parsing.** `Content-Length` and the body are checked against
  `max_body_bytes` (default 1 MiB) before any parsing; the axum helper reads at most that much.
  JSON nesting is capped (default 64; `serde_json`'s own recursion limit of 128 guards the
  parser's stack). One message per request: batches are refused.
- **DNS rebinding.** A request with an `Origin` header passes only if that origin is on the
  allow-list (`Endpoint::allow_origin`; none by default). Bind local servers to `127.0.0.1`.
- **Sign-in first.** The `Authenticator` runs on every request before the body is parsed, so an
  unauthenticated caller never reaches the parser or a tool. Tokens are read from the
  `Authorization` header only (never the query string); `Debug` of the auth types never prints
  a token. Use `constant_time_eq`, or better, look tokens up by hash.
- **Scopes per tool, resource, template and prompt.** Hidden from lists without the scope;
  calls refused with `403 insufficient_scope` naming the scope, so clients can step up.
- **No secrets in answers.** `ToolError::Internal` and resource/prompt failures are answered
  with a generic text; caller-supplied names are cut to 128 characters when echoed in errors;
  answers carry `cache-control: no-store`.
- **Header/body consistency.** Stateless-era requests must carry `MCP-Protocol-Version`,
  `Mcp-Method`, `Mcp-Name` and annotated `Mcp-Param-*` headers that match the body — so a
  gateway routing or rate-limiting by header sees what the server executes.
- **Untrusted content.** Wrap text other people wrote with `content::untrusted("member_content",
  …)` and put `content::UNTRUSTED_NOTE` in the instructions. This is a convention, not a
  sandbox: keep tools that act behind write scopes.
- **Rate limits and audit**: `RateLimiter` runs after sign-in, before dispatch (`429` +
  `Retry-After`); `Context::record` sees every tool call, prompt and resource read, and every scope refusal.
- **Robustness**: `#![forbid(unsafe_code)]`; property tests feed arbitrary messages, bytes and
  headers through both modes and the endpoint; `cargo audit` runs in CI.

What stays yours: TLS, CORS for browser clients (a `tower-http` layer), token issuance, the
audit log's storage, rate-limit counters shared across instances.

## PHP-compatible mode

`Server::new(info)` with a `Transport` is the 0.1 API, unchanged: every answer **byte for byte**
as a PHP Laravel MCP server built on plain controllers gives it, so a Rust service can answer
next to the PHP one and take it over tool by tool. List every tool PHP has
(`ToolDefinition::from_json` of a PHP export), add handlers for the ones ported, and let
`Server::route` send the rest back (`503`, which nginx hands to PHP):

```rust
match server.route(&message) {
    Route::Defer => return StatusCode::SERVICE_UNAVAILABLE.into_response(), // nginx → PHP
    Route::Serve => { /* sign in, rate limits, then server.handle(&message, &caller) */ }
}
```

```nginx
location = /api/mcp {
    proxy_pass http://rust_app;
    proxy_intercept_errors on;
    error_page 502 503 504 = @php;   # a named location keeps the method and the request body
}
```

What is reproduced: the transport checks and their texts (`405`, `403 Origin not allowed.`,
`413`, `400 Parse error.` beyond PHP's depth of 64, batch refusal), JSON-RPC checks as PHP sees
decoded JSON (`php`), the tool name cut by `Str::limit()`, error texts (`Messages`), and PHP's
`json_encode()` output (`php_json`: `\/`, U+2028, `1.0` as `1`, four-space pretty print).
`tests/php_wire.rs` replays 31 requests recorded from the PHP server and compares every answer
byte for byte.

## License

MIT
