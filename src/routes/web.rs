use laravel::container::Inject;
use laravel::inertia::{self, Page, props};
use laravel::prelude::*;

use crate::compat::inertia::render_cp;
use crate::http::handlers::media;
use crate::http::middleware::inertia::HandleInertiaRequests;
use crate::state::AppState;

/// Register stateless public site routes (zero session, zero CSRF, zero Inertia JS).
pub fn public_routes(route: &mut Router) {
    route.get("/", async |state: Inject<AppState>| {
        format!("{} CMS", state.brand_name)
    });
    route.get("/img/{preset}/{*path}", media::serve_image);
}

/// Register Control Panel routes under `cp_prefix` with CP-scoped Inertia v3 middleware.
pub fn cp_routes(route: &mut Router, cp_prefix: &str) {
    route
        .prefix(cp_prefix)
        .middleware(inertia::middleware(HandleInertiaRequests))
        .group(|route| {
            route.get("/", async || -> Page {
                render_cp(
                    "Dashboard",
                    props! {
                        version => env!("CARGO_PKG_VERSION"),
                        environment => laravel::config().app.env.to_string(),
                    },
                )
            });
        });
}

/// Convenience wrapper mounting default `/cp` Control Panel routes (kept for compatibility).
pub fn routes(route: &mut Router) {
    cp_routes(route, "/cp");
}
