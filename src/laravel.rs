//! Laravel Rust integration (feature `laravel`): mount an [`Endpoint`] on a Laravel Rust
//! router. Laravel Rust handlers are axum handlers, so this is [`crate::axum::serve`] behind a
//! route.
//!
//! Register the endpoint among the **API** routes (`routing.api(…)`: no session, no CSRF
//! token — an MCP client signs in with a bearer token), and the Protected Resource Metadata
//! document among the routes at the site's root (`routing.routes(…)`), where clients look for
//! it. Laravel Rust limits bodies to 2 MB by default; if you raise
//! [`Endpoint::max_body_bytes`] above that, add `.middleware(LimitBody::bytes(…))` to the
//! returned route. See `examples/laravel_rust.rs`.

use std::sync::Arc;

use laravel::routing::{Route, Router};

use crate::auth::Authenticator;
use crate::endpoint::Endpoint;

/// Add the endpoint at `path` (every method: it answers `405` itself). Returns the route, for
/// middleware.
pub fn route<'r, A>(router: &'r mut Router, path: &str, endpoint: Arc<Endpoint<A>>) -> &'r mut Route
where
    A: Authenticator + 'static,
{
    router.any(path, move |request: ::axum::extract::Request| {
        let endpoint = Arc::clone(&endpoint);
        async move { crate::axum::serve(&endpoint, request).await }
    })
}

/// Add the Protected Resource Metadata document of [`Endpoint::oauth`] at its well-known path
/// (nothing when it is not set). Use a router at the site's root.
pub fn metadata_route<A>(router: &mut Router, endpoint: &Endpoint<A>)
where
    A: Authenticator + 'static,
{
    if let Some(metadata) = endpoint.metadata() {
        let document = metadata.response();
        router.get(&metadata.well_known_path(), move || {
            let document = document.clone();
            async move { document }
        });
    }
}
