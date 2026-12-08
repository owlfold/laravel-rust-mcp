//! The JSON-RPC dispatcher of an MCP server, in one of two [`Mode`]s:
//!
//! - **standard** ([`Server::builder`]): the MCP specification — the stateless `2026-07-28`
//!   revision (per-request `_meta`, `server/discover`, `resultType`, caching hints) and the
//!   `initialize`-based `2025-11-25`, `2025-06-18` and `2025-03-26` revisions on the same
//!   endpoint; tools, resources, resource templates, prompts, completion, pagination.
//! - **PHP-compatible** ([`Server::new`]): the order of the checks and every error text are
//!   those of a PHP Laravel MCP server, so a Rust server can take over from a PHP one — or
//!   answer next to it, one tool at a time: [`Server::route`] says, before anything runs,
//!   whether this server answers a message or leaves it to the other one.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::jsonrpc::{self, Id, code};
use crate::php;
use crate::primitives::{
    Completer, Prompt, PromptHandler, Resource, ResourceHandler, ResourceTemplate,
};
use crate::tool::{BoxFuture, Tool, ToolDefinition, ToolError, ToolResult};
use crate::transport::Reply;
use crate::typed::{Typed, TypedTool};

/// Protocol versions of the PHP-compatible mode ([`Server::new`]), newest first. An unknown
/// requested version gets the newest.
pub const PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

/// The newest MCP revision this crate implements.
pub const LATEST_PROTOCOL_VERSION: &str = "2026-07-28";

/// Protocol versions of the standard mode ([`Server::builder`]), newest first: the stateless
/// `2026-07-28` and the three `initialize`-based revisions before it.
pub const STANDARD_PROTOCOL_VERSIONS: [&str; 4] =
    ["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26"];

/// Whether a version is one of the stateless revisions (no `initialize`; `_meta` on every
/// request), `2026-07-28` and later.
pub fn is_stateless_version(version: &str) -> bool {
    version.len() == 10 && version >= LATEST_PROTOCOL_VERSION
}

/// How a [`Server`] speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The MCP specification ([`Server::builder`]).
    Standard,
    /// Byte for byte what a PHP Laravel MCP server answers ([`Server::new`]).
    PhpCompat,
}

/// Who may cache list results (`cacheScope`, revision `2026-07-28`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheScope {
    /// The same for every caller: shared caches may keep it.
    Public,
    /// May differ per caller (lists filtered by scope): only the caller's own cache.
    Private,
}

/// Caching hints on `server/discover`, the list methods and `resources/read`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachePolicy {
    /// `ttlMs`: how long a client may consider a result fresh.
    pub ttl_ms: u64,
    /// `cacheScope`.
    pub scope: CacheScope,
}

impl Default for CachePolicy {
    /// `ttlMs: 0`, `private`: always re-fetch, never share — safe for per-caller lists.
    fn default() -> Self {
        Self {
            ttl_ms: 0,
            scope: CacheScope::Private,
        }
    }
}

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
#[non_exhaustive]
pub struct Event<'a> {
    /// `initialize` or `tools/call`; in the standard mode also `prompts/get` and
    /// `resources/read`.
    pub method: &'a str,
    /// The tool's name for `tools/call` (in the PHP mode as limited by
    /// [`Messages::max_tool_name`]); the prompt's name for `prompts/get`; the URI for
    /// `resources/read`. Caller-supplied: escape it before you display it.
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
#[non_exhaustive]
pub enum Outcome {
    /// `200` with this JSON-RPC message, encoded as PHP would (PHP mode).
    Message(Value),
    /// `202` without a body (a notification, or a response from the client).
    Accepted,
    /// Another server must answer the request.
    Defer,
    /// This JSON-RPC message with this HTTP status (standard mode).
    Response {
        /// `200`, or `400`/`404` where the transport specification asks for them.
        status: u16,
        /// The JSON-RPC message.
        message: Value,
    },
    /// The caller lacks a scope (standard mode): `403` with
    /// `WWW-Authenticate: Bearer error="insufficient_scope", scope="…"` and this JSON-RPC
    /// error, so that the client can ask the user for more access.
    Forbidden {
        /// The JSON-RPC error message.
        message: Value,
        /// The scopes the call needs.
        scopes: Vec<String>,
    },
}

impl Outcome {
    /// The HTTP answer; `None` for [`Outcome::Defer`].
    pub fn reply(&self) -> Option<Reply> {
        match self {
            Self::Message(message) => Some(Reply::message(message)),
            Self::Accepted => Some(Reply::accepted()),
            Self::Defer => None,
            Self::Response { status, message } => Some(Reply::standard(*status, message)),
            Self::Forbidden { message, scopes } => Some(Reply::standard(403, message).with_header(
                "www-authenticate",
                crate::auth::www_authenticate(&[
                    ("error", "insufficient_scope"),
                    ("scope", &scopes.join(" ")),
                ]),
            )),
        }
    }

    /// The JSON-RPC message, if there is one.
    pub fn message(&self) -> Option<&Value> {
        match self {
            Self::Message(message)
            | Self::Response { message, .. }
            | Self::Forbidden { message, .. } => Some(message),
            Self::Accepted | Self::Defer => None,
        }
    }
}

/// An MCP server: its info, the tools it lists, the tools it runs, its resources and prompts,
/// its own methods. Build one for a new project with [`Server::builder`]; [`Server::new`]
/// builds one in the PHP-compatible mode.
pub struct Server<C> {
    pub(crate) info: ServerInfo,
    pub(crate) messages: Messages,
    pub(crate) tools: Vec<ToolDefinition>,
    pub(crate) handlers: HashMap<String, Arc<dyn Tool<C>>>,
    pub(crate) methods: HashMap<String, Arc<dyn Method<C>>>,
    pub(crate) defer_unknown_methods: bool,
    pub(crate) mode: Mode,
    pub(crate) resources: Vec<(Resource, Arc<dyn ResourceHandler<C>>)>,
    pub(crate) templates: Vec<(ResourceTemplate, Arc<dyn ResourceHandler<C>>)>,
    pub(crate) prompts: Vec<(Prompt, Arc<dyn PromptHandler<C>>)>,
    pub(crate) completer: Option<Arc<dyn Completer<C>>>,
    pub(crate) page_size: usize,
    pub(crate) cache: CachePolicy,
}

impl<C> std::fmt::Debug for Server<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("name", &self.info.name)
            .field("mode", &self.mode)
            .field("tools", &self.tools.len())
            .field("resources", &self.resources.len())
            .field("templates", &self.templates.len())
            .field("prompts", &self.prompts.len())
            .finish_non_exhaustive()
    }
}

impl<C: Context> Server<C> {
    /// A server in the **PHP-compatible** mode, without tools: every answer byte for byte as a
    /// PHP Laravel MCP server gives it (see the crate's README). For a new project, use
    /// [`Server::builder`].
    pub fn new(info: ServerInfo) -> Self {
        Self {
            info,
            messages: Messages::default(),
            tools: Vec::new(),
            handlers: HashMap::new(),
            methods: HashMap::new(),
            defer_unknown_methods: false,
            mode: Mode::PhpCompat,
            resources: Vec::new(),
            templates: Vec::new(),
            prompts: Vec::new(),
            completer: None,
            page_size: 0,
            cache: CachePolicy::default(),
        }
    }

    /// A server in the **standard** mode, named `name` at `version`.
    ///
    /// ```
    /// use owlfold_laravel_mcp::{Anonymous, Server, StaticResource, Resource};
    ///
    /// let server = Server::<Anonymous>::builder("notes", "1.0.0")
    ///     .instructions("Read notes://readme first.")
    ///     .resource(
    ///         Resource::new("notes://readme", "readme").mime_type("text/markdown"),
    ///         StaticResource::text("text/markdown", "# Notes"),
    ///     )
    ///     .build();
    /// assert!(server.info().capabilities.get("resources").is_some());
    /// ```
    pub fn builder(name: impl Into<String>, version: impl Into<String>) -> ServerBuilder<C> {
        let mut info = ServerInfo::new(name, "", version);
        info.protocol_versions = STANDARD_PROTOCOL_VERSIONS
            .iter()
            .map(|v| (*v).to_owned())
            .collect();
        let mut server = Self::new(info);
        server.mode = Mode::Standard;
        server.page_size = 100;
        ServerBuilder {
            server,
            capabilities: None,
        }
    }

    /// The mode.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// A listed tool by name.
    pub fn tool_definition(&self, name: &str) -> Option<&ToolDefinition> {
        self.tools.iter().find(|t| t.name == name)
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
        if self.mode == Mode::Standard
            && !self.methods.contains_key(method.as_str())
            && crate::standard::is_builtin(method)
            && method != "tools/call"
        {
            return Route::Serve;
        }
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

    /// Answer one message (see [`Transport::read`](crate::Transport::read), or let an
    /// [`Endpoint`](crate::Endpoint) call this).
    pub async fn handle(&self, message: &Map<String, Value>, context: &C) -> Outcome {
        if self.mode == Mode::Standard {
            return self.handle_standard(message, context).await;
        }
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
        match self.mode {
            Mode::PhpCompat => php::str_limit(name, self.messages.max_tool_name, ""),
            Mode::Standard => name.to_owned(),
        }
    }
}

/// Builds a [`Server`] in the standard mode: see [`Server::builder`].
pub struct ServerBuilder<C> {
    server: Server<C>,
    capabilities: Option<Value>,
}

impl<C> std::fmt::Debug for ServerBuilder<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerBuilder")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

impl<C: Context> ServerBuilder<C> {
    /// `serverInfo.title`: a human name.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.server.info.title = title.into();
        self
    }

    /// `serverInfo.websiteUrl`.
    #[must_use]
    pub fn website_url(mut self, url: impl Into<String>) -> Self {
        self.server.info.website_url = Some(url.into());
        self
    }

    /// `instructions`: how a model should use this server (sent by `initialize` and
    /// `server/discover`).
    #[must_use]
    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.server.info.instructions = Some(instructions.into());
        self
    }

    /// Replace the computed `capabilities` (by default: `tools`, `resources`, `prompts` and
    /// `completions` for what is registered).
    #[must_use]
    pub fn capabilities(mut self, capabilities: Value) -> Self {
        self.capabilities = Some(capabilities);
        self
    }

    /// The protocol versions to accept, newest first (default:
    /// [`STANDARD_PROTOCOL_VERSIONS`]). Drop the old ones to refuse old clients.
    #[must_use]
    pub fn protocol_versions(mut self, versions: &[&str]) -> Self {
        self.server.info.protocol_versions = versions.iter().map(|v| (*v).to_owned()).collect();
        self
    }

    /// Items per page of the list methods (default 100; `0` sends every item at once).
    #[must_use]
    pub fn page_size(mut self, size: usize) -> Self {
        self.server.page_size = size;
        self
    }

    /// Caching hints (default: `ttlMs: 0`, `private`).
    #[must_use]
    pub fn cache(mut self, policy: CachePolicy) -> Self {
        self.server.cache = policy;
        self
    }

    /// Other error texts ([`Messages::internal_error`] is the one the standard mode uses).
    #[must_use]
    pub fn messages(mut self, messages: Messages) -> Self {
        self.server.messages = messages;
        self
    }

    /// A tool: its definition and its code.
    #[must_use]
    pub fn tool(mut self, definition: ToolDefinition, tool: impl Tool<C> + 'static) -> Self {
        let name = definition.name.clone();
        self.server.tools.retain(|t| t.name != name);
        self.server.tools.push(definition);
        self.server.handlers.insert(name, Arc::new(tool));
        self
    }

    /// A [`TypedTool`]: its definition comes from [`TypedTool::definition`].
    #[must_use]
    pub fn typed<T: TypedTool<C> + 'static>(self, tool: T) -> Self {
        let definition = tool.definition();
        self.tool(definition, Typed(tool))
    }

    /// A tool listed here but run by another server ([`Server::route`] defers its calls).
    #[must_use]
    pub fn listed(mut self, definition: ToolDefinition) -> Self {
        self.server.tools.push(definition);
        self
    }

    /// A resource with a fixed URI.
    #[must_use]
    pub fn resource(
        mut self,
        resource: Resource,
        handler: impl ResourceHandler<C> + 'static,
    ) -> Self {
        self.server.resources.push((resource, Arc::new(handler)));
        self
    }

    /// A resource template: every URI it matches is read by `handler`.
    #[must_use]
    pub fn resource_template(
        mut self,
        template: ResourceTemplate,
        handler: impl ResourceHandler<C> + 'static,
    ) -> Self {
        self.server.templates.push((template, Arc::new(handler)));
        self
    }

    /// A prompt.
    #[must_use]
    pub fn prompt(mut self, prompt: Prompt, handler: impl PromptHandler<C> + 'static) -> Self {
        self.server.prompts.push((prompt, Arc::new(handler)));
        self
    }

    /// Argument completion (`completion/complete`).
    #[must_use]
    pub fn completer(mut self, completer: impl Completer<C> + 'static) -> Self {
        self.server.completer = Some(Arc::new(completer));
        self
    }

    /// A JSON-RPC method of your own; it takes precedence over a built-in one of the same name.
    #[must_use]
    pub fn method(mut self, name: impl Into<String>, method: impl Method<C> + 'static) -> Self {
        self.server.methods.insert(name.into(), Arc::new(method));
        self
    }

    /// Leave unknown methods to another server instead of answering "Method not found".
    #[must_use]
    pub fn defer_unknown_methods(mut self, defer: bool) -> Self {
        self.server.defer_unknown_methods = defer;
        self
    }

    /// The server.
    pub fn build(mut self) -> Server<C> {
        let computed = || {
            let s = &self.server;
            let mut caps = Map::new();
            if !s.tools.is_empty() {
                caps.insert("tools".into(), json!({"listChanged": false}));
            }
            if !s.resources.is_empty() || !s.templates.is_empty() {
                caps.insert("resources".into(), json!({"listChanged": false}));
            }
            if !s.prompts.is_empty() {
                caps.insert("prompts".into(), json!({"listChanged": false}));
            }
            if s.completer.is_some() {
                caps.insert("completions".into(), json!({}));
            }
            Value::Object(caps)
        };
        let capabilities = self.capabilities.clone().unwrap_or_else(computed);
        self.server.info.capabilities = capabilities;
        self.server
    }
}

/// `$message['params'] ?? []`
pub(crate) fn params(message: &Map<String, Value>) -> &Value {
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
