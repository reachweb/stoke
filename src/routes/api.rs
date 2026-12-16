use laravel::container::Inject;
use laravel::http::Json;
use laravel::prelude::*;

use crate::http::handlers::content_api;
use crate::state::AppState;

/// Register stateless API routes (Public Content API & Streamable HTTP MCP).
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
