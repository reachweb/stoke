//! Control Panel Inertia v3 HTML + JSON smoke tests (T0.6).
//!
//! Verifies end-to-end integration of:
//! - `HandleInertiaRequests` (`src/http/middleware/inertia.rs`)
//! - `resources/views/app.html` (Vite tags, CSP nonce, FOUC-free theme init, `{{ inertia_head }}`, `{{ inertia }}`)
//! - Built Vite 8 manifest assets (`public/vendor/stoke-cp/.vite/manifest.json` or `public/vendor/stoke-cp/manifest.json`)
//! - On-disk Inertia React page resolution (`resources/js/pages/Dashboard.tsx`)
//! - Strict isolation of Inertia middleware to `/cp/*` (zero Inertia/JS on public `/`).

use std::fs;
use std::path::{Path, PathBuf};

use app::compat::inertia::render_cp;
use app::http::handlers::cp::shared::{STOKE_FAVICON_SVG, serve_favicon};
use app::http::middleware::inertia::{CpEncryptHistory, HandleInertiaRequests};
use app::state::AppState;
use laravel::Application;
use laravel::http::{Middleware, Next, Request, Response};
use laravel::inertia::{self, Page, props};
use laravel::testing::prelude::*;
use laravel::view;
use serde_json::Value;
use stoke_core::config::StokeConfig;

struct TestCspNonceMiddleware(&'static str);

impl Middleware for TestCspNonceMiddleware {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        view::use_csp_nonce(self.0);
        Ok(next.run(request).await)
    }
}

fn manifest_path() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let vite_path = manifest_dir.join("public/vendor/stoke-cp/.vite/manifest.json");
    if vite_path.is_file() {
        vite_path
    } else {
        manifest_dir.join("public/vendor/stoke-cp/manifest.json")
    }
}

fn read_manifest_asset_file(entry: &str) -> String {
    let path = manifest_path();
    let raw = fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!(
            "Vite build manifest not found at {} (run `npm run build` first): {err}",
            path.display()
        )
    });
    let manifest: Value = serde_json::from_str(&raw).expect("valid Vite manifest JSON");
    manifest[entry]["file"]
        .as_str()
        .unwrap_or_else(|| panic!("manifest missing entry `{entry}` in {}", path.display()))
        .to_owned()
}

fn find_html_tag_containing<'a>(html: &'a str, needle: &str) -> &'a str {
    let needle_pos = html
        .find(needle)
        .unwrap_or_else(|| panic!("expected HTML to contain `{needle}`, got:\n{html}"));
    let tag_start = html[..needle_pos]
        .rfind('<')
        .unwrap_or_else(|| panic!("missing opening `<` before `{needle}` in HTML"));
    let tag_end = html[needle_pos..]
        .find('>')
        .map(|offset| needle_pos + offset + 1)
        .unwrap_or_else(|| panic!("missing closing `>` after `{needle}` in HTML"));
    &html[tag_start..tag_end]
}

fn assert_vary_includes_x_inertia(vary: Option<&str>) {
    let vary = vary.expect("Inertia response must include a Vary header");
    let has_x_inertia = vary
        .split(',')
        .any(|token| token.trim().eq_ignore_ascii_case("x-inertia"));
    assert!(
        has_x_inertia,
        "expected Vary header to include X-Inertia, got: {vary}"
    );
}

fn cp_smoke_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_services(|services| {
            services.instance(AppState::with_root(env!("CARGO_MANIFEST_DIR"), "Stoke"));
        })
        .with_routing(|routing, _| {
            // Public routes stay outside `web` + `HandleInertiaRequests` (zero session, zero Inertia).
            routing.routes(|route| {
                route.get("/", async || "<!doctype html><html><body>Public Stoke Site</body></html>");
            });

            // Control Panel routes inside `web` with CP-scoped Inertia middleware.
            routing.web(|route| {
                route.prefix("/cp").group(|route| {
                    route.get("/favicon.svg", serve_favicon);
                    route
                        .middleware(inertia::middleware(HandleInertiaRequests))
                        .middleware(CpEncryptHistory)
                        .group(|route| {
                            route.get("/", async || -> Page {
                                render_cp(
                                    "Dashboard",
                                    props! {
                                        version => stoke_core::VERSION,
                                        environment => "testing",
                                    },
                                )
                            });

                            route
                                .get("/csp-check", async || -> Page {
                                    render_cp(
                                        "Dashboard",
                                        props! {
                                            version => stoke_core::VERSION,
                                            environment => "testing",
                                        },
                                    )
                                })
                                .middleware(TestCspNonceMiddleware("test-csp-nonce-123"));
                        });
                });
            });
        })
        .create()
}

fn custom_brand_cp_app() -> Application {
    let mut config = StokeConfig::default();
    config.brand.name = "Atelier CMS".to_owned();
    config.brand.accent_hex = "#0F766E".to_owned();
    config.brand.cp_prefix = "/studio".to_owned();

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_services(|services| {
            services.instance(config);
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route
                    .prefix("/studio")
                    .middleware(inertia::middleware(HandleInertiaRequests))
                    .middleware(CpEncryptHistory)
                    .group(|route| {
                        route.get("/", async || -> Page {
                            render_cp(
                                "Dashboard",
                                props! {
                                    version => stoke_core::VERSION,
                                },
                            )
                        });

                        route
                            .get("/csp-brand", async || -> Page {
                                render_cp(
                                    "Dashboard",
                                    props! {
                                        version => stoke_core::VERSION,
                                    },
                                )
                            })
                            .middleware(TestCspNonceMiddleware("brand-csp-nonce-456"));
                    });
            });
        })
        .create()
}

#[laravel::test(app = cp_smoke_app)]
async fn cp_initial_html_visit_renders_inertia_v3_root_view_and_built_vite_assets(
    app: Application,
) {
    let css_asset = read_manifest_asset_file("resources/css/app.css");
    let js_asset = read_manifest_asset_file("resources/js/app.tsx");

    let response = app.get("/cp").await;
    response.assert_ok();
    assert_vary_includes_x_inertia(response.header("vary"));

    let content_type = response
        .header("content-type")
        .expect("HTML response should set content-type");
    assert!(
        content_type.contains("text/html"),
        "expected text/html content-type, got: {content_type}"
    );

    let html = response.text();
    assert!(
        html.contains(r#"<title inertia>Stoke</title>"#),
        "root view must include Inertia fallback <title inertia> tag"
    );
    assert!(
        html.contains(r#"<link rel="icon" type="image/svg+xml" href="/cp/favicon.svg" />"#),
        "root view must link the Control Panel robin favicon"
    );
    assert!(
        !html.contains(r#"nonce="""#),
        "standard /cp response without CSP middleware must not emit empty nonce=\"\" attributes"
    );
    assert!(
        !html.contains(r#"name="csp-nonce""#),
        "standard /cp response without CSP middleware must not emit csp-nonce meta tag"
    );
    assert!(
        html.contains(r#"<script data-page="app" type="application/json">"#),
        "root view must emit Inertia v3 JSON script mount element"
    );
    assert!(
        html.contains(r#""component":"Dashboard""#),
        "initial Inertia payload must target the Dashboard component"
    );
    assert!(
        html.contains("stoke-theme"),
        "root view must include FOUC-free theme initialization script"
    );
    assert!(
        html.contains(&format!("/vendor/stoke-cp/{css_asset}")),
        "root view must link built CSS asset `/vendor/stoke-cp/{css_asset}` from isolated CP Vite manifest"
    );
    assert!(
        html.contains(&format!("/vendor/stoke-cp/{js_asset}")),
        "root view must load built JS entry `/vendor/stoke-cp/{js_asset}` from isolated CP Vite manifest"
    );

    // `assert_inertia().component("Dashboard")` verifies `resources/js/pages/Dashboard.tsx` exists on disk.
    let page = response.assert_inertia();
    page.component("Dashboard")
        .equals("brand.name", "Stoke")
        .equals("brand.accentHex", "#1B1B1F")
        .equals("brand.cpPrefix", "/cp")
        .equals("version", stoke_core::VERSION)
        .equals("environment", "testing");

    assert!(
        !page.page().version.is_empty(),
        "HandleInertiaRequests should expose a non-empty Vite manifest hash version"
    );
}

#[laravel::test(app = cp_smoke_app)]
async fn cp_inertia_json_visit_returns_dashboard_component_and_shared_brand(app: Application) {
    // First obtain the live Vite manifest hash version from an initial visit.
    let initial = app.get("/cp").await;
    initial.assert_ok();
    let expected_version = initial.assert_inertia().page().version.clone();
    assert!(!expected_version.is_empty());

    // Subsequent Inertia XHR visit returns JSON with matching version and shared `brand` prop.
    let response = app
        .get("/cp")
        .header("X-Inertia", "true")
        .header("X-Inertia-Version", &expected_version)
        .await;

    response.assert_ok().assert_header("x-inertia", "true");
    assert_vary_includes_x_inertia(response.header("vary"));

    let content_type = response
        .header("content-type")
        .expect("JSON response should set content-type");
    assert!(
        content_type.contains("application/json"),
        "expected application/json content-type, got: {content_type}"
    );

    let payload: Value = response.json();
    assert_eq!(payload["component"], "Dashboard");
    assert_eq!(payload["props"]["brand"]["name"], "Stoke");
    assert_eq!(payload["props"]["brand"]["accentHex"], "#1B1B1F");
    assert_eq!(payload["props"]["brand"]["cpPrefix"], "/cp");
    assert_eq!(payload["version"], expected_version);

    response
        .assert_inertia()
        .component("Dashboard")
        .equals("brand.name", "Stoke")
        .equals("brand.cpPrefix", "/cp");

    // Stale client asset version triggers Inertia's `409 Conflict` full-reload protocol.
    let stale = app
        .get("/cp")
        .header("X-Inertia", "true")
        .header("X-Inertia-Version", "stale-asset-version")
        .await;

    stale.assert_status(409);
    let location = stale
        .header("x-inertia-location")
        .expect("409 version mismatch must set X-Inertia-Location");
    assert!(
        location.ends_with("/cp"),
        "expected X-Inertia-Location ending with /cp, got: {location}"
    );
}

#[laravel::test(app = cp_smoke_app)]
async fn cp_root_view_propagates_csp_nonce_to_theme_and_vite_tags(app: Application) {
    let css_asset = read_manifest_asset_file("resources/css/app.css");
    let js_asset = read_manifest_asset_file("resources/js/app.tsx");

    let response = app.get("/cp/csp-check").await;
    response.assert_ok();

    let html = response.text();
    assert!(
        html.contains(r#"<meta name="csp-nonce" content="test-csp-nonce-123" />"#),
        "root view must expose active CSP nonce in <meta name=\"csp-nonce\">"
    );
    assert!(
        html.contains(r#"<script nonce="test-csp-nonce-123">"#),
        "inline theme init script must receive active CSP nonce"
    );

    let css_tag = find_html_tag_containing(&html, &format!("/vendor/stoke-cp/{css_asset}"));
    assert!(
        css_tag.starts_with("<link ") && css_tag.contains(r#"nonce="test-csp-nonce-123""#),
        "emitted Vite CSS <link> tag must carry active CSP nonce, got: {css_tag}"
    );

    let js_tag = find_html_tag_containing(&html, &format!("/vendor/stoke-cp/{js_asset}"));
    assert!(
        js_tag.starts_with("<script ") && js_tag.contains(r#"nonce="test-csp-nonce-123""#),
        "emitted Vite JS <script> tag must carry active CSP nonce, got: {js_tag}"
    );
}

#[laravel::test(app = cp_smoke_app)]
async fn public_root_route_outside_cp_does_not_run_inertia(app: Application) {
    let response = app.get("/").await;
    response.assert_ok();
    assert!(
        response.header("x-inertia").is_none(),
        "public route must not emit X-Inertia header"
    );

    let body = response.text();
    assert!(body.contains("Public Stoke Site"));
    assert!(
        !body.contains("data-page="),
        "public route must not render Inertia mount script"
    );
    assert!(
        !body.contains("/vendor/stoke-cp/"),
        "public route must not load Control Panel Vite assets"
    );

    // Even when a client sends `X-Inertia: true`, public routes ignore Inertia middleware.
    let spoofed = app.get("/").header("X-Inertia", "true").await;
    spoofed.assert_ok();
    assert!(
        spoofed.header("x-inertia").is_none(),
        "public route must not respond with Inertia protocol even when X-Inertia header is sent"
    );
    assert!(spoofed.text().contains("Public Stoke Site"));
}

#[laravel::test(app = custom_brand_cp_app)]
async fn handle_inertia_requests_shares_custom_stoke_config_brand(app: Application) {
    let response = app.get("/studio").await;
    response.assert_ok();

    response
        .assert_inertia()
        .component("Dashboard")
        .equals("brand.name", "Atelier CMS")
        .equals("brand.accentHex", "#0F766E")
        .equals("brand.cpPrefix", "/studio");

    let html = response.text();
    assert!(
        html.contains(r#"<style id="stoke-brand-accent">"#)
            && html.contains("--accent-primary:#0F766E;")
            && html.contains("--signal:#0F766E;")
            && html.contains("--signal-strong:#0F766E;")
            && html.contains("--fg-on-signal:#FFFFFF;")
            && html.contains("--border-accent-soft:rgb(15 118 110 / 0.35);")
            && html.contains("--bg-row-selected:rgb(15 118 110 / 0.08);"),
        "custom brand accent must inject first-byte <style id=\"stoke-brand-accent\"> override"
    );

    // When a CSP nonce is active, the injected brand accent <style> tag carries the exact nonce.
    let csp_response = app.get("/studio/csp-brand").await;
    csp_response.assert_ok();
    let csp_html = csp_response.text();
    assert!(
        csp_html.contains(r#"<style id="stoke-brand-accent" nonce="brand-csp-nonce-456">"#)
            && csp_html.contains("--accent-primary:#0F766E;")
            && csp_html.contains("--signal:#0F766E;"),
        "custom brand accent <style> tag must carry active CSP nonce, got:\n{csp_html}"
    );
    assert!(
        csp_html.contains(r#"<link rel="icon" type="image/svg+xml" href="/studio/favicon.svg" />"#),
        "custom cp_prefix must be reflected in favicon href"
    );
}

#[laravel::test(app = cp_smoke_app)]
async fn cp_favicon_serves_svg_with_sandbox_csp(app: Application) {
    let response = app.get("/cp/favicon.svg").await;
    response.assert_ok();

    let content_type = response
        .header("content-type")
        .expect("favicon must set content-type");
    assert!(
        content_type.contains("image/svg+xml"),
        "expected image/svg+xml, got: {content_type}"
    );
    assert_eq!(response.header("x-content-type-options"), Some("nosniff"));
    let csp = response
        .header("content-security-policy")
        .expect("favicon SVG must carry sandbox CSP");
    assert!(
        csp.contains("sandbox") && csp.contains("style-src 'unsafe-inline'"),
        "unexpected favicon CSP: {csp}"
    );
    assert_eq!(response.text().as_bytes(), STOKE_FAVICON_SVG);
}
