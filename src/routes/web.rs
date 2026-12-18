use laravel::container::Inject;
use laravel::http::Request;
use laravel::inertia;
use laravel::prelude::*;
use laravel::routing::Params;

use crate::http::handlers::cp::{
    auth as cp_auth, dashboard as cp_dashboard, entries as cp_entries,
    navigations as cp_navigations, search as cp_search, taxonomies as cp_taxonomies,
};
use crate::http::handlers::media::{self, MediaTransformState};
use crate::http::handlers::{public, seo};
use crate::http::middleware::html_cache::StaticHtmlCacheMiddleware;
use crate::http::middleware::inertia::HandleInertiaRequests;
use crate::http::middleware::require_permission::{
    CpAuthenticate, CpRedirectIfAuthenticated, RequirePermission,
};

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

/// Register Control Panel routes under `cp_prefix` inside `routing.web(...)` with
/// CP-scoped Inertia v3 middleware, session auth, and RBAC guards (`T4.2`, `T4.3`, `T4.4`).
pub fn cp_routes(route: &mut Router, cp_prefix: &str) {
    route
        .prefix(cp_prefix)
        .middleware(inertia::middleware(HandleInertiaRequests))
        .group(|route| {
            // Guest-only auth & first-run setup routes.
            route.middleware(CpRedirectIfAuthenticated).group(|route| {
                route.get("/login", cp_auth::show_login);
                route.post("/login", cp_auth::login);
                route.get("/setup", cp_auth::show_setup);
                route.post("/setup", cp_auth::store_setup);
            });

            // Authenticated Control Panel routes.
            route.middleware(CpAuthenticate).group(|route| {
                route.get("/", cp_dashboard::index);
                route.post("/logout", cp_auth::logout);
                route.post("/site", cp_auth::switch_site);
                route.get("/api/search", cp_search::search);
                route.get("/api/relations/entries", cp_entries::search_relations);
                route.get("/api/relations/terms", cp_taxonomies::search_relations);
                route.post("/api/taxonomies/{handle}/terms", cp_taxonomies::store_term);

                // Collections, Entry Editor & Structured Trees (`T4.5`, `T4.6`, `T4.7`, `T4.9`).
                route.get("/collections/{handle}", cp_entries::index);
                route.post("/collections/{handle}/bulk", cp_entries::bulk);
                route.get("/collections/{handle}/tree", cp_entries::tree);
                route.put("/collections/{handle}/tree", cp_entries::update_tree);
                route.get("/collections/{handle}/create", cp_entries::create);
                route.post("/collections/{handle}", cp_entries::store);
                route.get("/collections/{handle}/entries/{id}", cp_entries::edit);
                route.put("/collections/{handle}/entries/{id}", cp_entries::update);
                route.delete("/collections/{handle}/entries/{id}", cp_entries::destroy);

                // Taxonomies (`T4.5`).
                route.get("/taxonomies/{handle}", cp_taxonomies::index);

                // Navigations (`T4.9`).
                route.get("/navigations", cp_navigations::index);
                route.get("/navigations/{handle}", cp_navigations::edit);
                route.put("/navigations/{handle}", cp_navigations::update);

                route
                    .get("/blueprints", cp_dashboard::blueprints_guard_placeholder)
                    .middleware(
                        RequirePermission::new("blueprints.manage")
                            .resource("Blueprints")
                            .permission_label("manage blueprints")
                            .locked_section("blueprints"),
                    );

                route
                    .get("/settings", cp_dashboard::settings_guard_placeholder)
                    .middleware(
                        RequirePermission::new("settings.manage")
                            .resource("Settings")
                            .permission_label("manage settings")
                            .locked_section("settings"),
                    );
            });
        });
}

/// Convenience wrapper mounting default `/cp` Control Panel routes (kept for compatibility).
pub fn routes(route: &mut Router) {
    cp_routes(route, "/cp");
}
