# Changelog

## 0.7.0 — 2027-01-02

- The `laravel` feature uses Laravel Rust 0.7 (`laravel-rust = "0.7"`). Its `Router` is part of
  this crate's API with that feature, so this is a new minor version; the code did not change.
  None of the breaking changes of Laravel Rust 0.6 and 0.7 touch this crate. There is no release
  for Laravel Rust 0.6.
- Without the `laravel` feature nothing changes: the core, `axum` and `schemars` are the same as
  in 0.5.0 (and 0.2.0).
- Which version for which Laravel Rust: 0.7 → 0.7, 0.5 → 0.5, 0.4 → 0.4, 0.3 → 0.3, 0.2 → 0.2.

## 0.5.0 — 2026-12-24

- The `laravel` feature uses Laravel Rust 0.5 (`laravel-rust = "0.5"`). Its `Router` is part of
  `laravel::route()`, so this is a new minor version (0.x: the minor is the breaking number); the
  code did not change. None of Laravel Rust 0.5's breaking changes (`Option` from a queue
  dispatch, `retry_on_lost_connection` removed, `locale` in `config::app::App`) touch this crate.
  Without the `laravel` feature nothing changed: the core, the `axum` feature and the PHP mode are
  the same as in 0.4.0 (and 0.2.0).
- Which version for which Laravel Rust: 0.5 → 0.5, 0.4 → 0.4, 0.3 → 0.3, 0.2 → 0.2.

## 0.4.0 — 2026-12-17

- The `laravel` feature uses Laravel Rust 0.4 (`laravel-rust = "0.4"`). Its `Router` is part of
  `laravel::route()`, so this is a new minor version (0.x: the minor is the breaking number); the
  code did not change. None of Laravel Rust 0.4's breaking changes (validation rule arrays,
  `load_where`, the lowercase `Ulid`, `TypesenseEngine`) touch this crate. Without the `laravel`
  feature nothing changed: the core, the `axum` feature and the PHP mode are the same as in 0.3.0
  (and 0.2.0).
- Which version for which Laravel Rust: 0.4 → 0.4, 0.3 → 0.3, 0.2 → 0.2.

## 0.3.0 — 2026-12-13

- The `laravel` feature uses Laravel Rust 0.3 (`laravel-rust = "0.3"`). Its `Router` is part of
  `laravel::route()`, so this is a new minor version; the code did not change. Without the
  `laravel` feature nothing changed: the core, the `axum` feature and the PHP mode are the same
  as in 0.2.0.
- `serde` 1.0.230 in `Cargo.lock` (1.0.229 was yanked).

## 0.2.0 — 2026-12-08

A general-purpose MCP server library: a **standard mode** for new projects next to the
PHP-compatible mode of 0.1, which is unchanged (the PHP wire tests pass byte for byte, and the
DevSense Rust app builds and passes its tests against 0.2 without changes).

### Added

- **Standard mode** — `Server::builder(name, version)` → `ServerBuilder` → `Server`:
  - MCP `2026-07-28` (stateless: per-request `_meta` with `protocolVersion` and
    `clientCapabilities`, `server/discover`, `resultType`, `_meta.serverInfo`, `ttlMs` and
    `cacheScope` on cacheable results, `UnsupportedProtocolVersion` `-32022` with
    `data.supported`, unknown methods `404`) and the `initialize`-based `2025-11-25`,
    `2025-06-18`, `2025-03-26` on the same endpoint, without sessions.
  - Tools with `outputSchema`, annotations (`read_only()`, `destructive()`, `idempotent()`,
    `open_world()`), `_meta`; `ToolResult::structured` / `text` / `with_content`.
  - `TypedTool`: serde input and output; with the `schemars` feature,
    `ToolDefinition::typed::<I, O>()` generates both JSON Schemas (2020-12).
  - Resources (`Resource`, `StaticResource`), resource templates (`ResourceTemplate`, simple
    `{var}` matching), `resources/read` (not found: `-32602` for 2026-07-28, `-32002` before).
  - Prompts (`Prompt`, `TextPrompt`, `PromptHandler`) with required-argument checks.
  - `completion/complete` (`Completer`, at most 100 values).
  - Cursor pagination of every list method (opaque cursors, `page_size`, default 100).
  - Scopes on tools, resources, templates and prompts: hidden from lists without the scope;
    calls answer `403` with `WWW-Authenticate: Bearer error="insufficient_scope", scope="…"`.
  - Audit events (`Context::record`) for `resources/read` and `prompts/get` too.
- **`Endpoint`** — Streamable HTTP for the standard mode: `405` for anything but `POST`,
  `Origin` allow-list (`403`), body limit before parsing (`413`), `Content-Type` (`415`),
  `Accept` (`406`), sign-in before parsing (`401` with `resource_metadata`), JSON depth limit,
  batch refusal, `MCP-Protocol-Version` / `Mcp-Method` / `Mcp-Name` / `Mcp-Param-*`
  (`x-mcp-header`, Base64 sentinel) checks with `HeaderMismatch` `-32020`, `RateLimiter` hook
  (`429` + `Retry-After`), `cache-control: no-store`.
- **Auth** — `Authenticator` (`NoAuth`, `StaticTokens`, `FnAuthenticator`), `Principal`
  (subject, token id, agent name, scopes with a `parent` → `parent:child` hierarchy),
  `ProtectedResourceMetadata` (RFC 9728 document, well-known path and URL), `bearer_token`,
  `constant_time_eq`, `auth::www_authenticate` (escaped header parameters).
- `content::untrusted` and `content::UNTRUSTED_NOTE`: mark text other people wrote.
- Features `axum` (`axum::router`, `axum::serve`) and `laravel` (`laravel::route`,
  `laravel::metadata_route`), `schemars`.
- Examples `axum_minimal`, `with_oauth`, `laravel_rust`; spec-conformance tests
  (`tests/standard.rs`) and property tests (`tests/robustness.rs`: arbitrary messages, bytes
  and headers never panic).
- `#![forbid(unsafe_code)]`; CI runs fmt, clippy, tests, docs and packaging for the default
  and all features, and `cargo audit`.

### Changed

- `Reply::into_http` never panics: an invalid header is left out.
- `ToolDefinition` has two more fields, `output_schema` and `meta` (read by `from_json` from
  `outputSchema` and `_meta`; listed in the standard mode only).
- `Event` and `Outcome` are `#[non_exhaustive]`; `Outcome` has the new variants `Response`
  and `Forbidden` (standard mode).
- New dependencies: `serde`, `base64`; optional `schemars`, `axum`, `laravel-rust`.

## 0.1.0 — 2026-12-07

First release.

- `Transport`: stateless Streamable HTTP — one JSON-RPC message per `POST`, `202` for notifications, `405` with `Allow: POST`, the `Origin` guard, body size and JSON depth limits, batch refusal.
- `Server`: `initialize` (protocol version negotiation), `ping`, `tools/list` (filtered by the caller's scopes), `tools/call` (scope check, unknown tools, argument checks), custom methods (`prompts/list`, …), notifications; the audit hook `Context::record`.
- `Server::route`: answer here or leave the request to another server, decided before anything runs — for serving next to a PHP MCP server tool by tool.
- `ToolDefinition::from_json` (e.g. from a PHP server's export), `ToolResult::json` / `error`, `ToolError::{Input, Internal, Defer}`, `ToolError::reject_unknown`.
- `php_json`: PHP's `json_encode()` byte for byte (`JSON_UNESCAPED_UNICODE`, `JSON_UNESCAPED_SLASHES`, `JSON_PRETTY_PRINT`, default flags, floats).
- `php`: PHP's view of decoded JSON (`is_array`, `array_is_list`, `?? null`) and Laravel's `Str::limit()`.
- Wire tests against 31 requests recorded from a PHP Laravel MCP server.
