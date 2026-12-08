//! axum integration (feature `axum`): mount an [`Endpoint`] on a router.
//!
//! ```no_run
//! use std::sync::Arc;
//! use owlfold_laravel_mcp::{Endpoint, NoAuth, Server};
//!
//! # async fn run() {
//! let endpoint = Arc::new(Endpoint::new(Server::builder("demo", "1.0.0").build(), NoAuth));
//! let app = owlfold_laravel_mcp::axum::router(endpoint, "/mcp");
//! let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await.unwrap();
//! axum::serve(listener, app).await.unwrap();
//! # }
//! ```
//!
//! Cancellation: when a client drops the connection, axum drops the handler's future, and with
//! it the tool call in progress (the Streamable HTTP rule "closing the stream cancels the
//! request"). Write tools so that being dropped between two `await`s is safe: commit database
//! changes in one transaction.

use std::sync::Arc;

use ::axum::extract::Request;

use crate::auth::Authenticator;
use crate::endpoint::{Endpoint, HttpRequest};
use crate::transport::Reply;

/// Answer one request: the head is checked before the body is read, and the body is read up
/// to [`Endpoint::body_limit`].
pub async fn serve<A: Authenticator>(
    endpoint: &Endpoint<A>,
    request: Request,
) -> http::Response<String> {
    let (parts, body) = request.into_parts();
    if let Some(reply) = endpoint.precheck(&parts.method, &parts.headers) {
        return reply.into_http();
    }
    let Ok(bytes) = ::axum::body::to_bytes(body, endpoint.body_limit()).await else {
        return Reply::standard(
            413,
            &crate::jsonrpc::error(
                None,
                crate::jsonrpc::code::INVALID_REQUEST,
                "Request body too large.",
            ),
        )
        .into_http();
    };
    endpoint
        .handle(HttpRequest {
            method: &parts.method,
            headers: &parts.headers,
            body: &bytes,
        })
        .await
        .into_http()
}

/// A router with the endpoint at `path` (every method: the endpoint answers `405` itself) and,
/// when [`Endpoint::oauth`] is set, the Protected Resource Metadata document at its well-known
/// path.
pub fn router<A>(endpoint: Arc<Endpoint<A>>, path: &str) -> ::axum::Router
where
    A: Authenticator + 'static,
{
    let mut router = ::axum::Router::new();
    if let Some(metadata) = endpoint.metadata() {
        let document = metadata.response();
        router = router.route(
            &metadata.well_known_path(),
            ::axum::routing::get(move || {
                let document = document.clone();
                async move { document }
            }),
        );
    }
    router.route(
        path,
        ::axum::routing::any(move |request: Request| {
            let endpoint = Arc::clone(&endpoint);
            async move { serve(&endpoint, request).await }
        }),
    )
}
