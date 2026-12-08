//! An MCP endpoint in a Laravel Rust application, at `POST /api/mcp`, signed in with personal
//! API tokens.
//!
//! ```sh
//! cargo run --example laravel_rust --features laravel,schemars -- serve
//! ```
//!
//! In your application, the token lookup would be a query on your tokens table by the token's
//! hash (never store or log the token itself), and the scopes would be the token's abilities.

// Real tools await a database or an API; these demo tools do not.
#![allow(clippy::unused_async_trait_impl)]

use std::process::ExitCode;
use std::sync::{Arc, OnceLock};

use laravel::Application;
use laravel::routing::Router;
use owlfold_laravel_mcp::{
    AuthError, Endpoint, FnAuthenticator, Principal, ProtectedResourceMetadata, Server,
    ToolDefinition, ToolError, TypedTool,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WhoAmIInput {}

#[derive(Serialize, JsonSchema)]
struct WhoAmIOutput {
    user: String,
    agent: Option<String>,
}

/// Tells the agent which account and agent name it is working as.
struct WhoAmI;

impl TypedTool<Principal> for WhoAmI {
    type Input = WhoAmIInput;
    type Output = WhoAmIOutput;

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("whoami")
            .description("The account this token belongs to.")
            .read_only()
            .scope("profile:read")
            .typed::<WhoAmIInput, WhoAmIOutput>()
    }

    async fn call(&self, caller: &Principal, _: WhoAmIInput) -> Result<WhoAmIOutput, ToolError> {
        Ok(WhoAmIOutput {
            user: caller.subject.clone(),
            agent: caller.agent.clone(),
        })
    }
}

type Auth = FnAuthenticator<
    fn(
        Option<String>,
        owlfold_laravel_mcp::http::HeaderMap,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Principal, AuthError>> + Send>>,
>;

fn authenticate(
    bearer: Option<String>,
    headers: owlfold_laravel_mcp::http::HeaderMap,
) -> std::pin::Pin<Box<dyn Future<Output = Result<Principal, AuthError>> + Send>> {
    Box::pin(async move {
        let token = bearer.ok_or(AuthError::Missing)?;
        // Look the token's SHA-256 up in your tokens table here (laravel::db).
        if token.len() < 32 {
            return Err(AuthError::Invalid);
        }
        let agent = headers
            .get("x-agent-name")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.chars().take(64).collect::<String>());
        let mut principal = Principal::new("user-1", ["profile:read"]).token_id("token-1");
        principal.agent = agent;
        Ok(principal)
    })
}

fn endpoint() -> Arc<Endpoint<Auth>> {
    static ENDPOINT: OnceLock<Arc<Endpoint<Auth>>> = OnceLock::new();
    Arc::clone(ENDPOINT.get_or_init(|| {
        let server = Server::builder("my-app", env!("CARGO_PKG_VERSION"))
            .instructions("Call whoami first.")
            .typed(WhoAmI)
            .build();
        let auth: Auth = FnAuthenticator::new(authenticate);
        Arc::new(
            Endpoint::new(server, auth).oauth(
                ProtectedResourceMetadata::new("https://example.com/api/mcp")
                    .authorization_server("https://example.com")
                    .scopes(["profile:read"]),
            ),
        )
    }))
}

fn api(route: &mut Router) {
    owlfold_laravel_mcp::laravel::route(route, "/mcp", endpoint());
}

fn root(route: &mut Router) {
    owlfold_laravel_mcp::laravel::metadata_route(route, &endpoint());
}

fn main() -> ExitCode {
    Application::configure()
        .with_routing(|routing, _| {
            routing.api(api).routes(root);
        })
        .run()
}
