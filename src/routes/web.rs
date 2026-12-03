use laravel::container::Inject;
use laravel::inertia::{self, Page, props};
use laravel::prelude::*;

use crate::compat::inertia::render_cp;
use crate::http::middleware::inertia::HandleInertiaRequests;
use crate::state::AppState;

/// Register web routes (Control Panel under `/cp/*` with scoped Inertia v3 middleware).
pub fn routes(route: &mut Router) {
    route.get("/", async |state: Inject<AppState>| {
        format!("{} CMS", state.brand_name)
    });

    route
        .prefix("/cp")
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
