//! JSON-RPC 2.0 messages as an MCP server reads and writes them.

use serde_json::{Value, json};

/// Error codes of JSON-RPC 2.0.
pub mod code {
    /// The body is not JSON.
    pub const PARSE_ERROR: i64 = -32700;
    /// Not a valid JSON-RPC request.
    pub const INVALID_REQUEST: i64 = -32600;
    /// No such method.
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// Bad parameters, unknown tool, missing permission.
    pub const INVALID_PARAMS: i64 = -32602;
    /// The server failed.
    pub const INTERNAL_ERROR: i64 = -32603;
}

/// A request id: a string or an integer (PHP's `is_string($id) || is_int($id)`; a float such as
/// `1.0`, or an integer beyond `i64`, is not one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Id {
    /// `"id": 7`
    Int(i64),
    /// `"id": "abc"`
    Str(String),
}

impl Id {
    /// The id in a request, when it is a valid one.
    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::String(s) => Some(Self::Str(s.clone())),
            Value::Number(n) => n.as_i64().map(Self::Int),
            _ => None,
        }
    }

    /// The id as JSON.
    pub fn to_value(&self) -> Value {
        match self {
            Self::Int(i) => Value::from(*i),
            Self::Str(s) => Value::from(s.as_str()),
        }
    }
}

/// `{"jsonrpc": "2.0", "id": …, "result": …}`
pub fn result(id: &Id, result: Value) -> Value {
    let mut message = serde_json::Map::new();
    message.insert("jsonrpc".into(), "2.0".into());
    message.insert("id".into(), id.to_value());
    message.insert("result".into(), result);
    Value::Object(message)
}

/// `{"jsonrpc": "2.0", "id": … or null, "error": {"code": …, "message": …}}`
pub fn error(id: Option<&Id>, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id.map_or(Value::Null, Id::to_value),
        "error": { "code": code, "message": message },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_strings_or_integers() {
        assert_eq!(Id::from_value(&json!(1)), Some(Id::Int(1)));
        assert_eq!(Id::from_value(&json!("a")), Some(Id::Str("a".into())));
        assert_eq!(Id::from_value(&json!(1.0)), None);
        assert_eq!(Id::from_value(&json!(u64::MAX)), None);
        assert_eq!(Id::from_value(&json!(null)), None);
        assert_eq!(Id::from_value(&json!([1])), None);
    }

    #[test]
    fn builds_messages_in_php_key_order() {
        assert_eq!(
            crate::php_json::to_string(&error(None, code::PARSE_ERROR, "Parse error.")),
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error."}}"#
        );
        assert_eq!(
            crate::php_json::to_string(&result(&Id::Int(4), json!({}))),
            r#"{"jsonrpc":"2.0","id":4,"result":{}}"#
        );
    }
}
