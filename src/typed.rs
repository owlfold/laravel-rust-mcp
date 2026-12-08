//! Typed tools: arguments deserialized into your own struct, results serialized from another,
//! and (with the `schemars` feature) both JSON Schemas generated from the same types.

use std::future::Future;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::tool::{BoxFuture, Tool, ToolDefinition, ToolError, ToolResult};

/// A tool with typed input and output. Register it with
/// [`ServerBuilder::typed`](crate::ServerBuilder::typed).
///
/// The arguments are deserialized with serde before [`call`](Self::call) runs; a mismatch is
/// answered as a tool error the model can fix (`isError: true`, "Invalid arguments: …"). Add
/// `#[serde(deny_unknown_fields)]` to refuse unknown keys. The output becomes
/// `structuredContent` (and its JSON text in `content`); make it a struct, so that it is a JSON
/// object, as clients of the 2025 revisions expect.
///
/// ```
/// # #[cfg(feature = "schemars")] {
/// use owlfold_laravel_mcp::{Context, ToolDefinition, ToolError, TypedTool};
/// use schemars::JsonSchema;
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Deserialize, JsonSchema)]
/// #[serde(deny_unknown_fields)]
/// struct AddInput { a: i64, b: i64 }
///
/// #[derive(Serialize, JsonSchema)]
/// struct AddOutput { sum: i64 }
///
/// struct Add;
///
/// impl<C: Context> TypedTool<C> for Add {
///     type Input = AddInput;
///     type Output = AddOutput;
///
///     fn definition(&self) -> ToolDefinition {
///         ToolDefinition::new("add")
///             .description("Add two integers.")
///             .read_only()
///             .typed::<AddInput, AddOutput>()
///     }
///
///     async fn call(&self, _: &C, input: AddInput) -> Result<AddOutput, ToolError> {
///         let sum = input.a.checked_add(input.b).ok_or_else(|| ToolError::input("Overflow."))?;
///         Ok(AddOutput { sum })
///     }
/// }
/// # }
/// ```
pub trait TypedTool<C>: Send + Sync {
    /// The arguments.
    type Input: DeserializeOwned + Send;
    /// The result.
    type Output: Serialize;

    /// What `tools/list` shows (name, description, schemas, scope).
    fn definition(&self) -> ToolDefinition;

    /// Run the tool.
    fn call(
        &self,
        context: &C,
        input: Self::Input,
    ) -> impl Future<Output = Result<Self::Output, ToolError>> + Send;
}

/// A [`TypedTool`] as a [`Tool`].
pub(crate) struct Typed<T>(pub T);

impl<C: Sync, T: TypedTool<C>> Tool<C> for Typed<T> {
    fn call<'a>(
        &'a self,
        context: &'a C,
        arguments: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolResult, ToolError>> {
        Box::pin(async move {
            let input: T::Input = serde_json::from_value(Value::Object(arguments))
                .map_err(|e| ToolError::Input(format!("Invalid arguments: {e}")))?;
            let output = self.0.call(context, input).await?;
            let value = serde_json::to_value(output)?;
            Ok(ToolResult::structured(value))
        })
    }
}

#[cfg(feature = "schemars")]
mod schema {
    use schemars::JsonSchema;
    use serde_json::Value;

    use crate::tool::ToolDefinition;

    /// The JSON Schema (2020-12) of a type, without the `$schema` and `title` keys. An object
    /// schema for a struct.
    pub fn schema_for<T: JsonSchema>() -> Value {
        let mut value = schemars::schema_for!(T).to_value();
        if let Value::Object(map) = &mut value {
            map.remove("$schema");
            map.remove("title");
        }
        value
    }

    impl ToolDefinition {
        /// Set `inputSchema` from `I` (feature `schemars`).
        #[must_use]
        pub fn input<I: JsonSchema>(self) -> Self {
            self.input_schema(schema_for::<I>())
        }

        /// Set `outputSchema` from `O` (feature `schemars`).
        #[must_use]
        pub fn output<O: JsonSchema>(self) -> Self {
            self.output_schema(schema_for::<O>())
        }

        /// Set both schemas (feature `schemars`).
        #[must_use]
        pub fn typed<I: JsonSchema, O: JsonSchema>(self) -> Self {
            self.input::<I>().output::<O>()
        }
    }
}

#[cfg(feature = "schemars")]
pub use schema::schema_for;
