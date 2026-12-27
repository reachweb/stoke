//! Compile-verified integration smoke tests for `laravel-rust` v0.7.0 APIs and Stoke's
//! `src/compat/` adapters (`inertia`, `workflow`, `storage`, `ai`).

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use app::compat::ai::{AiCapability, ai_provider_supports_capability};
use app::compat::inertia::{
    FieldError, back_with_field_errors, live_on_event, live_on_private, normalize_field_path,
    render_cp, to_inertia_errors, to_invalid_input,
};
use app::compat::storage::{LaravelStorageDisk, LocalFsDisk, StokeDisk};
use app::compat::workflow::{
    WorkflowController, WorkflowRunStatus, chrono_to_jiff, jiff_to_chrono, review_token,
};
use chrono::{TimeZone, Utc};
use laravel::Application;
use laravel::ai;
use laravel::auth::{
    Auth, Authenticatable, Authenticate, Authenticated, RequestGuard, UserProvider,
};
use laravel::broadcast::{self, Channel};
use laravel::console::{Console, clap};
use laravel::event::Event;
use laravel::hash::{Password, PasswordHash};
use laravel::http::{Json, Method, Middleware, Next, Request, Response};
use laravel::inertia::{self, AssertablePage, HttpResponse, Inertia, Page, Props, RootPage, props};
use laravel::lang;
use laravel::queue::{self, Queueable};
use laravel::routing::Params;
use laravel::storage::{self, TooLarge};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel::validation::Valid;
use laravel::view::Html;
use laravel::workflow::{self, Run, Status, workflow};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Shared test fixtures (middleware, auth, events, inputs, console, workflows)
// ---------------------------------------------------------------------------

struct HeaderTagMiddleware(&'static str);

impl Middleware for HeaderTagMiddleware {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let mut response = next.run(request).await;
        response.headers_mut().insert(
            laravel::http::header::HeaderName::from_static("x-stoke-group"),
            laravel::http::header::HeaderValue::from_static(self.0),
        );
        Ok(response)
    }
}

struct SmokeInertiaMiddleware;

impl inertia::Middleware for SmokeInertiaMiddleware {
    fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
        Ok(Html::raw(format!(
            "<!doctype html><html><head>{}</head><body>{}</body></html>",
            page.head(),
            page.body()
        )))
    }

    fn version(&self) -> Option<String> {
        Some("smoke-v1".to_owned())
    }

    async fn share(&self, _request: &Request) -> laravel::Result<Props> {
        Ok(props! {
            cms => "Stoke",
        })
    }
}

#[derive(Clone, Debug, Serialize)]
struct SmokeUser {
    id: i64,
    email: String,
    name: String,
    #[serde(skip)]
    password: Option<PasswordHash>,
}

impl Authenticatable for SmokeUser {
    type Id = i64;

    fn auth_id(&self) -> i64 {
        self.id
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        self.password.as_ref()
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

struct SmokeUsers;

impl UserProvider for SmokeUsers {
    type User = SmokeUser;

    async fn find(&self, id: &i64) -> laravel::Result<Option<SmokeUser>> {
        if *id == 7 {
            let password = laravel::hash::make("smoke-pass-2026").await?;
            Ok(Some(SmokeUser {
                id: 7,
                email: "editor@stoke.test".to_owned(),
                name: "Ada Editor".to_owned(),
                password: Some(password),
            }))
        } else {
            Ok(None)
        }
    }

    async fn find_for_login(&self, login: &str) -> laravel::Result<Option<SmokeUser>> {
        if login == "editor@stoke.test" {
            self.find(&7).await
        } else {
            Ok(None)
        }
    }

    async fn update_password(
        &self,
        _user: &SmokeUser,
        _password: &PasswordHash,
    ) -> laravel::Result<()> {
        Ok(())
    }

    async fn update_remember_token(&self, _user: &SmokeUser, _token: &str) -> laravel::Result<()> {
        Ok(())
    }
}

struct SmokeBearerGuard;

impl RequestGuard for SmokeBearerGuard {
    type User = SmokeUser;

    async fn user(&self, request: &mut Request) -> laravel::Result<Option<SmokeUser>> {
        if request.bearer_token() == Some("smoke-pat-secret") {
            Ok(Some(SmokeUser {
                id: 99,
                email: "mcp@stoke.test".to_owned(),
                name: "MCP Agent".to_owned(),
                password: None,
            }))
        } else {
            Ok(None)
        }
    }
}

#[derive(Event)]
#[event(broadcast(private = "cp.preview.{token}", name = "preview.updated", immediately,))]
struct SmokePreviewUpdated {
    pub token: String,
    pub version: u64,
    #[event(rename = "hasErrors")]
    pub has_errors: bool,
    #[event(skip)]
    #[allow(dead_code)]
    pub internal_note: String,
}

#[laravel::input]
#[validate(anyone)]
struct SmokeEntryInput {
    #[validate(required, min_length(3), max_length(120))]
    pub title: String,
    #[transform(lowercase)]
    #[validate(required, email)]
    pub author_email: String,
}

#[derive(clap::Parser)]
#[command(name = "smoke:validate")]
struct SmokeValidateCommand {
    /// Emit strict mode flag in stdout JSON.
    #[arg(long)]
    strict: bool,
}

#[laravel::console::command]
impl SmokeValidateCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        console.info("Validating Stoke workspace...");
        console.line(format!("{{\"valid\":true,\"strict\":{}}}", self.strict));
        Ok(0)
    }
}

#[derive(Debug, clap::Parser)]
#[command(name = "smoke:isolated")]
struct SmokeIsolatedCommand;

#[laravel::console::command(isolated, isolated_for = 5.minutes(), isolated_exit_code = 1)]
impl SmokeIsolatedCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        console.line("isolated-ok");
        Ok(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum SmokeDecision {
    Approved,
    Rejected { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SmokeApprovalOutcome {
    review_id: i64,
    published: bool,
}

#[derive(Queueable)]
struct SmokeEditorialWorkflow {
    pub review_id: i64,
}

#[workflow(name = "smoke.editorial_approval")]
impl SmokeEditorialWorkflow {
    async fn handle(self, run: &Run) -> laravel::Result<SmokeApprovalOutcome> {
        let notified: bool = run
            .step("notify reviewers", async { Ok::<_, laravel::Error>(true) })
            .tries(3)
            .await?;

        assert!(notified);

        run.sleep(1.hours()).named("review grace window").await?;

        let decision = run
            .wait_for(review_token::<SmokeDecision>(self.review_id))
            .timeout(7.days())
            .await?;

        let published = matches!(decision, Some(SmokeDecision::Approved));

        Ok(SmokeApprovalOutcome {
            review_id: self.review_id,
            published,
        })
    }
}

#[derive(Debug, Clone, Queueable)]
struct SmokeUniqueJob {
    pub key: String,
}

#[laravel::queue::job(unique_for = 5.minutes())]
impl SmokeUniqueJob {
    fn unique_id(&self) -> &str {
        &self.key
    }

    async fn handle(self) -> laravel::Result<()> {
        Ok(())
    }
}

#[laravel::input]
#[validate(anyone)]
struct StatelessValidateBody {
    #[validate(required, email)]
    email: String,
    #[validate(required)]
    password: Password,
}

// ---------------------------------------------------------------------------
// Custom isolated test Application factory
// ---------------------------------------------------------------------------

fn smoke_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_services(|services| {
            services.instance(SmokeUsers);
            services.instance(SmokeBearerGuard);
        })
        .with_auth(|auth, _| {
            auth.session::<SmokeUsers>();
        })
        .with_commands(|commands, _| {
            commands.add::<SmokeValidateCommand>();
        })
        .with_routing(|routing, _| {
            // Stateless routes (zero session / zero CSRF / zero Inertia overhead):
            // mirrors Stoke's `/mcp`, `/img/{*path}`, and public zero-JS fallback.
            routing.routes(|route| {
                route.on(
                    &[Method::GET, Method::POST, Method::DELETE],
                    "/mcp",
                    async |req: Request| {
                        Json(json!({
                            "transport": "streamable-http",
                            "method": req.method().as_str(),
                        }))
                    },
                );

                route.get("/img/{*path}", async |Params(path): Params<String>| {
                    Json(json!({ "asset": path }))
                });

                route
                    .middleware(Authenticate::via::<SmokeBearerGuard>())
                    .group(|route| {
                        route.get(
                            "/mcp/whoami",
                            async |Authenticated(user): Authenticated<SmokeUser>| {
                                Json(json!({ "id": user.id, "name": user.name }))
                            },
                        );
                    });

                // Stateless `Auth::validate` without session middleware (`laravel-rust v0.5.0`).
                route.post(
                    "/stateless/validate",
                    async |auth: Auth<SmokeUser>,
                           Valid(body): Valid<StatelessValidateBody>|
                           -> laravel::Result<Json<serde_json::Value>> {
                        let matched = auth.validate(&body.email, &body.password).await?;
                        Ok(Json(json!({
                            "valid": matched.is_some(),
                            "id": matched.map(|user| user.id),
                        })))
                    },
                );

                route.fallback(async |req: Request| {
                    Json(json!({
                        "fallback": true,
                        "path": req.path(),
                    }))
                });
            });

            // Web routes with sessions, CSRF, auth, validation, and CP-scoped Inertia middleware.
            routing.web(|route| {
                route.post(
                    "/entries/valid-extractor",
                    async |Valid(input): Valid<SmokeEntryInput>| {
                        Json(json!({
                            "title": input.title,
                            "author_email": input.author_email,
                        }))
                    },
                );

                route.post("/entries/request-validate", async |request: Request| {
                    let input = request.validate::<SmokeEntryInput>().await?;
                    Ok::<_, laravel::Error>(Json(json!({
                        "title": input.title,
                        "author_email": input.author_email,
                    })))
                });

                route.get(
                    "/auth/me",
                    async |Authenticated(user): Authenticated<SmokeUser>| {
                        Json(json!({ "id": user.id, "email": user.email }))
                    },
                );

                route
                    .prefix("/cp")
                    .middleware(HeaderTagMiddleware("cp"))
                    .middleware(inertia::middleware(SmokeInertiaMiddleware))
                    .group(|route| {
                        route.get("/dashboard", async || -> laravel::Result<Page> {
                            let event = SmokePreviewUpdated {
                                token: "tok-1".to_owned(),
                                version: 3,
                                has_errors: false,
                                internal_note: "hidden".to_owned(),
                            };

                            let live_activity = live_on_private::<SmokePreviewUpdated>(
                                inertia::defer(async move || vec!["saved", "published"]),
                                "cp.preview.global",
                            )?;

                            let live_preview =
                                live_on_event(inertia::lazy(async move || "v3"), &event)?;

                            let raw_live =
                                inertia::defer(async move || 42_u32).live(inertia::on_channel::<
                                    SmokePreviewUpdated,
                                >(
                                    Channel::private("cp.metrics")?,
                                ));

                            Ok(render_cp(
                                "cp/Dashboard",
                                props! {
                                    title => "Control Panel",
                                    activity => live_activity,
                                    previewVersion => live_preview,
                                    metrics => raw_live,
                                },
                            ))
                        });

                        route.post(
                            "/entries/validate-blueprint",
                            async |inertia: Inertia| -> HttpResponse {
                                let diagnostics = vec![
                                    FieldError::new(
                                        "data.blocks[1].cta_url",
                                        "Must be a valid URL.",
                                    ),
                                    FieldError::new("slug", "Already exists in collection."),
                                ];
                                back_with_field_errors(&inertia, &diagnostics)
                            },
                        );

                        route.post(
                            "/entries/invalid-input",
                            async || -> laravel::Result<&'static str> {
                                let diagnostics = vec![FieldError::new(
                                    "data.blocks[0].heading",
                                    "Heading is required.",
                                )];
                                Err(to_invalid_input(&diagnostics, None).into())
                            },
                        );
                    });
            });
        })
        .create()
}

// ---------------------------------------------------------------------------
// 1. Routing, Wildcards, Route Groups, Middleware & Stateless `/mcp` (No CSRF)
// ---------------------------------------------------------------------------

#[laravel::test(app = smoke_app)]
async fn routing_fallback_wildcard_groups_and_stateless_routes(app: Application) {
    // Wildcard catch-all `{*path}` captures multi-segment asset paths.
    app.get("/img/2026/hero/banner.webp")
        .await
        .assert_ok()
        .assert_json(json!({ "asset": "2026/hero/banner.webp" }));

    // Stateless `routing.routes(...)` accepts POST / DELETE with no session/CSRF token.
    app.post("/mcp").await.assert_ok().assert_json(json!({
        "transport": "streamable-http",
        "method": "POST",
    }));

    app.delete("/mcp").await.assert_ok().assert_json(json!({
        "transport": "streamable-http",
        "method": "DELETE",
    }));

    // Unmatched public paths resolve via `Router::fallback`.
    app.get("/blog/2026/hello-stoke")
        .await
        .assert_ok()
        .assert_json(json!({
            "fallback": true,
            "path": "/blog/2026/hello-stoke",
        }));
}

// ---------------------------------------------------------------------------
// 2. Inertia.js v3 + `compat::inertia` (render_cp, defer, live props, errors)
// ---------------------------------------------------------------------------

#[laravel::test]
fn inertia_compat_normalizes_bracketed_paths_and_builds_error_bags() {
    assert_eq!(
        normalize_field_path("data.blocks[1].cta_url"),
        "data.blocks.1.cta_url"
    );
    assert_eq!(
        normalize_field_path("blocks[0][2].label"),
        "blocks.0.2.label"
    );
    assert_eq!(normalize_field_path("[0].title"), "0.title");
    assert_eq!(normalize_field_path("items[0]"), "items.0");
    assert_eq!(
        normalize_field_path("data.blocks.[1].cta_url"),
        "data.blocks.1.cta_url"
    );
    assert_eq!(normalize_field_path("slug"), "slug");
    assert_eq!(normalize_field_path("blocks[0]label"), "blocks.0.label");
    assert_eq!(normalize_field_path("blocks['cta']"), "blocks.cta");
    assert_eq!(
        normalize_field_path("blocks[\"cta\"].title"),
        "blocks.cta.title"
    );
    assert_eq!(
        normalize_field_path("blocks['cta']label"),
        "blocks.cta.label"
    );
    assert_eq!(normalize_field_path("   "), "");
    assert_eq!(normalize_field_path("[]"), "");

    let diagnostics = vec![
        FieldError::new("data.blocks[1].cta_url", "Must be a valid URL."),
        FieldError::new("data.blocks[1].cta_url", "Must use HTTPS."),
        FieldError::new("slug", "Already taken."),
        FieldError::new("   ", "Should be skipped."),
        FieldError::new("[]", "Also skipped."),
    ];

    let inertia_errors = to_inertia_errors(&diagnostics);
    assert_eq!(
        inertia_errors.first("data.blocks.1.cta_url"),
        Some("Must be a valid URL.")
    );
    assert_eq!(inertia_errors.get("data.blocks.1.cta_url").len(), 2);
    assert_eq!(inertia_errors.first("slug"), Some("Already taken."));
    assert!(inertia_errors.first("").is_none());

    let invalid = to_invalid_input(&diagnostics, Some("entryForm"));
    assert_eq!(invalid.form(), "entryForm");
    assert_eq!(invalid.errors().len(), 2);
    assert_eq!(
        invalid.errors()["data.blocks.1.cta_url"],
        ["Must be a valid URL.", "Must use HTTPS."]
    );
    assert_eq!(invalid.errors()["slug"], ["Already taken."]);
    assert!(!invalid.errors().contains_key(""));
}

#[laravel::test(app = smoke_app)]
async fn inertia_cp_render_deferred_live_props_and_error_flashing(app: Application) {
    // Request CP dashboard as an Inertia JSON visit so we inspect the PageObject directly
    // without requiring `resources/js/pages/cp/Dashboard.tsx` to exist yet (T0.6).
    let response = app
        .get("/cp/dashboard")
        .header("X-Inertia", "true")
        .header("X-Inertia-Version", "smoke-v1")
        .await;

    response
        .assert_ok()
        .assert_header("x-stoke-group", "cp")
        .assert_header("x-inertia", "true");

    let page = AssertablePage::from_body(&response.text());
    assert_eq!(page.page().component, "cp/Dashboard");
    page.equals("cms", "Stoke")
        .equals("title", "Control Panel")
        .equals("previewVersion", "v3")
        .missing("activity")
        .missing("metrics")
        .deferred("default", &["activity", "metrics"]);

    // Verify strongly-typed live-prop listener metadata (`liveProps` in Inertia JSON).
    let live_props = &page.page().metadata.live_props;
    assert_eq!(
        live_props
            .get("activity")
            .expect("activity should have live listener")
            .listeners[0]
            .channel
            .name,
        "cp.preview.global"
    );
    assert_eq!(
        live_props
            .get("previewVersion")
            .expect("previewVersion should have live listener")
            .listeners[0]
            .channel
            .name,
        "cp.preview.tok-1"
    );
    assert_eq!(
        live_props
            .get("metrics")
            .expect("metrics should have live listener")
            .listeners[0]
            .events,
        vec!["preview.updated".to_owned()]
    );

    // Partial reload requesting deferred props resolves them cleanly.
    let deferred_response = app
        .get("/cp/dashboard")
        .header("X-Inertia", "true")
        .header("X-Inertia-Version", "smoke-v1")
        .header("X-Inertia-Partial-Component", "cp/Dashboard")
        .header("X-Inertia-Partial-Data", "activity,metrics")
        .await;

    deferred_response.assert_ok();
    let deferred_page = AssertablePage::from_body(&deferred_response.text());
    deferred_page
        .equals("activity", json!(["saved", "published"]))
        .equals("metrics", 42);

    // `back_with_field_errors` redirects back and flashes normalized dot-notation errors into Inertia.
    let back = app
        .post("/cp/entries/validate-blueprint")
        .from("/cp/dashboard")
        .header("X-Inertia", "true")
        .header("X-Inertia-Version", "smoke-v1")
        .await;

    back.assert_redirect_to("/cp/dashboard");

    let after_redirect = app
        .get("/cp/dashboard")
        .with_cookies_from(&back)
        .header("X-Inertia", "true")
        .header("X-Inertia-Version", "smoke-v1")
        .await;

    after_redirect.assert_ok();
    let error_page = AssertablePage::from_body(&after_redirect.text());
    error_page.equals("errors.slug", "Already exists in collection.");
    // Inertia stores dotted field paths as flat keys inside `props.errors` (matching React `useForm`).
    assert_eq!(
        error_page.page().props["errors"]["data.blocks.1.cta_url"],
        "Must be a valid URL."
    );

    // `to_invalid_input` returns 422 JSON for JSON requests with normalized dot-notation keys.
    let invalid_resp = app
        .post("/cp/entries/invalid-input")
        .header("Accept", "application/json")
        .await;
    invalid_resp.assert_unprocessable();
    let invalid_json: serde_json::Value = invalid_resp.json();
    assert_eq!(
        invalid_json["errors"]["data.blocks.0.heading"][0],
        "Heading is required."
    );
}

// ---------------------------------------------------------------------------
// 3. Validation (`#[laravel::input]`, `Valid<T>`, `request.validate::<T>()`)
// ---------------------------------------------------------------------------

#[laravel::test(app = smoke_app)]
async fn validation_extractors_and_error_responses(app: Application) {
    // Valid payload via `Valid<T>` extractor (also verifies automatic trimming + #[transform(lowercase)]).
    app.post("/entries/valid-extractor")
        .json(json!({
            "title": "  Launch Stoke CMS  ",
            "author_email": "ADA@STOKE.TEST",
        }))
        .await
        .assert_ok()
        .assert_json(json!({
            "title": "Launch Stoke CMS",
            "author_email": "ada@stoke.test",
        }));

    // Invalid payload via `Valid<T>` returns 422 JSON with field errors.
    app.post("/entries/valid-extractor")
        .json(json!({
            "title": "Hi",
            "author_email": "not-an-email",
        }))
        .await
        .assert_unprocessable()
        .assert_invalid(&["title", "author_email"]);

    // Valid payload via `request.validate::<T>()`.
    app.post("/entries/request-validate")
        .json(json!({
            "title": "Rust Architecture",
            "author_email": "USER@STOKE.TEST",
        }))
        .await
        .assert_ok()
        .assert_json(json!({
            "title": "Rust Architecture",
            "author_email": "user@stoke.test",
        }));

    // Missing required fields via `request.validate::<T>()` returns 422.
    app.post("/entries/request-validate")
        .json(json!({}))
        .await
        .assert_unprocessable()
        .assert_invalid(&["title", "author_email"]);
}

// ---------------------------------------------------------------------------
// 4. Authentication (`Authenticated<User>`, `acting_as`, stateless `RequestGuard`)
// ---------------------------------------------------------------------------

#[laravel::test(app = smoke_app)]
async fn authentication_guest_rejection_and_acting_as(app: Application) {
    // Session-backed route rejects guests with 401 when no login page is registered.
    app.get("/auth/me")
        .header("Accept", "application/json")
        .await
        .assert_unauthorized();

    // `acting_as(&user)` authenticates the request for `Authenticated<SmokeUser>`.
    let user = SmokeUser {
        id: 7,
        email: "editor@stoke.test".to_owned(),
        name: "Ada Editor".to_owned(),
        password: None,
    };

    app.get("/auth/me")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json(json!({
            "id": 7,
            "email": "editor@stoke.test",
        }));

    // Stateless `RequestGuard` (`Authenticate::via::<SmokeBearerGuard>()`) rejects missing/bad tokens
    // and accepts a valid bearer token.
    app.get("/mcp/whoami")
        .header("Accept", "application/json")
        .await
        .assert_unauthorized();

    app.get("/mcp/whoami")
        .token("wrong-token")
        .header("Accept", "application/json")
        .await
        .assert_unauthorized();

    app.get("/mcp/whoami")
        .token("smoke-pat-secret")
        .await
        .assert_ok()
        .assert_json(json!({
            "id": 99,
            "name": "MCP Agent",
        }));
}

// ---------------------------------------------------------------------------
// 5. Console Commands (`#[laravel::console::command]`, stdout vs stderr)
// ---------------------------------------------------------------------------

#[laravel::test(app = smoke_app)]
async fn console_command_execution_and_stream_separation(app: Application) {
    app.command("smoke:validate --strict")
        .await
        .assert_successful()
        .assert_output_contains("{\"valid\":true,\"strict\":true}")
        .assert_error_output_contains("Validating Stoke workspace...");
}

// ---------------------------------------------------------------------------
// 6. Storage (`storage::fake`, `LaravelStorageDisk`, >8 MiB limit, `LocalFsDisk`)
// ---------------------------------------------------------------------------

#[laravel::test(app = smoke_app)]
async fn laravel_storage_disk_adapter_and_large_file_limit(
    _app: Application,
) -> laravel::Result<()> {
    let fake_public = storage::fake("public")?;
    let disk: Arc<dyn StokeDisk> = Arc::new(LaravelStorageDisk::new("public"));

    assert!(!disk.exists("media/hello.txt").await?);
    assert!(disk.get_bytes("media/hello.txt", 1024).await?.is_none());
    assert!(disk.metadata("media/hello.txt").await?.is_none());

    disk.put("media/hello.txt", b"hello stoke".to_vec()).await?;
    disk.put("media/nested/photo.png", vec![0x89, b'P', b'N', b'G'])
        .await?;

    fake_public.assert_exists("media/hello.txt").await;
    assert!(disk.exists("media/hello.txt").await?);

    let bytes = disk
        .get_bytes("media/hello.txt", 1024)
        .await?
        .expect("file should exist");
    assert_eq!(bytes.as_ref(), b"hello stoke");

    let meta = disk
        .metadata("media/hello.txt")
        .await?
        .expect("metadata should exist");
    assert_eq!(meta.size, 11);

    let direct_files = disk.list_files("media", false).await?;
    assert_eq!(direct_files, vec!["media/hello.txt".to_owned()]);

    let all_files = disk.list_files("media", true).await?;
    assert_eq!(
        all_files,
        vec![
            "media/hello.txt".to_owned(),
            "media/nested/photo.png".to_owned(),
        ]
    );

    let url = disk.public_url("media/hello.txt").await?;
    assert!(url.ends_with("/media/hello.txt"), "unexpected url: {url}");

    // Verify the 8 MiB `Disk::get()` cap vs `LaravelStorageDisk::get_bytes(..., 16 MiB)`.
    let over_8_mib = vec![b'x'; 8 * 1024 * 1024 + 1024];
    disk.put("media/large.bin", over_8_mib.clone()).await?;

    let raw_err = storage::disk("public")?
        .get("media/large.bin")
        .await
        .expect_err("raw Disk::get() must reject files > 8 MiB");
    assert!(
        raw_err.is::<TooLarge>(),
        "expected TooLarge error, got: {raw_err}"
    );

    let read_back = disk
        .get_bytes("media/large.bin", 16 * 1024 * 1024)
        .await?
        .expect("get_bytes with higher limit must succeed");
    assert_eq!(read_back.len(), over_8_mib.len());

    disk.delete("media/hello.txt").await?;
    assert!(!disk.exists("media/hello.txt").await?);
    // Deleting a missing path succeeds cleanly.
    disk.delete("media/hello.txt").await?;

    Ok(())
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("stoke-smoke-{label}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[laravel::test]
async fn local_fs_disk_works_without_application_context_and_blocks_traversal()
-> laravel::Result<()> {
    // Note: No `app: Application` argument -> no booted `laravel::context::Context`!
    let temp = TempDirGuard::new("local-fs-disk");
    let disk: Arc<dyn StokeDisk> = Arc::new(LocalFsDisk::new(&temp.0).with_url_prefix("/media"));

    // Missing file behavior
    assert!(!disk.exists("docs/readme.md").await?);
    assert!(disk.get_bytes("docs/readme.md", 1024).await?.is_none());
    assert!(disk.metadata("docs/readme.md").await?.is_none());
    assert!(disk.list_files("nonexistent", true).await?.is_empty());

    // Put, read, metadata, list, public_url, delete
    disk.put("docs/readme.md", b"# Stoke".to_vec()).await?;
    disk.put("docs/sub/hero.webp", vec![1, 2, 3, 4]).await?;

    assert!(disk.exists("docs/readme.md").await?);
    let data = disk
        .get_bytes("docs/readme.md", 1024)
        .await?
        .expect("readme should exist");
    assert_eq!(data.as_ref(), b"# Stoke");

    // Enforces `max_bytes` limit
    assert!(disk.get_bytes("docs/readme.md", 3).await.is_err());

    let meta = disk
        .metadata("docs/sub/hero.webp")
        .await?
        .expect("metadata should exist");
    assert_eq!(meta.size, 4);
    assert_eq!(meta.content_type.as_deref(), Some("image/webp"));

    assert_eq!(
        disk.list_files("docs", false).await?,
        vec!["docs/readme.md".to_owned()]
    );
    assert_eq!(
        disk.list_files("docs", true).await?,
        vec!["docs/readme.md".to_owned(), "docs/sub/hero.webp".to_owned(),]
    );
    assert_eq!(
        disk.public_url("docs/sub/hero.webp").await?,
        "/media/docs/sub/hero.webp"
    );

    // Path traversal & invalid path rejection
    for bad in [
        "../escape.txt",
        "docs/../../escape.txt",
        "/etc/passwd",
        r"docs\win.txt",
        "",
        ".laravel-storage-temp",
        ".stoke-tmp-1",
        ".tmp.01JFM000000000000000000001",
    ] {
        assert!(
            disk.put(bad, b"nope".to_vec()).await.is_err(),
            "put should reject invalid path `{bad}`"
        );
        assert!(
            disk.get_bytes(bad, 1024).await.is_err(),
            "get_bytes should reject invalid path `{bad}`"
        );
    }

    // Root listing (`""`) works and returns sorted relative paths.
    assert_eq!(
        disk.list_files("", true).await?,
        vec!["docs/readme.md".to_owned(), "docs/sub/hero.webp".to_owned(),]
    );

    // Percent-encoding for special characters in `public_url`.
    assert_eq!(
        disk.public_url("docs/hero #1 (final).png").await?,
        "/media/docs/hero%20%231%20%28final%29.png"
    );
    assert_eq!(
        disk.public_url("docs/100% done?v=2.png").await?,
        "/media/docs/100%25%20done%3Fv%3D2.png"
    );

    // Oversized file rejected by `get_bytes` capped reader; exact boundary succeeds.
    let payload = vec![b'a'; 4096];
    disk.put("docs/big.bin", payload.clone()).await?;
    assert!(disk.get_bytes("docs/big.bin", 4095).await.is_err());
    let exact = disk
        .get_bytes("docs/big.bin", 4096)
        .await?
        .expect("exact max_bytes read should succeed");
    assert_eq!(exact.len(), 4096);

    // Nonexistent root returns empty/missing cleanly on reads and creates root on `put`.
    let missing_root = temp.0.join("not-created-yet");
    let lazy_disk = LocalFsDisk::new(&missing_root).with_url_prefix("/assets");
    assert!(!lazy_disk.exists("hello.txt").await?);
    assert!(lazy_disk.get_bytes("hello.txt", 1024).await?.is_none());
    assert!(lazy_disk.metadata("hello.txt").await?.is_none());
    assert!(lazy_disk.list_files("", true).await?.is_empty());
    lazy_disk.delete("hello.txt").await?;
    assert_eq!(
        lazy_disk.public_url("hero #1 (final).png").await?,
        "/assets/hero%20%231%20%28final%29.png"
    );
    lazy_disk.put("hello.txt", b"created".to_vec()).await?;
    assert!(lazy_disk.exists("hello.txt").await?);

    // Reject dangling symlinks escaping the disk root (via `stoke_core::fs::SafePath`).
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = TempDirGuard::new("local-fs-outside");
        let dangling_target = outside.0.join("never-created-secret.txt");
        let dangling_link = temp.0.join("dangling.txt");
        symlink(&dangling_target, &dangling_link)?;

        assert!(
            disk.put("dangling.txt", b"escape".to_vec()).await.is_err(),
            "put must reject dangling symlink escaping root"
        );
        assert!(
            disk.get_bytes("dangling.txt", 1024).await.is_err(),
            "get_bytes must reject dangling symlink escaping root"
        );
        assert!(
            !dangling_target.exists(),
            "dangling symlink target outside root must never be created"
        );
    }

    disk.delete("docs/readme.md").await?;
    assert!(!disk.exists("docs/readme.md").await?);
    disk.delete("docs/readme.md").await?;

    Ok(())
}

// ---------------------------------------------------------------------------
// 7. Broadcasting (`#[derive(Event)]` + `immediately` + `broadcast::fake()`)
// ---------------------------------------------------------------------------

#[laravel::test(app = smoke_app)]
async fn broadcast_immediate_private_event_verified_with_fake(
    _app: Application,
) -> laravel::Result<()> {
    let broadcasts = broadcast::fake();

    broadcast::event(SmokePreviewUpdated {
        token: "abc123".to_owned(),
        version: 4,
        has_errors: false,
        internal_note: "not-serialized".to_owned(),
    })
    .await?;

    broadcasts.assert_broadcasted::<SmokePreviewUpdated>();
    broadcasts.assert_broadcasted_where::<SmokePreviewUpdated>(|sent| {
        sent.name == "preview.updated"
            && !sent.queued
            && sent.channels == vec!["private-cp.preview.abc123".to_owned()]
            && sent.payload["token"] == "abc123"
            && sent.payload["version"] == 4
            && sent.payload["hasErrors"] == false
            && sent.payload.get("internal_note").is_none()
    });

    Ok(())
}

// ---------------------------------------------------------------------------
// 8. Durable Workflows (`#[derive(Queueable)]`, `#[workflow]`, `compat::workflow`)
// ---------------------------------------------------------------------------

#[laravel::test]
fn workflow_status_mapping_and_chrono_jiff_roundtrip() -> laravel::Result<()> {
    assert_eq!(
        WorkflowRunStatus::from(Status::Pending),
        WorkflowRunStatus::Pending
    );
    assert_eq!(
        WorkflowRunStatus::from(Status::Running),
        WorkflowRunStatus::Running
    );
    assert_eq!(
        WorkflowRunStatus::from(Status::Waiting),
        WorkflowRunStatus::Waiting
    );
    assert_eq!(
        WorkflowRunStatus::from(Status::Completed),
        WorkflowRunStatus::Completed
    );
    assert_eq!(
        WorkflowRunStatus::from(Status::Failed),
        WorkflowRunStatus::Failed
    );
    assert_eq!(
        WorkflowRunStatus::from(Status::Cancelled),
        WorkflowRunStatus::Cancelled
    );

    assert_eq!(
        <WorkflowRunStatus as laravel::Enum>::VARIANTS,
        &[
            WorkflowRunStatus::Pending,
            WorkflowRunStatus::Running,
            WorkflowRunStatus::Waiting,
            WorkflowRunStatus::Completed,
            WorkflowRunStatus::Failed,
            WorkflowRunStatus::Cancelled,
            WorkflowRunStatus::Unknown,
        ]
    );
    for &variant in <WorkflowRunStatus as laravel::Enum>::VARIANTS {
        let json = serde_json::to_string(&variant)?;
        assert_eq!(json, format!("\"{}\"", variant.as_str()));
        let decoded: WorkflowRunStatus = serde_json::from_str(&json)?;
        assert_eq!(decoded, variant);
    }

    assert!(!WorkflowRunStatus::Waiting.is_terminal());
    assert!(WorkflowRunStatus::Completed.is_terminal());
    assert!(WorkflowRunStatus::Cancelled.is_terminal());

    let modern = Utc.with_ymd_and_hms(2026, 12, 3, 10, 30, 45).unwrap()
        + chrono::Duration::nanoseconds(123_456_789);
    let ts = chrono_to_jiff(modern)?;
    assert_eq!(jiff_to_chrono(ts)?, modern);

    let pre_epoch = Utc.with_ymd_and_hms(1969, 12, 31, 23, 59, 59).unwrap()
        + chrono::Duration::nanoseconds(500_000_000);
    let pre_ts = chrono_to_jiff(pre_epoch)?;
    assert_eq!(jiff_to_chrono(pre_ts)?, pre_epoch);

    Ok(())
}

#[laravel::test(app = smoke_app)]
async fn workflow_fake_records_started_runs(_app: Application) -> laravel::Result<()> {
    let workflows = workflow::fake();

    SmokeEditorialWorkflow { review_id: 101 }.start().await?;

    workflows.assert_started::<SmokeEditorialWorkflow>();
    workflows.assert_started_where::<SmokeEditorialWorkflow>(|wf| wf.review_id == 101);

    Ok(())
}

#[laravel::test(app = smoke_app)]
async fn workflow_step_sleep_wait_resume_and_cancel_via_compat_controller(
    app: Application,
) -> laravel::Result<()> {
    // 1. Run full lifecycle: step -> sleep -> wait_for -> resume_typed -> completed
    let token = review_token::<SmokeDecision>(42);
    let run = app.workflow(SmokeEditorialWorkflow { review_id: 42 }).await;

    run.assert_step_ran("notify reviewers").assert_sleeping();
    assert_eq!(
        WorkflowController::status(run.id()).await?,
        Some(WorkflowRunStatus::Waiting)
    );

    // Advance past the 1-hour sleep so the workflow reaches `run.wait_for(...)`.
    app.travel(2.hours());
    run.advance().await.assert_waiting_for(&token);

    let waiting = WorkflowController::waiting_for(&token).await?;
    assert_eq!(waiting.map(|info| info.id()), Some(run.id()));

    // Deliver typed decision via `WorkflowController::resume_typed`, then advance the test run.
    let delivered = WorkflowController::resume_typed(token, SmokeDecision::Approved).await?;
    assert!(delivered);

    run.advance()
        .await
        .assert_completed_with(SmokeApprovalOutcome {
            review_id: 42,
            published: true,
        });
    assert_eq!(
        WorkflowController::status(run.id()).await?,
        Some(WorkflowRunStatus::Completed)
    );

    // 2. Verify external cancellation via `WorkflowController::cancel`.
    let cancel_token = review_token::<SmokeDecision>(99);
    let cancel_run = app.workflow(SmokeEditorialWorkflow { review_id: 99 }).await;
    app.travel(2.hours());
    cancel_run.advance().await.assert_waiting_for(&cancel_token);

    let cancelled = WorkflowController::cancel(cancel_run.id(), "withdrawn by author").await?;
    assert!(cancelled);
    assert_eq!(
        WorkflowController::status(cancel_run.id()).await?,
        Some(WorkflowRunStatus::Cancelled)
    );

    // Resuming a cancelled run's token reports `false` (NotFound).
    let after_cancel = WorkflowController::resume_typed(
        cancel_token,
        SmokeDecision::Rejected {
            reason: "too late".to_owned(),
        },
    )
    .await?;
    assert!(!after_cancel);

    // 3. Verify `WorkflowController::list_runs` and non-failed `WorkflowController::retry`.
    let completed_runs = WorkflowController::list_runs(
        app::compat::workflow::WorkflowRunFilter::new()
            .workflow("smoke.editorial_approval")
            .status(WorkflowRunStatus::Completed)
            .limit(10),
    )
    .await?;
    assert!(
        completed_runs
            .iter()
            .any(|item| item.id == run.id().to_string()),
        "expected completed run in WorkflowController::list_runs: {completed_runs:#?}"
    );
    assert!(
        !WorkflowController::retry(run.id()).await?,
        "completed run must not be retried"
    );
    assert_eq!(
        WorkflowController::retry_by_id_str("malformed-id").await?,
        None
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// 9. `laravel-rust v0.5.0` Smoke Coverage: `Option<JobId>`, `ip_network()`,
//    Stateless `Auth::validate`, `laravel::lang` + `lang:publish`, `laravel::ai::fake()`
// ---------------------------------------------------------------------------

#[laravel::test(app = smoke_app)]
async fn unique_job_dispatch_returns_option_job_id_none_when_absorbed(
    _app: Application,
) -> laravel::Result<()> {
    let fake = queue::fake();

    let first = SmokeUniqueJob {
        key: "deploy-site-a".to_owned(),
    }
    .dispatch()
    .await?;
    assert!(
        first.is_some(),
        "first unique dispatch must return Some(JobId)"
    );

    let duplicate = SmokeUniqueJob {
        key: "deploy-site-a".to_owned(),
    }
    .dispatch()
    .await?;
    assert!(
        duplicate.is_none(),
        "absorbed duplicate unique dispatch must return None"
    );

    let distinct = SmokeUniqueJob {
        key: "deploy-site-b".to_owned(),
    }
    .dispatch()
    .await?;
    assert!(
        distinct.is_some(),
        "distinct unique_id must acquire its own lock and return Some(JobId)"
    );

    fake.assert_pushed_times::<SmokeUniqueJob>(2);
    Ok(())
}

#[tokio::test]
async fn request_ip_network_buckets_ipv6_by_slash_64_and_preserves_ipv4() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_middleware(|middleware, _| {
            middleware
                .try_trust_proxies(["127.0.0.1"])
                .expect("valid trusted proxy");
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/net/ip", async |req: Request| {
                    Json(json!({
                        "ip": req.ip().to_string(),
                        "network": req.ip_network(),
                    }))
                });
            });
        })
        .create();

    app.get("/net/ip")
        .header("X-Forwarded-For", "203.0.113.5")
        .await
        .assert_ok()
        .assert_json(json!({
            "ip": "203.0.113.5",
            "network": "203.0.113.5",
        }));

    app.get("/net/ip")
        .header("X-Forwarded-For", "2001:db8:abcd:1:1111::1")
        .await
        .assert_ok()
        .assert_json(json!({
            "ip": "2001:db8:abcd:1:1111::1",
            "network": "2001:db8:abcd:1::/64",
        }));

    app.get("/net/ip")
        .header("X-Forwarded-For", "2001:db8:abcd:1:ffff::99")
        .await
        .assert_ok()
        .assert_json(json!({
            "ip": "2001:db8:abcd:1:ffff::99",
            "network": "2001:db8:abcd:1::/64",
        }));

    app.get("/net/ip")
        .header("X-Forwarded-For", "2001:db8:abcd:2::1")
        .await
        .assert_ok()
        .assert_json(json!({
            "ip": "2001:db8:abcd:2::1",
            "network": "2001:db8:abcd:2::/64",
        }));
}

#[laravel::test(app = smoke_app)]
async fn stateless_auth_validate_works_without_session_middleware(app: Application) {
    app.post("/stateless/validate")
        .json(json!({
            "email": "editor@stoke.test",
            "password": "smoke-pass-2026",
        }))
        .await
        .assert_ok()
        .assert_json(json!({
            "valid": true,
            "id": 7,
        }));

    app.post("/stateless/validate")
        .json(json!({
            "email": "editor@stoke.test",
            "password": "wrong-password",
        }))
        .await
        .assert_ok()
        .assert_json(json!({
            "valid": false,
            "id": null,
        }));
}

#[tokio::test]
async fn lang_translations_plural_rules_and_lang_publish_command() -> laravel::Result<()> {
    let dir = TempDirGuard::new("lang-smoke");
    let lang_dir = dir.0.join("lang");
    fs::create_dir_all(&lang_dir)?;
    fs::write(
        lang_dir.join("fr.json"),
        r#"{
    "Welcome, :name": "Bienvenue, :name",
    ":count articles": {
        "=0": "Aucun article",
        "one": ":count article",
        "other": ":count articles"
    }
}"#,
    )?;

    let app = Application::configure()
        .for_testing(&dir.0)
        .with_envs([("APP_LOCALE", "en"), ("APP_FALLBACK_LOCALE", "en")])
        .create();

    app.scope(async || {
        assert_eq!(lang::locale(), "en");
        assert_eq!(lang::get!("Welcome, :name", name = "Ada"), "Welcome, Ada");
        assert_eq!(
            lang::choice!(1, ":count article", ":count articles"),
            "1 article"
        );
        assert_eq!(
            lang::choice!(3, ":count article", ":count articles"),
            "3 articles"
        );

        lang::set_locale("fr");
        assert_eq!(lang::locale(), "fr");
        assert_eq!(lang::get!("Welcome, :name", name = "Ada"), "Bienvenue, Ada");
        assert_eq!(
            lang::choice!(0, ":count article", ":count articles"),
            "Aucun article"
        );
        assert_eq!(
            lang::choice!(1, ":count article", ":count articles"),
            "1 article"
        );
        assert_eq!(
            lang::choice!(5, ":count article", ":count articles"),
            "5 articles"
        );
    })
    .await;

    // Built-in `lang:publish` writes a valid JSON file under `<base_path>/lang/<locale>.json`.
    app.command("lang:publish es").await.assert_successful();
    let es_path = lang_dir.join("es.json");
    assert!(es_path.is_file(), "expected lang/es.json to be created");
    let parsed: serde_json::Value = serde_json::from_str(&fs::read_to_string(&es_path)?)?;
    assert!(parsed.is_object(), "lang/es.json must be a JSON object");
    assert!(
        parsed.get("The given data was invalid.").is_some(),
        "lang/es.json should include framework messages"
    );

    Ok(())
}

#[laravel::test(app = smoke_app)]
async fn ai_fake_answers_and_records_smoke_prompt(_app: Application) -> laravel::Result<()> {
    let fake = ai::fake()
        .reply::<ai::AnonymousAgent<String>>("Stoke AI SDK ready.")
        .prevent_stray_prompts();

    let reply = ai::prompt("Ping Stoke AI SDK").await?;
    assert_eq!(reply.output, "Stoke AI SDK ready.");

    fake.assert_prompted::<ai::AnonymousAgent<String>>(|p| p.text() == "Ping Stoke AI SDK");
    fake.assert_prompted_times::<ai::AnonymousAgent<String>>(1);
    Ok(())
}

// ---------------------------------------------------------------------------
// 10. `laravel-rust v0.6.0`–`v0.7.0` Smoke Coverage: `Ai::supports`,
//     `Disk::delete_many`, `Stream::on_error`, `trust_forwarded_headers`,
//     `App::asset_url`, and `isolated_for`
// ---------------------------------------------------------------------------

#[laravel::test(app = smoke_app)]
async fn v0_6_and_v0_7_ai_supports_delete_many_and_stream_on_error(
    _app: Application,
) -> laravel::Result<()> {
    // 1. `Ai::supports(name, Modality)` & `ai_provider_supports_capability` (`v0.6.0`).
    let ai_cfg = laravel::config::ai::Ai::default();
    assert!(ai_cfg.supports("openai", ai::Modality::Text));
    assert!(ai_cfg.supports("openai", ai::Modality::Image));
    assert!(!ai_cfg.supports("anthropic", ai::Modality::Image));
    assert!(ai_provider_supports_capability(
        &ai_cfg,
        "openai",
        AiCapability::Images
    ));
    assert!(!ai_provider_supports_capability(
        &ai_cfg,
        "anthropic",
        AiCapability::Images
    ));
    // Stock Ollama supports Image modality in Laravel (when `.model(...)` is passed) but has no
    // default `image_model`, so Stoke's readiness check keeps it false until configured.
    assert!(ai_cfg.supports("ollama", ai::Modality::Image));
    assert!(!ai_provider_supports_capability(
        &ai_cfg,
        "ollama",
        AiCapability::Images
    ));

    // 2. `LaravelStorageDisk::delete_many` -> `Disk::delete_many` (`v0.6.0`).
    let _fake_disk = storage::fake("public")?;
    let disk = LaravelStorageDisk::new("public");
    disk.put("batch/one.txt", b"1".to_vec()).await?;
    disk.put("batch/two.txt", b"2".to_vec()).await?;
    disk.delete_many(&[
        "batch/one.txt".to_owned(),
        "batch/two.txt".to_owned(),
        "batch/missing.txt".to_owned(),
    ])
    .await?;
    assert!(!disk.exists("batch/one.txt").await?);
    assert!(!disk.exists("batch/two.txt").await?);

    // 3. `Stream::on_error` fires on failed AI streams (`v0.6.0`).
    let _fake = ai::fake().prevent_stray_prompts();
    let saw_error = Arc::new(AtomicBool::new(false));
    let saw_error_hook = Arc::clone(&saw_error);
    let stream_res = ai::prompt("Unmatched prompt triggers stray-prompt error")
        .stream()
        .on_error(move |_err| async move {
            saw_error_hook.store(true, Ordering::SeqCst);
            Ok(())
        })
        .finish()
        .await;
    assert!(stream_res.is_err(), "stray prompt stream should fail");
    assert!(
        saw_error.load(Ordering::SeqCst),
        "Stream::on_error hook must run when a stream fails"
    );

    Ok(())
}

#[tokio::test]
async fn v0_6_and_v0_7_trust_forwarded_headers_asset_url_and_isolated_for() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("ASSET_URL", "https://cdn.stoke.test")
        .with_commands(|commands, _| {
            commands.add::<SmokeIsolatedCommand>();
        })
        .with_middleware(|middleware, _| {
            middleware
                .try_trust_proxies(["127.0.0.1"])
                .expect("valid trusted proxy");
            middleware.trust_forwarded_headers(["X-Forwarded-For", "X-Forwarded-Proto"]);
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/proxy-check", async |req: Request| {
                    Json(json!({
                        "ip": req.ip().to_string(),
                        "origin": req.origin(),
                        "asset_url": laravel::config().app.asset_url.clone(),
                    }))
                });
            });
        })
        .create();

    // `X-Forwarded-For` and `X-Forwarded-Proto` are honored, while untrusted `X-Forwarded-Host`
    // is stripped so the request's real `Host` header stays intact.
    app.get("/proxy-check")
        .header("Host", "cms.stoke.test")
        .header("X-Forwarded-For", "203.0.113.42")
        .header("X-Forwarded-Proto", "https")
        .header("X-Forwarded-Host", "evil.example.com")
        .await
        .assert_ok()
        .assert_json(json!({
            "ip": "203.0.113.42",
            "origin": "https://cms.stoke.test",
            "asset_url": "https://cdn.stoke.test",
        }));

    // `#[laravel::console::command(isolated, isolated_for = 5.minutes(), ...)]` executes cleanly.
    app.command("smoke:isolated")
        .await
        .assert_successful()
        .assert_output_contains("isolated-ok");
}
