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
}

impl ToolDefinition {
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
