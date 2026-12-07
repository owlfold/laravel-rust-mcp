//! The JSON-RPC dispatcher of an MCP server: `initialize`, `ping`, `tools/list`, `tools/call`,
//! your own methods (such as `prompts/list`), notifications.
//!
//! The order of the checks and every error text are those of a PHP Laravel MCP server, so a
//! Rust server built with this module can take over from a PHP one — or answer next to it, one
//! tool at a time: [`Server::route`] says, before anything runs, whether this server answers a
//! message or leaves it to the other one.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::jsonrpc::{self, Id, code};
use crate::php;
use crate::tool::{BoxFuture, Tool, ToolDefinition, ToolError, ToolResult};
use crate::transport::Reply;

/// Protocol versions a server speaks, newest first. An unknown requested version gets the
/// newest.
pub const PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

/// Who is calling: what the caller may do, and where its calls are recorded.
pub trait Context: Send + Sync {
    /// Whether the caller holds a permission (a token scope, say).
    fn has_scope(&self, scope: &str) -> bool;

    /// Record a call (an audit log). Called for `initialize` and every `tools/call` that got an
    /// answer here, never for a deferred one. A failure to record must not fail the call.
    fn record<'a>(&'a self, event: Event<'a>) -> BoxFuture<'a, ()> {
        let _ = event;
        Box::pin(async {})
    }
}

/// A call to [`Context::record`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event<'a> {
    /// `initialize` or `tools/call`.
    pub method: &'a str,
    /// The tool's name for `tools/call` (as limited by [`Messages::max_tool_name`]).
    pub tool: Option<&'a str>,
    /// How it went.
    pub status: Status,
}

/// The outcome of a recorded call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Done.
    Ok,
    /// Failed: unknown tool, bad input, an error result, an internal error.
    Error,
    /// The caller lacks the tool's permission.
    Denied,
}

impl Status {
    /// `ok`, `error` or `denied`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Denied => "denied",
        }
    }
}

/// `serverInfo` and the rest of the `initialize` answer.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerInfo {
    /// `serverInfo.name`.
    pub name: String,
    /// `serverInfo.title`.
    pub title: String,
    /// `serverInfo.version`.
    pub version: String,
    /// `serverInfo.websiteUrl`, if any.
    pub website_url: Option<String>,
    /// `instructions`, if any.
    pub instructions: Option<String>,
    /// `capabilities`, as sent.
    pub capabilities: Value,
    /// Supported protocol versions, newest first.
    pub protocol_versions: Vec<String>,
}

impl ServerInfo {
    /// A server with tools only (`{"tools": {"listChanged": false}}`) and the
    /// [`PROTOCOL_VERSIONS`].
    pub fn new(
        name: impl Into<String>,
        title: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            title: title.into(),
            version: version.into(),
            website_url: None,
            instructions: None,
            capabilities: json!({"tools": {"listChanged": false}}),
            protocol_versions: PROTOCOL_VERSIONS.iter().map(|v| (*v).to_owned()).collect(),
        }
    }
}

/// The server's error texts. The defaults are those of the PHP server this crate was built
/// against; change them to match yours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Messages {
    /// A tool name longer than this is cut (Laravel's `Str::limit($name, $max, '')`) before it is
    /// looked up, recorded and echoed.
    pub max_tool_name: usize,
    /// The answer of a tool that failed ([`ToolError::Internal`]).
    pub internal_error: String,
    /// `{scope}` and `{tool}` are replaced.
    pub denied: String,
}

impl Default for Messages {
    fn default() -> Self {
        Self {
            max_tool_name: 128,
            internal_error: "Internal error while running the tool. Please try again later."
                .to_owned(),
            denied: "This token lacks the \"{scope}\" permission required by {tool}.".to_owned(),
        }
    }
}

/// What a custom method answers.
#[derive(Debug, Clone, PartialEq)]
pub enum MethodOutcome {
    /// `result`.
    Result(Value),
    /// `error` with a code and a message.
    Error(i64, String),
    /// Leave the request to another server.
    Defer,
}

/// A JSON-RPC method of your own, such as `prompts/list`.
pub trait Method<C>: Send + Sync {
    /// Whether this server answers the call ([`Server::route`]); `true` unless overridden.
    fn serves(&self, params: &Value) -> bool {
        let _ = params;
        true
    }

    /// Answer the call. `params` is the request's `params` (an object or a list, as PHP sees
    /// it; an empty object when it was missing or `null`).
    fn call<'a>(&'a self, context: &'a C, params: &'a Value) -> BoxFuture<'a, MethodOutcome>;
}

/// Where a message is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Here.
    Serve,
    /// By another server: a tool listed but not implemented here, a method that defers.
    Defer,
}

/// What [`Server::handle`] gives back.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// `200` with this JSON-RPC message.
    Message(Value),
    /// `202` without a body (a notification, or a response from the client).
    Accepted,
    /// Another server must answer the request.
    Defer,
}

impl Outcome {
    /// The HTTP answer; `None` for [`Outcome::Defer`].
    pub fn reply(&self) -> Option<Reply> {
        match self {
            Self::Message(message) => Some(Reply::message(message)),
            Self::Accepted => Some(Reply::accepted()),
            Self::Defer => None,
        }
    }
}

/// An MCP server: its info, the tools it lists, the tools it runs, its own methods.
pub struct Server<C> {
    info: ServerInfo,
    messages: Messages,
    tools: Vec<ToolDefinition>,
    handlers: HashMap<String, Arc<dyn Tool<C>>>,
    methods: HashMap<String, Arc<dyn Method<C>>>,
    defer_unknown_methods: bool,
}

impl<C: Context> Server<C> {
    /// A server without tools.
    pub fn new(info: ServerInfo) -> Self {
        Self {
            info,
            messages: Messages::default(),
            tools: Vec::new(),
            handlers: HashMap::new(),
            methods: HashMap::new(),
            defer_unknown_methods: false,
        }
    }

    /// Other error texts.
    #[must_use]
    pub fn messages(mut self, messages: Messages) -> Self {
        self.messages = messages;
        self
    }

    /// List a tool. Without [`handler`](Self::handler) it is listed here and called elsewhere:
    /// [`route`](Self::route) defers its calls.
    #[must_use]
    pub fn tool(mut self, definition: ToolDefinition) -> Self {
        self.tools.push(definition);
        self
    }

    /// Run a listed tool here.
    #[must_use]
    pub fn handler(mut self, name: impl Into<String>, tool: impl Tool<C> + 'static) -> Self {
        self.handlers.insert(name.into(), Arc::new(tool));
        self
    }

    /// Answer a method of your own (`prompts/list`, …).
    #[must_use]
    pub fn method(mut self, name: impl Into<String>, method: impl Method<C> + 'static) -> Self {
        self.methods.insert(name.into(), Arc::new(method));
        self
    }

    /// Leave methods this server does not know to another server, instead of answering
    /// "Method not found.".
    #[must_use]
    pub fn defer_unknown_methods(mut self, defer: bool) -> Self {
        self.defer_unknown_methods = defer;
        self
    }

    /// The server's info.
    pub fn info(&self) -> &ServerInfo {
        &self.info
    }

    /// The listed tools, in order.
    pub fn tools(&self) -> &[ToolDefinition] {
        &self.tools
    }

    /// Whether a listed tool runs here.
    pub fn runs(&self, name: &str) -> bool {
        self.handlers.contains_key(name)
    }

    /// Whether this server answers the message, decided from the message alone, before any
    /// sign-in, rate limit or database query — so a deferred request is counted once, by the
    /// server that answers it.
    pub fn route(&self, message: &Map<String, Value>) -> Route {
        let Some(Value::String(method)) = message.get("method") else {
            return Route::Serve;
        };
        if !message.contains_key("id") {
            return Route::Serve;
        }
        let params = params(message);
        match method.as_str() {
            "initialize" | "ping" | "tools/list" => Route::Serve,
            "tools/call" => match php::get(params, "name") {
                Some(Value::String(name)) if !name.is_empty() => {
                    let name = self.limit_name(name);
                    let listed = self.tools.iter().any(|t| t.name == name);
                    if listed && !self.runs(&name) {
                        Route::Defer
                    } else {
                        Route::Serve
                    }
                }
                _ => Route::Serve,
            },
            other => {
                let defer = match self.methods.get(other) {
                    Some(method) => !method.serves(params),
                    None => self.defer_unknown_methods,
                };
                if defer { Route::Defer } else { Route::Serve }
            }
        }
    }

    /// Answer one message (see [`Transport::read`](crate::Transport::read)).
    pub async fn handle(&self, message: &Map<String, Value>, context: &C) -> Outcome {
        let has_id = message.contains_key("id");
        let id = message.get("id").and_then(Id::from_value);
        if has_id && id.is_none() {
            return error(
                None,
                code::INVALID_REQUEST,
                "Invalid Request: id must be a string or an integer.",
            );
        }
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return error(
                id.as_ref(),
                code::INVALID_REQUEST,
                "Invalid Request: jsonrpc must be \"2.0\".",
            );
        }
        let Some(method) = message.get("method") else {
            // A response from the client: this server sends no requests.
            return Outcome::Accepted;
        };
        let Value::String(method) = method else {
            return error(
                id.as_ref(),
                code::INVALID_REQUEST,
                "Invalid Request: method must be a string.",
            );
        };
        let Some(id) = id else {
            // A notification (notifications/initialized, notifications/cancelled, …).
            return Outcome::Accepted;
        };
        let params = params(message);
        if !php::is_array(params) {
            return error(
                Some(&id),
                code::INVALID_PARAMS,
                "Invalid params: params must be an object.",
            );
        }

        match method.as_str() {
            "initialize" => self.initialize(&id, params, context).await,
            "ping" => Outcome::Message(jsonrpc::result(&id, json!({}))),
            "tools/list" => self.list_tools(&id, context),
            "tools/call" => self.call_tool(&id, params, context).await,
            other => match self.methods.get(other) {
                Some(method) => match method.call(context, params).await {
                    MethodOutcome::Result(result) => Outcome::Message(jsonrpc::result(&id, result)),
                    MethodOutcome::Error(code, message) => error(Some(&id), code, &message),
                    MethodOutcome::Defer => Outcome::Defer,
                },
                None if self.defer_unknown_methods => Outcome::Defer,
                None => error(Some(&id), code::METHOD_NOT_FOUND, "Method not found."),
            },
        }
    }

    async fn initialize(&self, id: &Id, params: &Value, context: &C) -> Outcome {
        let versions = &self.info.protocol_versions;
        let version = match php::get(params, "protocolVersion") {
            Some(Value::String(requested)) if versions.contains(requested) => requested.clone(),
            _ => versions.first().cloned().unwrap_or_default(),
        };
        context
            .record(Event {
                method: "initialize",
                tool: None,
                status: Status::Ok,
            })
            .await;

        let mut server_info = Map::new();
        server_info.insert("name".into(), self.info.name.clone().into());
        server_info.insert("title".into(), self.info.title.clone().into());
        server_info.insert("version".into(), self.info.version.clone().into());
        if let Some(url) = &self.info.website_url {
            server_info.insert("websiteUrl".into(), url.clone().into());
        }
        let mut result = Map::new();
        result.insert("protocolVersion".into(), version.into());
        result.insert("capabilities".into(), self.info.capabilities.clone());
        result.insert("serverInfo".into(), Value::Object(server_info));
        if let Some(instructions) = &self.info.instructions {
            result.insert("instructions".into(), instructions.clone().into());
        }
        Outcome::Message(jsonrpc::result(id, Value::Object(result)))
    }

    fn list_tools(&self, id: &Id, context: &C) -> Outcome {
        let tools: Vec<Value> = self
            .tools
            .iter()
            .filter(|t| t.scope.as_deref().is_none_or(|s| context.has_scope(s)))
            .map(ToolDefinition::listing)
            .collect();
        Outcome::Message(jsonrpc::result(id, json!({ "tools": tools })))
    }

    async fn call_tool(&self, id: &Id, params: &Value, context: &C) -> Outcome {
        let name = match php::get(params, "name") {
            Some(Value::String(name)) if !name.is_empty() => self.limit_name(name),
            _ => {
                return error(
                    Some(id),
                    code::INVALID_PARAMS,
                    "Invalid params: name is required.",
                );
            }
        };
        let arguments = php::get(params, "arguments").unwrap_or(&Value::Null);
        let arguments = match arguments {
            Value::Null => Map::new(),
            value if php::is_array(value) && (is_empty(value) || !php::is_list(value)) => {
                php::to_map(value).unwrap_or_default()
            }
            _ => {
                return error(
                    Some(id),
                    code::INVALID_PARAMS,
                    "Invalid params: arguments must be an object.",
                );
            }
        };

        let Some(definition) = self.tools.iter().find(|t| t.name == name) else {
            record(context, &name, Status::Error).await;
            return error(
                Some(id),
                code::INVALID_PARAMS,
                &format!("Unknown tool: {name}"),
            );
        };
        if let Some(scope) = definition.scope.as_deref()
            && !context.has_scope(scope)
        {
            record(context, &name, Status::Denied).await;
            let text = self
                .messages
                .denied
                .replace("{scope}", scope)
                .replace("{tool}", &name);
            return error(Some(id), code::INVALID_PARAMS, &text);
        }
        let Some(handler) = self.handlers.get(&name) else {
            return Outcome::Defer;
        };

        let result = match handler.call(context, arguments).await {
            Ok(result) => result,
            Err(ToolError::Input(text)) => ToolResult::error(text),
            Err(ToolError::Internal(_)) => {
                record(context, &name, Status::Error).await;
                let result = ToolResult::error(self.messages.internal_error.clone());
                return Outcome::Message(jsonrpc::result(id, result.to_value()));
            }
            Err(ToolError::Defer) => return Outcome::Defer,
        };
        let status = if result.is_error {
            Status::Error
        } else {
            Status::Ok
        };
        record(context, &name, status).await;
        Outcome::Message(jsonrpc::result(id, result.to_value()))
    }

    fn limit_name(&self, name: &str) -> String {
        php::str_limit(name, self.messages.max_tool_name, "")
    }
}

/// `$message['params'] ?? []`
fn params(message: &Map<String, Value>) -> &Value {
    static EMPTY: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    match message.get("params") {
        None | Some(Value::Null) => EMPTY.get_or_init(|| Value::Object(Map::new())),
        Some(value) => value,
    }
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

async fn record<C: Context>(context: &C, tool: &str, status: Status) {
    context
        .record(Event {
            method: "tools/call",
            tool: Some(tool),
            status,
        })
        .await;
}

fn error(id: Option<&Id>, code: i64, message: &str) -> Outcome {
    Outcome::Message(jsonrpc::error(id, code, message))
}
