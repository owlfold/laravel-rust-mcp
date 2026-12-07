# Changelog

## 0.1.0 — unreleased

First release.

- `Transport`: stateless Streamable HTTP — one JSON-RPC message per `POST`, `202` for notifications, `405` with `Allow: POST`, the `Origin` guard, body size and JSON depth limits, batch refusal.
- `Server`: `initialize` (protocol version negotiation), `ping`, `tools/list` (filtered by the caller's scopes), `tools/call` (scope check, unknown tools, argument checks), custom methods (`prompts/list`, …), notifications; the audit hook `Context::record`.
- `Server::route`: answer here or leave the request to another server, decided before anything runs — for serving next to a PHP MCP server tool by tool.
- `ToolDefinition::from_json` (e.g. from a PHP server's export), `ToolResult::json` / `error`, `ToolError::{Input, Internal, Defer}`, `ToolError::reject_unknown`.
- `php_json`: PHP's `json_encode()` byte for byte (`JSON_UNESCAPED_UNICODE`, `JSON_UNESCAPED_SLASHES`, `JSON_PRETTY_PRINT`, default flags, floats).
- `php`: PHP's view of decoded JSON (`is_array`, `array_is_list`, `?? null`) and Laravel's `Str::limit()`.
- Wire tests against 31 requests recorded from a PHP Laravel MCP server.
