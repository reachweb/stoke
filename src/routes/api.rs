use laravel::container::Inject;
use laravel::http::middleware::{LimitBody, LimitUploads, Timeout};
use laravel::http::{Json, Method, Request, Response};
use laravel::prelude::*;
use stoke_core::config::DEFAULT_MAX_UPLOAD_BYTES;

use crate::http::errors::JsonErrorEnvelope;
use crate::http::handlers::{content_api, forms, webhooks_inbound};
use crate::http::middleware::mcp_auth::McpBearerAuth;
use crate::routes::web::effective_upload_limit_bytes;
use crate::services::mcp_sinks::McpHttpRuntime;
use crate::state::AppState;

/// Register stateless API routes under `/api` (Public Content API).
pub fn routes(route: &mut Router) {
    routes_with_upload_limit(route, DEFAULT_MAX_UPLOAD_BYTES);
}

/// Register stateless API routes under `/api` with an explicit upload ceiling for
/// `POST /api/v1/forms/{handle}`.
pub fn routes_with_upload_limit(route: &mut Router, max_upload_bytes: u64) {
    let upload_limit = LimitUploads::bytes(effective_upload_limit_bytes(max_upload_bytes));
    route.get("/version", async |state: Inject<AppState>| {
        Json(serde_json::json!({
            "brand": state.brand_name.as_ref(),
            "version": env!("CARGO_PKG_VERSION"),
            "crates": {
                "core": stoke_core::VERSION,
                "templates": stoke_templates::VERSION,
                "media": stoke_media::VERSION,
                "mcp": stoke_mcp::VERSION,
                "git": stoke_git::VERSION,
            }
        }))
    });

    route.prefix("/v1/content").group(|route| {
        route.get("/collections/{handle}", content_api::list_collection_entries);
        route.get(
            "/collections/{handle}/{slug}",
            content_api::show_collection_entry,
        );
        route.get("/globals/{handle}", content_api::show_global);
        route.get("/navs/{handle}", content_api::show_nav);
        route.get("/search", content_api::search_content);
    });

    route
        .post("/v1/forms/{handle}", forms::submit_api)
        .precognitive()
        .middleware(upload_limit);

    route
        .post(
            "/v1/webhooks/github-content-sync",
            webhooks_inbound::github_content_sync,
        )
        .middleware(LimitBody::bytes(1024 * 1024))
        .middleware(LimitUploads::bytes(1024 * 1024))
        .middleware(Timeout::after(2.minutes()));
}

/// Mount the authenticated Streamable HTTP MCP endpoint at `http_path` (default `"/mcp"`)
/// inside stateless `routing.routes(...)` so session cookies, CSRF, and Inertia middleware are
/// completely bypassed (`R3.1` §2.7 & §4.6, `docs/LARAVEL_RUST_COMPAT.md`).
pub fn mcp_routes(route: &mut Router, http_path: &str) {
    route
        .middleware(JsonErrorEnvelope::mcp())
        .middleware(McpBearerAuth::new())
        .group(|route| {
            route.on(
                &[Method::GET, Method::POST, Method::DELETE],
                http_path,
                handle_mcp_streamable_http,
            );
        });
}

async fn handle_mcp_streamable_http(
    state: Inject<AppState>,
    runtime: Inject<McpHttpRuntime>,
    request: Request,
) -> laravel::Result<Response> {
    let service = runtime.get_or_init_service(&state).await.map_err(|err| {
        tracing::error!(
            target: "stoke::mcp::http",
            error = %err,
            "failed to initialize StreamableHttpService"
        );
        std::io::Error::other(err)
    })?;

    // Convert `laravel::http::Request` -> `http::Request<axum::body::Body>`, preserving
    // `parts.extensions` (including the verified `McpCallerContext` attached by `McpBearerAuth`).
    let http_req = request.into_http();
    let resp = service.handle(http_req).await;
    Ok(Response::from_http(resp.map(laravel::axum::body::Body::new)))
}
