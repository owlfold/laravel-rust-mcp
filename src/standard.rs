//! The standard mode's dispatcher: the MCP specification, for both eras on one endpoint.
//!
//! - A request whose `params._meta` carries `io.modelcontextprotocol/protocolVersion` is served
//!   statelessly by that version: a `2026-07-28` request must also carry
//!   `io.modelcontextprotocol/clientCapabilities`, and its result gets `resultType`, the
//!   server's identity in `_meta` and, on cacheable methods, `ttlMs` and `cacheScope`.
//! - Any other request is an `initialize`-era request (`2025-11-25` and before), answered
//!   without a session: any instance can answer any request.

use std::collections::BTreeMap;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::jsonrpc::{self, Id, code};
use crate::primitives::PromptHandler;
use crate::server::{
    CacheScope, Context, Event, MethodOutcome, Outcome, Server, Status, is_stateless_version,
    params,
};
use crate::tool::{ToolError, ToolResult};

/// `_meta` key of the request's protocol version.
pub const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
/// `_meta` key of the client's capabilities.
pub const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
/// `_meta` key of the client's identity.
pub const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
/// `_meta` key of the server's identity in results.
pub const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// The methods the standard mode answers itself.
const BUILTIN: [&str; 11] = [
    "initialize",
    "server/discover",
    "ping",
    "tools/list",
    "tools/call",
    "resources/list",
    "resources/templates/list",
    "resources/read",
    "prompts/list",
    "prompts/get",
    "completion/complete",
];

/// Results that carry caching hints (`CacheableResult`).
const CACHEABLE: [&str; 6] = [
    "server/discover",
    "tools/list",
    "prompts/list",
    "resources/list",
    "resources/templates/list",
    "resources/read",
];

/// Names echoed in error texts are cut to this many characters.
const ECHO_LIMIT: usize = 128;
/// At most this many completion values are sent.
const MAX_COMPLETIONS: usize = 100;

pub(crate) fn is_builtin(method: &str) -> bool {
    BUILTIN.contains(&method)
}

/// A JSON-RPC error with the HTTP status it is sent with.
struct RpcError {
    status: u16,
    code: i64,
    message: String,
    data: Option<Value>,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            status: 200,
            code,
            message: message.into(),
            data: None,
        }
    }

    fn params(message: impl Into<String>) -> Self {
        Self::new(code::INVALID_PARAMS, message)
    }

    fn internal() -> Self {
        Self::new(code::INTERNAL_ERROR, "Internal error.")
    }
}

/// What a built-in method gives back.
enum Answer {
    Result(Value),
    Error(RpcError),
    Forbidden(String, String),
    Defer,
}

impl From<RpcError> for Answer {
    fn from(error: RpcError) -> Self {
        Self::Error(error)
    }
}

/// The request's era.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Era {
    /// `2026-07-28` and later: per-request `_meta`.
    Stateless,
    /// `initialize`-based revisions.
    Handshake,
}

fn error_message(id: Option<&Id>, error: &RpcError) -> Value {
    let mut message = jsonrpc::error(id, error.code, &error.message);
    if let (Some(data), Some(Value::Object(err))) = (&error.data, message.get_mut("error")) {
        err.insert("data".into(), data.clone());
    }
    message
}

fn reject(id: Option<&Id>, status: u16, code: i64, text: &str) -> Outcome {
    Outcome::Response {
        status,
        message: jsonrpc::error(id, code, text),
    }
}

/// The first `limit` characters of a caller-supplied name, for an error text.
fn echo(name: &str) -> String {
    name.chars().take(ECHO_LIMIT).collect()
}

/// Encode a list offset as an opaque cursor.
fn cursor(offset: usize) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("o:{offset}"))
}

/// The offset of a cursor, or `None` for a cursor this server did not make.
fn offset(cursor: &str) -> Option<usize> {
    if cursor.len() > 64 {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor)
        .ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    text.strip_prefix("o:")?.parse().ok()
}

impl<C: Context> Server<C> {
    pub(crate) async fn handle_standard(
        &self,
        message: &Map<String, Value>,
        context: &C,
    ) -> Outcome {
        let id = match message.get("id") {
            None => None,
            Some(value) => match Id::from_value(value) {
                Some(id) => Some(id),
                None => {
                    return reject(
                        None,
                        400,
                        code::INVALID_REQUEST,
                        "Invalid Request: id must be a string or an integer.",
                    );
                }
            },
        };
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return reject(
                id.as_ref(),
                400,
                code::INVALID_REQUEST,
                "Invalid Request: jsonrpc must be \"2.0\".",
            );
        }
        let Some(method) = message.get("method") else {
            // A response from the client: this server sends no requests, so there is nothing
            // to match it with.
            return if id.is_some()
                && (message.contains_key("result") || message.contains_key("error"))
            {
                Outcome::Accepted
            } else {
                reject(
                    id.as_ref(),
                    400,
                    code::INVALID_REQUEST,
                    "Invalid Request: method is required.",
                )
            };
        };
        let Value::String(method) = method else {
            return reject(
                id.as_ref(),
                400,
                code::INVALID_REQUEST,
                "Invalid Request: method must be a string.",
            );
        };
        let params = params(message);
        if !params.is_object() {
            return reject(
                id.as_ref(),
                400,
                code::INVALID_PARAMS,
                "Invalid params: params must be an object.",
            );
        }
        let Some(id) = id else {
            // A notification (notifications/initialized, notifications/cancelled, …).
            return Outcome::Accepted;
        };

        let era = match self.era(params) {
            Ok(era) => era,
            Err(error) => {
                return Outcome::Response {
                    status: error.status,
                    message: error_message(Some(&id), &error),
                };
            }
        };

        let answer = match self.methods.get(method.as_str()) {
            Some(custom) => match custom.call(context, params).await {
                MethodOutcome::Result(result) => Answer::Result(result),
                MethodOutcome::Error(code, text) => Answer::Error(RpcError::new(code, text)),
                MethodOutcome::Defer => Answer::Defer,
            },
            None => self.builtin(method, params, context, era).await,
        };

        match answer {
            Answer::Result(result) => {
                let result = self.decorate(method, result, era);
                Outcome::Response {
                    status: 200,
                    message: jsonrpc::result(&id, result),
                }
            }
            Answer::Error(error) => Outcome::Response {
                status: error.status,
                message: error_message(Some(&id), &error),
            },
            Answer::Forbidden(scope, text) => Outcome::Forbidden {
                message: jsonrpc::error(Some(&id), code::INVALID_PARAMS, &text),
                scopes: vec![scope],
            },
            Answer::Defer => Outcome::Defer,
        }
    }

    /// The request's era from `_meta`, or the error that refuses it (`400`).
    fn era(&self, params: &Value) -> Result<Era, RpcError> {
        let meta = params.get("_meta").and_then(Value::as_object);
        let Some(version) = meta.and_then(|m| m.get(META_PROTOCOL_VERSION)) else {
            return Ok(Era::Handshake);
        };
        let Value::String(version) = version else {
            return Err(RpcError {
                status: 400,
                ..RpcError::params(format!(
                    "Invalid params: {META_PROTOCOL_VERSION} must be a string."
                ))
            });
        };
        if !self.info.protocol_versions.contains(version) {
            return Err(RpcError {
                status: 400,
                code: crate::jsonrpc::code::UNSUPPORTED_PROTOCOL_VERSION,
                message: "Unsupported protocol version".into(),
                data: Some(json!({
                    "supported": self.info.protocol_versions,
                    "requested": echo(version),
                })),
            });
        }
        if !is_stateless_version(version) {
            return Ok(Era::Handshake);
        }
        if !meta
            .and_then(|m| m.get(META_CLIENT_CAPABILITIES))
            .is_some_and(Value::is_object)
        {
            return Err(RpcError {
                status: 400,
                ..RpcError::params(format!(
                    "Invalid params: _meta must hold {META_CLIENT_CAPABILITIES}."
                ))
            });
        }
        Ok(Era::Stateless)
    }

    async fn builtin(&self, method: &str, params: &Value, context: &C, era: Era) -> Answer {
        match method {
            "initialize" => self.initialize_standard(params, context).await,
            "server/discover" => Answer::Result(self.discover()),
            "ping" => Answer::Result(json!({})),
            "tools/list" => self.list(params, "tools", |s| {
                s.tools
                    .iter()
                    .filter(|t| visible(context, t.scope.as_deref()))
                    .map(crate::ToolDefinition::standard_listing)
                    .collect()
            }),
            "tools/call" => self.call_tool_standard(params, context).await,
            "resources/list" => self.list(params, "resources", |s| {
                s.resources
                    .iter()
                    .filter(|(r, _)| visible(context, r.scope.as_deref()))
                    .map(|(r, _)| r.listing())
                    .collect()
            }),
            "resources/templates/list" => self.list(params, "resourceTemplates", |s| {
                s.templates
                    .iter()
                    .filter(|(t, _)| visible(context, t.scope.as_deref()))
                    .map(|(t, _)| t.listing())
                    .collect()
            }),
            "resources/read" => self.read_resource(params, context, era).await,
            "prompts/list" => self.list(params, "prompts", |s| {
                s.prompts
                    .iter()
                    .filter(|(p, _)| visible(context, p.scope.as_deref()))
                    .map(|(p, _)| p.listing())
                    .collect()
            }),
            "prompts/get" => self.get_prompt(params, context).await,
            "completion/complete" if self.completer.is_some() => {
                self.complete(params, context).await
            }
            _ if self.defer_unknown_methods => Answer::Defer,
            _ => Answer::Error(RpcError {
                // Streamable HTTP, 2026-07-28: an unknown method is a 404.
                status: if era == Era::Stateless { 404 } else { 200 },
                ..RpcError::new(code::METHOD_NOT_FOUND, "Method not found")
            }),
        }
    }

    /// `resultType`, `_meta.serverInfo` and the caching hints of a stateless-era result.
    fn decorate(&self, method: &str, result: Value, era: Era) -> Value {
        let discover = method == "server/discover";
        if era != Era::Stateless && !discover {
            return result;
        }
        let Value::Object(mut map) = result else {
            return result;
        };
        map.insert("resultType".into(), "complete".into());
        let meta = map
            .entry("_meta")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(meta) = meta {
            meta.entry(META_SERVER_INFO)
                .or_insert_with(|| self.server_info());
        }
        if CACHEABLE.contains(&method) {
            map.insert("ttlMs".into(), self.cache.ttl_ms.into());
            map.insert(
                "cacheScope".into(),
                match self.cache.scope {
                    CacheScope::Public => "public",
                    CacheScope::Private => "private",
                }
                .into(),
            );
        }
        Value::Object(map)
    }

    fn server_info(&self) -> Value {
        let mut info = Map::new();
        info.insert("name".into(), self.info.name.clone().into());
        if !self.info.title.is_empty() {
            info.insert("title".into(), self.info.title.clone().into());
        }
        info.insert("version".into(), self.info.version.clone().into());
        if let Some(url) = &self.info.website_url {
            info.insert("websiteUrl".into(), url.clone().into());
        }
        Value::Object(info)
    }

    fn discover(&self) -> Value {
        let mut result = Map::new();
        result.insert(
            "supportedVersions".into(),
            self.info.protocol_versions.clone().into(),
        );
        result.insert("capabilities".into(), self.info.capabilities.clone());
        if let Some(instructions) = &self.info.instructions {
            result.insert("instructions".into(), instructions.clone().into());
        }
        Value::Object(result)
    }

    async fn initialize_standard(&self, params: &Value, context: &C) -> Answer {
        let handshake: Vec<&String> = self
            .info
            .protocol_versions
            .iter()
            .filter(|v| !is_stateless_version(v))
            .collect();
        let Some(newest) = handshake.first() else {
            return Answer::Error(RpcError {
                data: Some(json!({"supported": self.info.protocol_versions})),
                ..RpcError::params(format!(
                    "This server does not use initialize; supported protocol versions: {}.",
                    self.info.protocol_versions.join(", ")
                ))
            });
        };
        let version = match params.get("protocolVersion") {
            Some(Value::String(requested)) if handshake.contains(&requested) => requested.clone(),
            _ => (*newest).clone(),
        };
        context
            .record(Event {
                method: "initialize",
                tool: None,
                status: Status::Ok,
            })
            .await;
        let mut result = Map::new();
        result.insert("protocolVersion".into(), version.into());
        result.insert("capabilities".into(), self.info.capabilities.clone());
        result.insert("serverInfo".into(), self.server_info());
        if let Some(instructions) = &self.info.instructions {
            result.insert("instructions".into(), instructions.clone().into());
        }
        Answer::Result(Value::Object(result))
    }

    /// One page of a list method.
    fn list(&self, params: &Value, key: &str, items: impl FnOnce(&Self) -> Vec<Value>) -> Answer {
        let start = match params.get("cursor") {
            None | Some(Value::Null) => 0,
            Some(Value::String(c)) => match offset(c) {
                Some(start) => start,
                None => return RpcError::params("Invalid params: invalid cursor.").into(),
            },
            Some(_) => return RpcError::params("Invalid params: cursor must be a string.").into(),
        };
        let mut items = items(self);
        if start > items.len() {
            return RpcError::params("Invalid params: invalid cursor.").into();
        }
        let mut result = Map::new();
        if self.page_size == 0 {
            result.insert(key.into(), items.into());
            return Answer::Result(Value::Object(result));
        }
        let end = start.saturating_add(self.page_size).min(items.len());
        let more = end < items.len();
        let page: Vec<Value> = items.drain(start..end).collect();
        result.insert(key.into(), page.into());
        if more {
            result.insert("nextCursor".into(), cursor(end).into());
        }
        Answer::Result(Value::Object(result))
    }

    async fn call_tool_standard(&self, params: &Value, context: &C) -> Answer {
        let name = match params.get("name") {
            Some(Value::String(name)) if !name.is_empty() => name.as_str(),
            _ => return RpcError::params("Invalid params: name is required.").into(),
        };
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(arguments)) => arguments.clone(),
            Some(_) => {
                return RpcError::params("Invalid params: arguments must be an object.").into();
            }
        };
        let Some(definition) = self.tools.iter().find(|t| t.name == name) else {
            record(context, "tools/call", name, Status::Error).await;
            return RpcError::params(format!("Unknown tool: {}", echo(name))).into();
        };
        if let Some(scope) = definition.scope.as_deref()
            && !context.has_scope(scope)
        {
            record(context, "tools/call", name, Status::Denied).await;
            return Answer::Forbidden(
                scope.to_owned(),
                format!("Insufficient scope: {name} requires \"{scope}\"."),
            );
        }
        let Some(handler) = self.handlers.get(name) else {
            return Answer::Defer;
        };
        let result = match handler.call(context, arguments).await {
            Ok(result) => result,
            Err(ToolError::Input(text)) => ToolResult::error(text),
            Err(ToolError::Internal(_)) => {
                record(context, "tools/call", name, Status::Error).await;
                let result = ToolResult::error(self.messages.internal_error.clone());
                return Answer::Result(result.to_value());
            }
            Err(ToolError::Defer) => return Answer::Defer,
        };
        let status = if result.is_error {
            Status::Error
        } else {
            Status::Ok
        };
        record(context, "tools/call", name, status).await;
        Answer::Result(result.to_value())
    }

    async fn read_resource(&self, params: &Value, context: &C, era: Era) -> Answer {
        let Some(Value::String(uri)) = params.get("uri") else {
            return RpcError::params("Invalid params: uri is required.").into();
        };
        let fixed = self
            .resources
            .iter()
            .find(|(r, _)| r.uri == *uri)
            .map(|(r, h)| (r.scope.as_deref(), h, BTreeMap::new()));
        let found = fixed.or_else(|| {
            self.templates
                .iter()
                .find_map(|(t, h)| t.matches(uri).map(|vars| (t.scope.as_deref(), h, vars)))
        });
        let not_found = || -> Answer {
            // 2026-07-28 uses Invalid params; the revisions before it used -32002.
            let code = if era == Era::Stateless {
                code::INVALID_PARAMS
            } else {
                code::RESOURCE_NOT_FOUND
            };
            Answer::Error(RpcError {
                data: Some(json!({"uri": echo(uri)})),
                ..RpcError::new(code, "Resource not found")
            })
        };
        let Some((scope, handler, vars)) = found else {
            return not_found();
        };
        if let Some(scope) = scope
            && !context.has_scope(scope)
        {
            record(context, "resources/read", uri, Status::Denied).await;
            return Answer::Forbidden(
                scope.to_owned(),
                format!("Insufficient scope: this resource requires \"{scope}\"."),
            );
        }
        match handler.read(context, uri, &vars).await {
            Ok(Some(contents)) => {
                record(context, "resources/read", uri, Status::Ok).await;
                let contents: Vec<Value> = contents.into_iter().map(|c| c.0).collect();
                Answer::Result(json!({ "contents": contents }))
            }
            Ok(None) => {
                record(context, "resources/read", uri, Status::Error).await;
                not_found()
            }
            Err(error) => self.failed(context, "resources/read", uri, error).await,
        }
    }

    async fn get_prompt(&self, params: &Value, context: &C) -> Answer {
        let Some(Value::String(name)) = params.get("name") else {
            return RpcError::params("Invalid params: name is required.").into();
        };
        let Some((prompt, handler)) = self.prompts.iter().find(|(p, _)| p.name == *name) else {
            return RpcError::params(format!("Unknown prompt: {}", echo(name))).into();
        };
        if let Some(scope) = prompt.scope.as_deref()
            && !context.has_scope(scope)
        {
            record(context, "prompts/get", name, Status::Denied).await;
            return Answer::Forbidden(
                scope.to_owned(),
                format!("Insufficient scope: {name} requires \"{scope}\"."),
            );
        }
        let mut arguments = BTreeMap::new();
        match params.get("arguments") {
            None | Some(Value::Null) => {}
            Some(Value::Object(given)) => {
                for (key, value) in given {
                    if !prompt.arguments.iter().any(|a| a.name == *key) {
                        return RpcError::params(format!("Unknown argument: {}", echo(key))).into();
                    }
                    let Value::String(value) = value else {
                        return RpcError::params("Invalid params: prompt arguments are strings.")
                            .into();
                    };
                    arguments.insert(key.clone(), value.clone());
                }
            }
            Some(_) => {
                return RpcError::params("Invalid params: arguments must be an object.").into();
            }
        }
        if let Some(missing) = prompt
            .arguments
            .iter()
            .find(|a| a.required && !arguments.contains_key(&a.name))
        {
            return RpcError::params(format!("Missing required argument: {}", missing.name)).into();
        }
        let handler: &dyn PromptHandler<C> = handler.as_ref();
        match handler.get(context, &arguments).await {
            Ok(result) => {
                record(context, "prompts/get", name, Status::Ok).await;
                Answer::Result(result.to_value())
            }
            Err(error) => self.failed(context, "prompts/get", name, error).await,
        }
    }

    async fn failed(&self, context: &C, method: &str, name: &str, error: ToolError) -> Answer {
        record(context, method, name, Status::Error).await;
        match error {
            ToolError::Input(text) => RpcError::params(text).into(),
            ToolError::Internal(_) => RpcError::internal().into(),
            ToolError::Defer => Answer::Defer,
        }
    }

    async fn complete(&self, params: &Value, context: &C) -> Answer {
        let Some(completer) = &self.completer else {
            return RpcError::new(code::METHOD_NOT_FOUND, "Method not found").into();
        };
        let reference = params.get("ref").unwrap_or(&Value::Null);
        let known = match reference.get("type").and_then(Value::as_str) {
            Some("ref/prompt") => {
                reference
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| {
                        self.prompts
                            .iter()
                            .any(|(p, _)| p.name == name && visible(context, p.scope.as_deref()))
                    })
            }
            Some("ref/resource") => {
                reference
                    .get("uri")
                    .and_then(Value::as_str)
                    .is_some_and(|uri| {
                        self.templates.iter().any(|(t, _)| {
                            t.uri_template == uri && visible(context, t.scope.as_deref())
                        }) || self
                            .resources
                            .iter()
                            .any(|(r, _)| r.uri == uri && visible(context, r.scope.as_deref()))
                    })
            }
            _ => false,
        };
        if !known {
            return RpcError::params("Invalid params: unknown ref.").into();
        }
        let argument = params.get("argument").unwrap_or(&Value::Null);
        let (Some(name), Some(value)) = (
            argument.get("name").and_then(Value::as_str),
            argument.get("value").and_then(Value::as_str),
        ) else {
            return RpcError::params(
                "Invalid params: argument.name and argument.value are required.",
            )
            .into();
        };
        let mut values = completer.complete(context, reference, name, value).await;
        let total = values.len();
        values.truncate(MAX_COMPLETIONS);
        Answer::Result(json!({
            "completion": {
                "values": values,
                "total": total,
                "hasMore": total > MAX_COMPLETIONS,
            }
        }))
    }
}

fn visible<C: Context>(context: &C, scope: Option<&str>) -> bool {
    scope.is_none_or(|s| context.has_scope(s))
}

async fn record<C: Context>(context: &C, method: &str, name: &str, status: Status) {
    context
        .record(Event {
            method,
            tool: Some(name),
            status,
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_round_trip_and_reject_foreign_ones() {
        assert_eq!(offset(&cursor(0)), Some(0));
        assert_eq!(offset(&cursor(12345)), Some(12345));
        assert_eq!(offset("abc"), None);
        assert_eq!(offset(""), None);
        assert_eq!(offset(&"A".repeat(100)), None);
    }
}
