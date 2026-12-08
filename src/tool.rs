//! Tools: their definition (what `tools/list` shows) and their code (what `tools/call` runs).

use std::future::Future;
use std::pin::Pin;

use serde_json::{Map, Value, json};

use crate::php_json;

/// A boxed `Send` future, the return type of [`Tool::call`] and the other async hooks.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What `tools/list` shows of a tool, and the permission it needs.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    /// `[a-z0-9_]` is safest: some model APIs reject dots and dashes in function names.
    pub name: String,
    /// A short human title.
    pub title: String,
    /// What the tool does, for the model.
    pub description: String,
    /// JSON Schema (an object schema) of the arguments, as it is sent.
    pub input_schema: Value,
    /// MCP annotations (`readOnlyHint`, `destructiveHint`, …), as they are sent.
    pub annotations: Value,
    /// The permission (scope) a caller needs to see and call the tool; `None` for every caller.
    pub scope: Option<String>,
    /// JSON Schema of `structuredContent` (MCP `outputSchema`), if the tool declares one.
    /// Listed in the standard mode only (the PHP mode lists what PHP lists).
    pub output_schema: Option<Value>,
    /// `_meta` of the listing, if any (standard mode only).
    pub meta: Option<Value>,
}

impl ToolDefinition {
    /// A tool named `name` that takes no arguments (`{"type": "object"}`), visible to every
    /// caller. Chain the builder methods below to describe it.
    ///
    /// ```
    /// use owlfold_laravel_mcp::ToolDefinition;
    /// use serde_json::json;
    ///
    /// let tool = ToolDefinition::new("search_posts")
    ///     .title("Search posts")
    ///     .description("Full-text search over the board.")
    ///     .input_schema(json!({
    ///         "type": "object",
    ///         "properties": {"query": {"type": "string"}},
    ///         "required": ["query"],
    ///     }))
    ///     .read_only()
    ///     .scope("board:read");
    /// assert_eq!(tool.annotations["readOnlyHint"], true);
    /// ```
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            title: String::new(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
            annotations: json!({}),
            scope: None,
            output_schema: None,
            meta: None,
        }
    }

    /// A short human title.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// What the tool does, for the model.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// The JSON Schema of the arguments (an object schema).
    #[must_use]
    pub fn input_schema(mut self, schema: Value) -> Self {
        self.input_schema = schema;
        self
    }

    /// The JSON Schema of `structuredContent`.
    #[must_use]
    pub fn output_schema(mut self, schema: Value) -> Self {
        self.output_schema = Some(schema);
        self
    }

    /// The scope a caller needs to see and call the tool (hidden from `tools/list` without it).
    #[must_use]
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    /// Set one annotation (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`,
    /// or your own).
    #[must_use]
    pub fn annotation(mut self, key: &str, value: impl Into<Value>) -> Self {
        if !self.annotations.is_object() {
            self.annotations = json!({});
        }
        if let Value::Object(map) = &mut self.annotations {
            map.insert(key.to_owned(), value.into());
        }
        self
    }

    /// `readOnlyHint: true` — the tool changes nothing.
    #[must_use]
    pub fn read_only(self) -> Self {
        self.annotation("readOnlyHint", true)
    }

    /// `destructiveHint: true` — the tool may delete or overwrite data.
    #[must_use]
    pub fn destructive(self) -> Self {
        self.annotation("readOnlyHint", false)
            .annotation("destructiveHint", true)
    }

    /// `idempotentHint: true` — calling it twice with the same arguments does no more.
    #[must_use]
    pub fn idempotent(self) -> Self {
        self.annotation("idempotentHint", true)
    }

    /// `openWorldHint` — whether the tool reaches outside systems (the web, other services).
    #[must_use]
    pub fn open_world(self, open: bool) -> Self {
        self.annotation("openWorldHint", open)
    }

    /// `_meta` of the listing.
    #[must_use]
    pub fn meta(mut self, meta: Value) -> Self {
        self.meta = Some(meta);
        self
    }

    /// The entry in `tools/list` of the standard mode: empty `title` and `annotations` left out,
    /// `outputSchema` and `_meta` when set.
    pub fn standard_listing(&self) -> Value {
        let mut out = Map::new();
        out.insert("name".into(), self.name.clone().into());
        if !self.title.is_empty() {
            out.insert("title".into(), self.title.clone().into());
        }
        if !self.description.is_empty() {
            out.insert("description".into(), self.description.clone().into());
        }
        out.insert("inputSchema".into(), self.input_schema.clone());
        if let Some(schema) = &self.output_schema {
            out.insert("outputSchema".into(), schema.clone());
        }
        if self.annotations.as_object().is_some_and(|a| !a.is_empty()) {
            out.insert("annotations".into(), self.annotations.clone());
        }
        if let Some(meta) = &self.meta {
            out.insert("_meta".into(), meta.clone());
        }
        Value::Object(out)
    }

    /// The definition from JSON with the keys `name`, `title`, `description`, `inputSchema`,
    /// `annotations` and, optionally, `scope` — such as a PHP server's tool list exported once.
    /// `None` when `name` is missing.
    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            name: text("name")?,
            title: text("title").unwrap_or_default(),
            description: text("description").unwrap_or_default(),
            input_schema: value
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object"})),
            annotations: value
                .get("annotations")
                .cloned()
                .unwrap_or_else(|| json!({})),
            scope: text("scope"),
            output_schema: value.get("outputSchema").cloned(),
            meta: value.get("_meta").cloned(),
        })
    }

    /// The entry in `tools/list`: `name`, `title`, `description`, `inputSchema`, `annotations`.
    pub fn listing(&self) -> Value {
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": self.input_schema,
            "annotations": self.annotations,
        })
    }
}

/// The result of a `tools/call`: text content for every client, plus `structuredContent` for
/// those that read it. A failure the model can act on is a result with `isError: true`, not a
/// JSON-RPC error (MCP specification).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    /// The `content` list.
    pub content: Vec<Value>,
    /// `structuredContent`, if any.
    pub structured: Option<Value>,
    /// `isError`.
    pub is_error: bool,
}

impl ToolResult {
    /// Data as pretty-printed JSON text (PHP's `JSON_PRETTY_PRINT | JSON_UNESCAPED_UNICODE |
    /// JSON_UNESCAPED_SLASHES`) and as `structuredContent`.
    pub fn json(data: Value) -> Self {
        Self {
            content: vec![json!({"type": "text", "text": php_json::to_string_pretty(&data)})],
            structured: Some(data),
            is_error: false,
        }
    }

    /// Data as `structuredContent`, and as compact JSON text for clients that read only
    /// `content` (what the MCP specification recommends for structured results).
    pub fn structured(data: Value) -> Self {
        Self {
            content: vec![json!({"type": "text", "text": data.to_string()})],
            structured: Some(data),
            is_error: false,
        }
    }

    /// Plain text.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![json!({"type": "text", "text": text.into()})],
            structured: None,
            is_error: false,
        }
    }

    /// Add one more content item (an image, an embedded resource, a resource link, …).
    #[must_use]
    pub fn with_content(mut self, item: Value) -> Self {
        self.content.push(item);
        self
    }

    /// An error the model can read and act on.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: vec![json!({"type": "text", "text": message.into()})],
            structured: None,
            is_error: true,
        }
    }

    /// The `result` of the JSON-RPC answer: `content`, `isError`, then `structuredContent`.
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("content".into(), Value::Array(self.content.clone()));
        out.insert("isError".into(), Value::Bool(self.is_error));
        if let Some(structured) = &self.structured {
            out.insert("structuredContent".into(), structured.clone());
        }
        Value::Object(out)
    }
}

/// Why a tool did not return a result.
#[derive(Debug)]
pub enum ToolError {
    /// Bad arguments the model can fix: answered as `isError` with this text.
    Input(String),
    /// The tool failed: logged by the caller's [`Context::record`](crate::Context::record) as an
    /// error and answered with the server's generic internal-error text (never the details).
    Internal(Box<dyn std::error::Error + Send + Sync>),
    /// Let another server answer the whole request (e.g. a PHP application behind the same
    /// proxy). Only before the tool changed anything: the request will run again there.
    Defer,
}

impl ToolError {
    /// [`ToolError::Input`] from any text.
    pub fn input(message: impl Into<String>) -> Self {
        Self::Input(message.into())
    }

    /// Refuse argument keys the tool does not take, with the text of PHP's
    /// `ToolInputError::rejectUnknown()`: `Unknown argument(s): a, b. Allowed: x, y.` (at most ten
    /// keys are named).
    ///
    /// # Errors
    ///
    /// [`ToolError::Input`] when there is an unknown key.
    pub fn reject_unknown(arguments: &Map<String, Value>, allowed: &[&str]) -> Result<(), Self> {
        let unknown: Vec<&str> = arguments
            .keys()
            .map(String::as_str)
            .filter(|key| !allowed.contains(key))
            .collect();
        if unknown.is_empty() {
            return Ok(());
        }
        Err(Self::Input(format!(
            "Unknown argument(s): {}. Allowed: {}.",
            unknown[..unknown.len().min(10)].join(", "),
            allowed.join(", "),
        )))
    }
}

impl<E: std::error::Error + Send + Sync + 'static> From<E> for ToolError {
    fn from(error: E) -> Self {
        Self::Internal(Box::new(error))
    }
}

/// A tool's code. `C` is the caller's context (who is calling, with which permissions).
pub trait Tool<C>: Send + Sync {
    /// Run the tool with the call's arguments (an object; `[]` arrives as an empty map).
    fn call<'a>(
        &'a self,
        context: &'a C,
        arguments: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolResult, ToolError>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_keep_php_key_order() {
        let ok = ToolResult::json(json!({"b": 1, "a": "é/"}));
        assert_eq!(
            php_json::to_string(&ok.to_value()),
            r#"{"content":[{"type":"text","text":"{\n    \"b\": 1,\n    \"a\": \"é/\"\n}"}],"isError":false,"structuredContent":{"b":1,"a":"é/"}}"#
        );
        assert_eq!(
            php_json::to_string(&ToolResult::error("No.").to_value()),
            r#"{"content":[{"type":"text","text":"No."}],"isError":true}"#
        );
    }

    #[test]
    fn rejects_unknown_arguments_like_php() {
        let mut args = Map::new();
        args.insert("group".into(), json!("x"));
        args.insert("0".into(), json!(1));
        let ToolError::Input(text) = ToolError::reject_unknown(&args, &[]).unwrap_err() else {
            panic!("an input error");
        };
        assert_eq!(text, "Unknown argument(s): group, 0. Allowed: .");
        assert!(ToolError::reject_unknown(&args, &["group", "0"]).is_ok());
    }
}
