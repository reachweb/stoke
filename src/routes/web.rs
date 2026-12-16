use laravel::container::Inject;
use laravel::http::Request;
use laravel::inertia::{self, Page, props};
use laravel::prelude::*;
use laravel::routing::Params;

use crate::compat::inertia::render_cp;
use crate::http::handlers::media::{self, MediaTransformState};
use crate::http::handlers::{public, seo};
use crate::http::middleware::html_cache::StaticHtmlCacheMiddleware;
use crate::http::middleware::inertia::HandleInertiaRequests;

/// Register stateless public site routes (zero session, zero CSRF, zero Inertia JS).
///
/// Mounted inside `routing.routes(...)` in [`crate::app::configure_with_root`]:
/// - `/sitemap.xml`, `/robots.txt`, `/rss/{collection_xml}`, `/{site_prefix}/rss/{collection_xml}` (SEO dynamic endpoints)
/// - `/img/custom/{*path}` and `/img/{preset}/{*path}` (signed/preset media transforms)
/// - `.fallback(public::resolve)` (catch-all zero-JS MiniJinja public page delivery)
pub fn public_routes(route: &mut Router) {
    route.get("/sitemap.xml", seo::sitemap);
    route.get("/robots.txt", seo::robots);
    route.get("/rss/{collection_xml}", seo::rss);
    route.get("/{site_prefix}/rss/{collection_xml}", seo::rss_prefixed);
    route.get(
        "/img/custom/{*path}",
        async |Params(path): Params<String>, state: Inject<MediaTransformState>, request: Request| {
            media::serve_image(Params(("custom".to_owned(), path)), state, request).await
        },
    );
    route.get("/img/{preset}/{*path}", media::serve_image);
    route
        .fallback(public::resolve)
        .middleware(StaticHtmlCacheMiddleware::new());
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
