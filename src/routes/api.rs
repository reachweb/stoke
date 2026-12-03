use laravel::container::Inject;
use laravel::http::Json;
use laravel::prelude::*;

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
}
