use app::models::User;
use laravel::Application;
use laravel::model::create;
use laravel::testing::MakesHttpRequests;

#[laravel::test]
async fn health_route_responds_ok(app: Application) {
    app.get("/up").await.assert_ok();
}

#[laravel::test]
async fn api_version_injects_app_state(app: Application) {
    app.get("/api/version")
        .await
        .assert_ok()
        .assert_json_path("brand", "Stoke");
}

#[laravel::test]
async fn public_root_is_stateless_and_excludes_inertia(app: Application) {
    let response = app.get("/").header("X-Inertia", "true").await;
    // The bare repository root has no `content/` homepage yet, so `public::resolve` returns
    // a stateless zero-JS 404 HTML page (never running Inertia or setting session cookies).
    response.assert_not_found();
    assert!(
        response.header("X-Inertia").is_none(),
        "public `/` must never run Inertia middleware"
    );
    assert!(
        response.header("set-cookie").is_none(),
        "public `/` must stay stateless with no session cookies"
    );
    let content_type = response
        .header("content-type")
        .expect("public fallback must emit Content-Type");
    assert!(
        content_type.contains("text/html"),
        "expected text/html content-type, got: {content_type}"
    );
    let html = response.text();
    assert!(
        !html.contains("<script"),
        "public `/` fallback must never inject SPA/Inertia scripts"
    );

    // Stateless SEO endpoints are also mounted on the default application router.
    let robots = app.get("/robots.txt").await;
    robots.assert_ok();
    assert!(robots.header("set-cookie").is_none());
    assert!(robots.text().contains("Disallow: /cp/"));

    let sitemap = app.get("/sitemap.xml").await;
    sitemap.assert_ok();
    assert!(sitemap.header("set-cookie").is_none());
    assert!(sitemap.text().contains("<urlset "));
}

#[laravel::test]
async fn cp_route_serves_inertia_html_and_json(app: Application) -> laravel::Result<()> {
    // Unauthenticated `/cp` fails closed and redirects to `/cp/login`.
    let guest = app.get("/cp").await;
    guest.assert_redirect();
    assert!(
        guest
            .header("location")
            .unwrap_or_default()
            .ends_with("/cp/login"),
        "expected unauthenticated /cp to redirect to /cp/login"
    );

    let admin = create!(User {
        name: "Smoke Admin",
        email: "smoke-admin@stoke.test",
        password: "SmokeAdminPassword2026!",
        is_super_admin: true,
    })
    .await?;

    let initial = app.get("/cp").acting_as(&admin).await;
    initial.assert_ok();
    let page = initial.assert_inertia();
    page.component("Dashboard");
    page.equals("brand.name", "Stoke");

    let version = page.page().version.clone();
    assert!(
        !version.is_empty(),
        "Inertia manifest version should be populated (run `npm run build` before `cargo test`)"
    );

    let xhr = app
        .get("/cp")
        .acting_as(&admin)
        .header("X-Inertia", "true")
        .header("X-Inertia-Version", &version)
        .await;
    xhr.assert_ok()
        .assert_header("X-Inertia", "true")
        .assert_json_path("component", "Dashboard")
        .assert_json_path("props.brand.name", "Stoke");

    Ok(())
}
