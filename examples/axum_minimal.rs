//! A minimal MCP server on axum: one typed tool, one resource, one prompt, no sign-in.
//!
//! ```sh
//! cargo run --example axum_minimal --features axum,schemars
//! # then point an MCP client (MCP Inspector, Claude Code: `claude mcp add --transport http
//! # demo http://127.0.0.1:3000/mcp`) at http://127.0.0.1:3000/mcp
//! ```

// Real tools await a database or an API; these demo tools do not.
#![allow(clippy::unused_async_trait_impl)]

use std::sync::Arc;

use owlfold_laravel_mcp::{
    Anonymous, Endpoint, NoAuth, Prompt, Resource, Server, StaticResource, TextPrompt,
    ToolDefinition, ToolError, TypedTool,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Arguments of `add`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddInput {
    /// The first number.
    a: i64,
    /// The second number.
    b: i64,
}

/// The result of `add`.
#[derive(Serialize, JsonSchema)]
struct AddOutput {
    sum: i64,
}

struct Add;

impl TypedTool<Anonymous> for Add {
    type Input = AddInput;
    type Output = AddOutput;

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("add")
            .title("Add")
            .description("Add two integers.")
            .read_only()
            .idempotent()
            .typed::<AddInput, AddOutput>()
    }

    async fn call(&self, _: &Anonymous, input: AddInput) -> Result<AddOutput, ToolError> {
        let sum = input
            .a
            .checked_add(input.b)
            .ok_or_else(|| ToolError::input("The sum does not fit in 64 bits."))?;
        Ok(AddOutput { sum })
    }
}

#[tokio::main]
async fn main() {
    let server = Server::builder("calculator", "0.1.0")
        .title("Calculator")
        .instructions("Use add for sums. Read calc://readme for details.")
        .typed(Add)
        .resource(
            Resource::new("calc://readme", "readme").mime_type("text/markdown"),
            StaticResource::text("text/markdown", "# Calculator\n\nIt adds."),
        )
        .prompt(
            Prompt::new("sum").description("Ask for a sum.").argument(
                "numbers",
                "Numbers to add, comma-separated",
                true,
            ),
            TextPrompt("Add these numbers with the add tool: {numbers}".into()),
        )
        .build();

    // Local servers: bind to 127.0.0.1 only, and allow no browser origins (the default).
    let endpoint = Arc::new(Endpoint::new(server, NoAuth));
    let app = owlfold_laravel_mcp::axum::router(endpoint, "/mcp");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000")
        .await
        .expect("port 3000 is free");
    println!("MCP endpoint: http://127.0.0.1:3000/mcp");
    axum::serve(listener, app).await.expect("the server runs");
}
