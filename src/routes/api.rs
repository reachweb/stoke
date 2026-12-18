use laravel::container::Inject;
use laravel::http::header::CONTENT_TYPE;
use laravel::http::{Json, Method, Request, Response, StatusCode};
use laravel::prelude::*;

use crate::http::handlers::content_api;
use crate::http::middleware::mcp_auth::McpBearerAuth;
use crate::services::mcp_sinks::McpHttpRuntime;
use crate::state::AppState;

/// Register stateless API routes under `/api` (Public Content API).
pub fn routes(route: &mut Router) {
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
}

/// Mount the authenticated Streamable HTTP MCP endpoint at `http_path` (default `"/mcp"`)
/// inside stateless `routing.routes(...)` so session cookies, CSRF, and Inertia middleware are
/// completely bypassed (`R3.1` §2.7 & §4.6, `docs/LARAVEL_RUST_COMPAT.md`).
pub fn mcp_routes(route: &mut Router, http_path: &str) {
    route.middleware(McpBearerAuth::new()).group(|route| {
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
) -> Response {
    let service = match runtime.get_or_init_service(&state).await {
        Ok(svc) => svc,
        Err(err) => {
            tracing::error!(target: "stoke::mcp::http", error = %err, "failed to initialize StreamableHttpService");
            let body = serde_json::json!({
                "error": {
                    "code": "INTERNAL_ERROR",
                    "message": "Failed to initialize Stoke MCP Streamable HTTP service."
                }
            })
            .to_string();
            let resp = laravel::axum::http::Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header(CONTENT_TYPE, "application/json")
                .body(laravel::axum::body::Body::from(body))
                .expect("valid error response");
            return Response::from_http(resp);
        }
    };

    // Convert `laravel::http::Request` -> `http::Request<axum::body::Body>`, preserving
    // `parts.extensions` (including the verified `McpCallerContext` attached by `McpBearerAuth`).
    let http_req = request.into_http();
    let resp = service.handle(http_req).await;
    Response::from_http(resp.map(laravel::axum::body::Body::new))
}
