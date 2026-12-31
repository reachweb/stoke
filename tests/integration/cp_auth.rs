//! Control Panel Authentication, First-Run Setup, CLI `user:create`, Shared Props & RBAC Tests (`T4.3`).

use app::models::{AuditLog, Role, User};
use laravel::Application;
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use serde_json::Value;

fn cp_auth_app() -> Application {
    app::testing::create()
}

// ---------------------------------------------------------------------------
// 1. Unauthenticated redirect, First-Run Setup & Fail-Closed Lockout Once Seeded
// ---------------------------------------------------------------------------

#[laravel::test(app = cp_auth_app)]
async fn unauthenticated_cp_redirects_to_login_and_empty_db_routes_to_first_run_setup(
    app: Application,
) -> laravel::Result<()> {
    // Guest hitting /cp redirects to /cp/login.
    let cp_resp = app.get("/cp").await;
    cp_resp.assert_redirect();
    let loc = cp_resp.header("location").expect("redirect location");
    assert!(
        loc.ends_with("/cp/login"),
        "expected redirect to /cp/login, got: {loc}"
    );

    // With zero users in DB, GET /cp/login redirects to /cp/setup.
    let login_resp = app.get("/cp/login").await;
    login_resp.assert_redirect();
    assert!(
        login_resp
            .header("location")
            .unwrap_or_default()
            .ends_with("/cp/setup")
    );

    // GET /cp/setup renders Auth/Setup cleanly and does NOT disclose internal nav/git metadata to guests.
    let setup_page = app.get("/cp/setup").await;
    setup_page.assert_ok();
    setup_page
        .assert_inertia()
        .component("Auth/Setup")
        .has_count("nav.collections", 0)
        .equals("nav.assetsCount", 0)
        .equals("nav.git.branch", "");

    // POST /cp/setup creates the first super-admin, signs them in, and redirects to /cp.
    let created_resp = app
        .post("/cp/setup")
        .form([
            ("name", "Theo Brennan"),
            ("email", "Theo@Fieldnotes.Dev"),
            ("password", "CalmStudioPass2026!"),
            ("password_confirmation", "CalmStudioPass2026!"),
        ])
        .await;
    created_resp.assert_redirect();
    assert!(
        created_resp
            .header("location")
            .unwrap_or_default()
            .ends_with("/cp")
    );
    created_resp.assert_authenticated();

    // Verify stored user is normalized lowercase email and super-admin.
    let admin = User::query()
        .filter(User::email.eq("theo@fieldnotes.dev"))
        .first()
        .await?
        .expect("super-admin created");
    assert!(admin.is_super_admin);
    assert_eq!(admin.name, "Theo Brennan");

    // Authenticated session cookie from setup accesses /cp Dashboard with full shared props
    // and receives the Inertia v3 flashed welcome message.
    let dash = app.get("/cp").with_cookies_from(&created_resp).await;
    dash.assert_ok();
    let inertia_page = dash.assert_inertia();
    inertia_page
        .component("Dashboard")
        .has_flash("success")
        .equals("brand.name", "Stoke")
        .equals("auth.user.email", "theo@fieldnotes.dev")
        .equals("auth.user.isSuperAdmin", true)
        .equals("auth.user.primaryRole", "Admin")
        .has("nav.collections")
        .has("nav.taxonomies")
        .has("nav.globals")
        .has("sites")
        .has("activeSite")
        .equals("activeSite.homeUrl", "/")
        .has("flash")
        .has("aiPendingCount")
        .missing("auth.user.password")
        .missing("auth.user.remember_token");

    // Fail-closed check: once a user exists, guests can NO LONGER view or submit /cp/setup.
    let setup_after = app.get("/cp/setup").await;
    setup_after.assert_redirect();
    assert!(
        setup_after
            .header("location")
            .unwrap_or_default()
            .ends_with("/cp/login")
    );

    let rogue_post = app
        .post("/cp/setup")
        .form([
            ("name", "Attacker"),
            ("email", "attacker@evil.test"),
            ("password", "AttackerPass2026!"),
            ("password_confirmation", "AttackerPass2026!"),
        ])
        .await;
    rogue_post.assert_redirect();
    assert!(
        User::query()
            .filter(User::email.eq("attacker@evil.test"))
            .first()
            .await?
            .is_none(),
        "second /cp/setup POST must never create an account"
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// 2. Login, Wrong-Password Lockout Feedback & Logout Session Clearing
// ---------------------------------------------------------------------------

#[laravel::test(app = cp_auth_app)]
async fn login_lockout_countdown_valid_session_and_logout(app: Application) -> laravel::Result<()> {
    let user = create!(User {
        name: "Theo Brennan",
        email: "theo@fieldnotes.dev",
        password: "CorrectHorseBattery2026!",
        is_super_admin: true,
    })
    .await?;

    // GET /cp/login renders Auth/Login once a user exists and hides internal nav/git metadata from guests.
    app.get("/cp/login")
        .await
        .assert_ok()
        .assert_inertia()
        .component("Auth/Login")
        .has_count("nav.collections", 0)
        .equals("nav.git.branch", "");

    // First failed password attempt flashes remaining-attempts countdown on `password`.
    let fail_1 = app
        .post("/cp/login")
        .from("/cp/login")
        .form([
            ("email", "theo@fieldnotes.dev"),
            ("password", "wrong-password-1"),
        ])
        .await;
    fail_1.assert_redirect().assert_guest();

    let login_after_fail = app
        .get("/cp/login")
        .with_cookies_from(&fail_1)
        .await;
    login_after_fail.assert_ok();
    let err_1 = login_after_fail
        .assert_inertia()
        .page()
        .props
        .get("errors")
        .and_then(|e| e.get("password"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    assert!(
        err_1.contains("4 attempts left before a 15-minute lockout"),
        "expected remaining-attempts message matching frame:z4z0csskqi, got: {err_1}"
    );

    // Exhaust remaining 4 attempts to trigger lockout on 6th attempt.
    for attempt in 2..=5 {
        let resp = app
            .post("/cp/login")
            .from("/cp/login")
            .form([
                ("email", "theo@fieldnotes.dev"),
                ("password", &format!("wrong-password-{attempt}")),
            ])
            .await;
        resp.assert_redirect().assert_guest();
    }

    // Even with the right password, locked-out client is rejected until lockout clears.
    let locked_resp = app
        .post("/cp/login")
        .from("/cp/login")
        .form([
            ("email", "theo@fieldnotes.dev"),
            ("password", "CorrectHorseBattery2026!"),
        ])
        .await;
    locked_resp.assert_redirect().assert_guest();
    let locked_page = app.get("/cp/login").with_cookies_from(&locked_resp).await;
    let locked_msg = locked_page
        .assert_inertia()
        .page()
        .props
        .get("errors")
        .and_then(|e| e.get("password"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    assert!(
        locked_msg.contains("Too many failed sign-in attempts"),
        "expected lockout error message, got: {locked_msg}"
    );

    // Travel forward 16 minutes -> lockout expires and valid login succeeds with session cookie.
    app.travel(laravel::time::ToSpan::minutes(16));

    let success = app
        .post("/cp/login")
        .form([
            ("email", "THEO@FIELDNOTES.DEV"),
            ("password", "CorrectHorseBattery2026!"),
            ("remember", "true"),
        ])
        .await;
    success
        .assert_redirect()
        .assert_authenticated_as(&user);

    // Authenticated GET /cp succeeds with the returned session cookie.
    let dash = app.get("/cp").with_cookies_from(&success).await;
    dash.assert_ok()
        .assert_inertia()
        .component("Dashboard")
        .equals("auth.user.email", "theo@fieldnotes.dev");

    // POST /cp/logout invalidates the session; subsequent GET /cp redirects to /cp/login.
    let logout_resp = app.post("/cp/logout").with_cookies_from(&success).await;
    logout_resp.assert_redirect();
    assert!(
        logout_resp
            .header("location")
            .unwrap_or_default()
            .ends_with("/cp/login")
    );

    let after_logout = app.get("/cp").with_cookies_from(&logout_resp).await;
    after_logout.assert_redirect();
    assert!(
        after_logout
            .header("location")
            .unwrap_or_default()
            .ends_with("/cp/login")
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// 3. RBAC `RequirePermission` Enforcement & 403 `Errors/Forbidden` Rendering
// ---------------------------------------------------------------------------

#[laravel::test(app = cp_auth_app)]
async fn rbac_middleware_enforces_403_for_non_privileged_roles_and_allows_permitted_roles(
    app: Application,
) -> laravel::Result<()> {
    let super_admin = create!(User {
        name: "Theo Brennan",
        email: "theo@fieldnotes.dev",
        password: "SuperAdminPassword2026!",
        is_super_admin: true,
    })
    .await?;

    let author = create!(User {
        name: "Sofia Marchetti",
        email: "sofia@fieldnotes.dev",
        password: "AuthorPassword2026!",
        is_super_admin: false,
    })
    .await?;

    let author_role = create!(Role {
        handle: "author",
        title: "Author",
        permissions: json!(["entries.view", "entries.edit:articles"]),
    })
    .await?;

    let uid = author.id;
    let rid = author_role.id;
    db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
        .insert()
        .await?;

    // Non-privileged Author accessing /cp/blueprints receives 403 + Inertia `Errors/Forbidden`.
    let denied_html = app.get("/cp/blueprints").acting_as(&author).await;
    denied_html.assert_status(403);
    denied_html
        .assert_inertia()
        .component("Errors/Forbidden")
        .equals("resource", "Blueprints")
        .equals("permission", "blueprints.manage")
        .equals("permissionLabel", "manage blueprints")
        .equals("roleSummary", "Author")
        .equals("lockedSection", "blueprints");

    // Non-Inertia JSON client receives clean JSON 403 (fail-closed).
    let denied_json = app
        .get("/cp/blueprints")
        .header("Accept", "application/json")
        .acting_as(&author)
        .await;
    denied_json.assert_status(403);
    let body: Value = denied_json.json();
    assert_eq!(body["error"], "forbidden");
    assert_eq!(body["permission"], "blueprints.manage");

    // Super-admin accesses /cp/blueprints and /cp/settings cleanly (200 OK).
    app.get("/cp/blueprints")
        .acting_as(&super_admin)
        .await
        .assert_ok();
    app.get("/cp/settings")
        .acting_as(&super_admin)
        .await
        .assert_ok();

    // User with explicit `blueprints.manage` role passes /cp/blueprints but is still 403 on /cp/settings.
    let architect = create!(User {
        name: "Linh Tran",
        email: "linh@fieldnotes.dev",
        password: "ArchitectPassword2026!",
        is_super_admin: false,
    })
    .await?;
    let architect_role = create!(Role {
        handle: "schema-architect",
        title: "Schema Architect",
        permissions: json!(["blueprints.manage"]),
    })
    .await?;
    let aid = architect.id;
    let arid = architect_role.id;
    db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({aid}, {arid})")
        .insert()
        .await?;

    app.get("/cp/blueprints")
        .acting_as(&architect)
        .await
        .assert_ok();
    app.get("/cp/settings")
        .acting_as(&architect)
        .await
        .assert_status(403)
        .assert_inertia()
        .component("Errors/Forbidden")
        .equals("permission", "settings.manage");

    Ok(())
}

// ---------------------------------------------------------------------------
// 4. CLI `stoke user:create --super` Command
// ---------------------------------------------------------------------------

#[laravel::test(app = cp_auth_app)]
async fn cli_user_create_super_creates_authenticated_super_admin(
    app: Application,
) -> laravel::Result<()> {
    app.command(
        "user:create --name \"CLI Admin\" --email \"CliAdmin@Fieldnotes.Dev\" --password \"VeryStrongCliPass2026!\" --super --json",
    )
    .await
    .assert_successful()
    .assert_output_contains("\"email\": \"cliadmin@fieldnotes.dev\"")
    .assert_output_contains("\"is_super_admin\": true");

    // Short password fails cleanly with exit code 1.
    app.command("user:create --name \"Short\" --email \"short@fieldnotes.dev\" --password \"short\" --super")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("at least 12 characters");

    // Duplicate email fails cleanly with exit code 1.
    app.command(
        "user:create --name \"Dup\" --email \"cliadmin@fieldnotes.dev\" --password \"AnotherStrongPass2026!\"",
    )
    .await
    .assert_exit_code(1)
    .assert_error_output_contains("already exists");

    // Created CLI user can log in via POST /cp/login immediately.
    let login = app
        .post("/cp/login")
        .form([
            ("email", "cliadmin@fieldnotes.dev"),
            ("password", "VeryStrongCliPass2026!"),
        ])
        .await;
    login.assert_redirect().assert_authenticated();

    Ok(())
}

// ---------------------------------------------------------------------------
// 5. Database Cache Store Login Rate Limiting & Unmigrated DB 503 Guidance
// ---------------------------------------------------------------------------

fn database_cache_auth_app() -> Application {
    app::app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "database"),
            ("CACHE_STORE", "database"),
            ("QUEUE_CONNECTION", "database"),
        ])
        .refresh_database()
        .create()
}

#[laravel::test(app = database_cache_auth_app)]
async fn cp_login_succeeds_with_database_cache_store(app: Application) -> laravel::Result<()> {
    create!(User {
        name: "Cache Test Admin",
        email: "cache-admin@fieldnotes.dev",
        password: "StrongCachePassword2026!",
        is_super_admin: true,
    })
    .await?;

    // Wrong password hits rate_limit::hit against the `cache` SQL table (must not 500).
    let bad = app
        .post("/cp/login")
        .from("/cp/login")
        .form([
            ("email", "cache-admin@fieldnotes.dev"),
            ("password", "wrong-password"),
        ])
        .await;
    bad.assert_redirect();
    bad.assert_guest();

    // Correct password clears rate limit and authenticates cleanly.
    let ok = app
        .post("/cp/login")
        .form([
            ("email", "cache-admin@fieldnotes.dev"),
            ("password", "StrongCachePassword2026!"),
        ])
        .await;
    ok.assert_redirect().assert_authenticated();

    Ok(())
}

#[laravel::test]
async fn unmigrated_database_shows_clear_503_on_cp_while_public_stays_stateless()
-> laravel::Result<()> {
    let workspace = tempfile::TempDir::new().expect("temp workspace");
    let opts = stoke_core::scaffold::ScaffoldOptions {
        name: "Unmigrated Site".to_owned(),
        preset: stoke_core::scaffold::ScaffoldPreset::Minimal,
        frontend: stoke_core::scaffold::ScaffoldFrontend::default(),
        force: false,
    };
    stoke_core::scaffold::init_workspace(workspace.path(), &opts).expect("init workspace");

    let app = app::app::configure_with_root(workspace.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "database"),
            ("CACHE_STORE", "database"),
        ])
        .create();

    // Public site works without any SQL migrations.
    let home = app.get("/").await;
    home.assert_ok();

    let cp_html = app.get("/cp").await;
    cp_html.assert_status(503);
    cp_html.assert_see("stoke migrate --force");
    assert_eq!(cp_html.header("x-robots-tag"), Some("noindex, nofollow"));

    let login_html = app.get("/cp/login").await;
    login_html.assert_status(503);
    login_html.assert_see("stoke migrate --force");

    let cp_json = app.get("/cp").header("accept", "application/json").await;
    cp_json.assert_status(503);
    let body: Value = cp_json.json();
    assert_eq!(body["error"], "DATABASE_NOT_MIGRATED");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("stoke migrate --force")
    );

    Ok(())
}

#[laravel::test]
async fn env_cp_prefix_override_aligns_routes_redirects_csp_and_503() -> laravel::Result<()> {
    let workspace = tempfile::TempDir::new().expect("temp workspace");
    let opts = stoke_core::scaffold::ScaffoldOptions {
        name: "Custom Prefix Site".to_owned(),
        preset: stoke_core::scaffold::ScaffoldPreset::Minimal,
        frontend: stoke_core::scaffold::ScaffoldFrontend::default(),
        force: false,
    };
    stoke_core::scaffold::init_workspace(workspace.path(), &opts).expect("init workspace");

    // 1. Migrated app with `STOKE_CP_PREFIX=/admin` mounts `/admin/*`, redirects to `/admin/setup`,
    //    and attaches CP CSP headers to `/admin/setup`.
    let migrated_app = app::app::configure_with_root(workspace.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("STOKE_CP_PREFIX", "/admin"),
        ])
        .refresh_database()
        .create();

    let login_redirect = migrated_app.get("/admin/login").await;
    login_redirect.assert_redirect();
    assert!(
        login_redirect
            .header("location")
            .unwrap_or_default()
            .ends_with("/admin/setup"),
        "expected redirect to /admin/setup, got {:?}",
        login_redirect.header("location")
    );

    let setup_resp = migrated_app.get("/admin/setup").await;
    setup_resp.assert_ok();
    assert!(
        setup_resp
            .header("content-security-policy")
            .unwrap_or_default()
            .contains("script-src 'self' 'nonce-"),
        "expected CP nonce CSP on overridden /admin prefix"
    );

    // 2. Unmigrated app with `STOKE_CP_PREFIX=/admin` returns 503 guidance on `/admin`.
    let unmigrated_app = app::app::configure_with_root(workspace.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "database"),
            ("STOKE_CP_PREFIX", "/admin"),
        ])
        .create();

    let unmigrated_resp = unmigrated_app.get("/admin").await;
    unmigrated_resp.assert_status(503);
    unmigrated_resp.assert_see("stoke migrate --force");

    Ok(())
}

#[laravel::test]
async fn concurrent_store_setup_creates_strictly_one_super_admin_atomically() -> laravel::Result<()>
{
    let workspace = tempfile::TempDir::new().expect("temp workspace");
    let opts = stoke_core::scaffold::ScaffoldOptions {
        name: "Concurrent Setup Site".to_owned(),
        preset: stoke_core::scaffold::ScaffoldPreset::Minimal,
        frontend: stoke_core::scaffold::ScaffoldFrontend::default(),
        force: false,
    };
    stoke_core::scaffold::init_workspace(workspace.path(), &opts).expect("init workspace");

    let db_path = workspace.path().join("storage/concurrent_setup.sqlite");
    std::fs::create_dir_all(db_path.parent().unwrap())?;
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());

    let app = app::app::configure_with_root(workspace.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", db_url.as_str()),
            ("SESSION_DRIVER", "cookie"),
        ])
        .create();

    app.scope(async || db::migrate().await).await?;

    // Fire 5 concurrent first-run setup requests with distinct emails to contend directly on
    // SQLite's `BEGIN IMMEDIATE` write transaction.
    let submit = |idx: usize| {
        let email = format!("founder{idx}@fieldnotes.dev");
        let name = format!("Founder {idx}");
        app.post("/cp/setup").form([
            ("name", name),
            ("email", email),
            ("password", "CalmStudioPass2026!".to_owned()),
            ("password_confirmation", "CalmStudioPass2026!".to_owned()),
        ])
    };

    let (r0, r1, r2, r3, r4) = tokio::join!(submit(0), submit(1), submit(2), submit(3), submit(4));
    let responses = [r0, r1, r2, r3, r4];

    let mut succeeded_to_cp = 0usize;
    let mut rejected_to_login = 0usize;
    for resp in &responses {
        resp.assert_redirect();
        let loc = resp.header("location").unwrap_or_default();
        if loc.ends_with("/cp") {
            resp.assert_authenticated();
            succeeded_to_cp += 1;
        } else if loc.ends_with("/cp/login") {
            resp.assert_guest();
            rejected_to_login += 1;
        } else {
            panic!("unexpected redirect location from concurrent /cp/setup: {loc}");
        }
    }

    assert_eq!(
        succeeded_to_cp, 1,
        "strictly one concurrent /cp/setup request must succeed"
    );
    assert_eq!(
        rejected_to_login, 4,
        "all losing concurrent /cp/setup requests must redirect to /cp/login"
    );

    app.scope(async || {
        let users = User::query().get().await?;
        assert_eq!(
            users.len(),
            1,
            "BEGIN IMMEDIATE transaction must create strictly 1 user, found {}",
            users.len()
        );
        assert!(users[0].is_super_admin);
        Ok::<_, laravel::Error>(())
    })
    .await?;

    Ok(())
}

#[laravel::test(app = cp_auth_app)]
async fn dashboard_defers_project_validation_and_resolves_health_on_partial_reload(
    app: Application,
) -> laravel::Result<()> {
    let admin = create!(User {
        name: "Theo Brennan",
        email: "theo-dash@fieldnotes.dev",
        password: "CorrectHorseBattery2026!",
        is_super_admin: true,
    })
    .await?;

    // 1. Initial GET /cp defers `health` so ProjectValidator does not block initial SSR/JSON.
    let initial = app.get("/cp").acting_as(&admin).await;
    initial.assert_ok();
    let page = initial.assert_inertia();
    page.component("Dashboard")
        .missing("health")
        .deferred("default", &["health"]);
    let version = page.page().version.clone();

    // 2. Partial reload requesting `health` resolves the deferred prop cleanly via spawn_blocking.
    let partial = app
        .get("/cp")
        .acting_as(&admin)
        .header("X-Inertia", "true")
        .header("X-Inertia-Version", &version)
        .header("X-Inertia-Partial-Component", "Dashboard")
        .header("X-Inertia-Partial-Data", "health")
        .await;
    partial.assert_ok();

    let partial_body: Value = partial.json();
    assert!(
        partial_body["props"]["health"]["errors"].is_u64(),
        "expected deferred health.errors, got: {partial_body}"
    );
    assert!(partial_body["props"]["health"]["warnings"].is_u64());
    assert!(partial_body["props"]["health"]["brokenLinks"].is_u64());
    assert_eq!(partial_body["props"]["health"]["checkedLabel"], "just now");

    Ok(())
}

// ---------------------------------------------------------------------------
// 6. Wave 3: Auth Events -> AuditLog, logout_current_device & remember_for
// ---------------------------------------------------------------------------

#[laravel::test(app = cp_auth_app)]
async fn auth_events_write_audit_logs_for_setup_login_failure_throttle_and_logout(
    app: Application,
) -> laravel::Result<()> {
    // 1. First-run setup dispatches `Registered<User>` (`auth.setup_registered`) + `LoggedIn<User>` (`auth.login`).
    let setup_resp = app
        .post("/cp/setup")
        .form([
            ("name", "Theo Brennan"),
            ("email", "theo-audit@fieldnotes.dev"),
            ("password", "AuditEventPass2026!"),
            ("password_confirmation", "AuditEventPass2026!"),
        ])
        .await;
    setup_resp.assert_redirect().assert_authenticated();

    let admin = User::query()
        .filter(User::email.eq("theo-audit@fieldnotes.dev"))
        .first()
        .await?
        .expect("admin created");

    let setup_audits = AuditLog::query()
        .filter(AuditLog::action.eq("auth.setup_registered"))
        .get()
        .await?;
    assert_eq!(setup_audits.len(), 1);
    assert_eq!(setup_audits[0].actor_type, "human");
    assert_eq!(
        setup_audits[0].actor_id.as_deref(),
        Some(admin.id.to_string().as_str())
    );
    assert_eq!(setup_audits[0].outcome, "ok");

    // 2. Logout dispatches `CurrentDeviceLoggedOut<User>` (`auth.logout`).
    let logout_resp = app.post("/cp/logout").with_cookies_from(&setup_resp).await;
    logout_resp.assert_redirect();

    let logout_audits = AuditLog::query()
        .filter(AuditLog::action.eq("auth.logout"))
        .get()
        .await?;
    assert_eq!(logout_audits.len(), 1);
    assert!(
        logout_audits[0]
            .diff_summary
            .as_deref()
            .unwrap_or_default()
            .contains("current device"),
        "default logout must use logout_current_device, got: {:?}",
        logout_audits[0].diff_summary
    );

    // 3. Failed logins dispatch `LoginFailed<User>` (`auth.login_failed`) and never log plaintext password.
    for idx in 1..=5 {
        let secret_attempt = format!("WrongSecretAttempt-{idx}!");
        let resp = app
            .post("/cp/login")
            .from("/cp/login")
            .form([
                ("email", "theo-audit@fieldnotes.dev"),
                ("password", secret_attempt.as_str()),
            ])
            .await;
        resp.assert_redirect().assert_guest();
    }

    let failed_audits = AuditLog::query()
        .filter(AuditLog::action.eq("auth.login_failed"))
        .get()
        .await?;
    assert_eq!(failed_audits.len(), 5);
    for row in &failed_audits {
        assert_eq!(row.outcome, "denied");
        let summary = row.diff_summary.as_deref().unwrap_or_default();
        assert!(summary.contains("theo-audit@fieldnotes.dev"));
        assert!(
            !summary.contains("WrongSecretAttempt"),
            "audit summary must NEVER log plaintext passwords: {summary}"
        );
    }

    // 4. 6th attempt triggers lockout and dispatches `LoginThrottled` (`auth.login_throttled`).
    let throttled = app
        .post("/cp/login")
        .from("/cp/login")
        .form([
            ("email", "theo-audit@fieldnotes.dev"),
            ("password", "AuditEventPass2026!"),
        ])
        .await;
    throttled.assert_redirect().assert_guest();

    let throttled_audits = AuditLog::query()
        .filter(AuditLog::action.eq("auth.login_throttled"))
        .get()
        .await?;
    assert_eq!(throttled_audits.len(), 1);
    assert_eq!(throttled_audits[0].outcome, "throttled");
    assert!(
        throttled_audits[0]
            .diff_summary
            .as_deref()
            .unwrap_or_default()
            .contains("retry_after="),
        "throttled audit must include retry_after metadata"
    );

    // 5. After lockout expires, valid sign-in writes another `auth.login` audit row.
    app.travel(16.minutes());
    let signed_in = app
        .post("/cp/login")
        .form([
            ("email", "theo-audit@fieldnotes.dev"),
            ("password", "AuditEventPass2026!"),
            ("remember", "true"),
        ])
        .await;
    signed_in.assert_redirect().assert_authenticated_as(&admin);

    let login_audits = AuditLog::query()
        .filter(AuditLog::action.eq("auth.login"))
        .get()
        .await?;
    assert_eq!(
        login_audits.len(),
        2,
        "expected auth.login rows from both setup auto-login and explicit login"
    );
    assert!(
        login_audits.iter().any(|row| {
            row.diff_summary
                .as_deref()
                .is_some_and(|s| s.contains("remember=true"))
        }),
        "expected remember=true login audit row, got: {login_audits:?}"
    );

    Ok(())
}

#[laravel::test(app = cp_auth_app)]
async fn logout_current_device_preserves_other_devices_while_all_devices_revokes_all(
    app: Application,
) -> laravel::Result<()> {
    let user = create!(User {
        name: "Multi Device Editor",
        email: "devices@fieldnotes.dev",
        password: "MultiDevicePassword2026!",
        is_super_admin: true,
    })
    .await?;

    // Sign in from Device A and Device B with remember-me enabled.
    let device_a = app
        .post("/cp/login")
        .form([
            ("email", "devices@fieldnotes.dev"),
            ("password", "MultiDevicePassword2026!"),
            ("remember", "true"),
        ])
        .await;
    device_a.assert_redirect().assert_authenticated_as(&user);
    let remember_a = device_a
        .cookie("remember_web")
        .expect("device A remember_web cookie");

    let device_b = app
        .post("/cp/login")
        .form([
            ("email", "devices@fieldnotes.dev"),
            ("password", "MultiDevicePassword2026!"),
            ("remember", "true"),
        ])
        .await;
    device_b.assert_redirect().assert_authenticated_as(&user);
    let remember_b = device_b
        .cookie("remember_web")
        .expect("device B remember_web cookie");

    // Default `POST /cp/logout` on Device A uses `logout_current_device()`:
    // Device A's session ends, while Device B's remember cookie remains valid!
    let logout_a = app.post("/cp/logout").with_cookies_from(&device_a).await;
    logout_a.assert_redirect();

    let device_a_after = app.get("/cp").with_cookies_from(&logout_a).await;
    device_a_after.assert_redirect();
    assert!(
        device_a_after
            .header("location")
            .unwrap_or_default()
            .ends_with("/cp/login")
    );

    // Device B (presenting only its remember cookie after a simulated browser restart) still authenticates!
    let device_b_remembered = app.get("/cp").cookie("remember_web", &remember_b).await;
    device_b_remembered.assert_ok().assert_authenticated_as(&user);

    // `POST /cp/logout?all_devices=1` rotates `remember_token`, invalidating BOTH devices' remember cookies!
    let logout_all = app
        .post("/cp/logout?all_devices=1")
        .with_cookies_from(&device_b_remembered)
        .await;
    logout_all.assert_redirect();

    let replay_a = app.get("/cp").cookie("remember_web", &remember_a).await;
    replay_a.assert_redirect();
    assert!(
        replay_a
            .header("location")
            .unwrap_or_default()
            .ends_with("/cp/login")
    );

    let replay_b = app.get("/cp").cookie("remember_web", &remember_b).await;
    replay_b.assert_redirect();
    assert!(
        replay_b
            .header("location")
            .unwrap_or_default()
            .ends_with("/cp/login")
    );

    let all_device_audits = AuditLog::query()
        .filter(AuditLog::action.eq("auth.logout"))
        .get()
        .await?;
    assert!(
        all_device_audits.iter().any(|row| {
            row.diff_summary
                .as_deref()
                .is_some_and(|s| s.contains("all devices"))
        }),
        "expected all-devices logout audit row, got: {all_device_audits:?}"
    );

    Ok(())
}

#[laravel::test]
async fn remember_for_config_enforces_remember_cookie_lifetime() -> laravel::Result<()> {
    let workspace = tempfile::TempDir::new().expect("temp workspace");
    let opts = stoke_core::scaffold::ScaffoldOptions {
        name: "Remember Lifetime Site".to_owned(),
        preset: stoke_core::scaffold::ScaffoldPreset::Minimal,
        frontend: stoke_core::scaffold::ScaffoldFrontend::default(),
        force: false,
    };
    stoke_core::scaffold::init_workspace(workspace.path(), &opts).expect("init workspace");

    let app = app::app::configure_with_root(workspace.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("STOKE_AUTH_REMEMBER_DAYS", "7"),
        ])
        .refresh_database()
        .create();

    app.scope(async || {
        let user = create!(User {
            name: "Remember User",
            email: "remember@fieldnotes.dev",
            password: "RememberLifetime2026!",
            is_super_admin: true,
        })
        .await?;

        let login = app
            .post("/cp/login")
            .form([
                ("email", "remember@fieldnotes.dev"),
                ("password", "RememberLifetime2026!"),
                ("remember", "true"),
            ])
            .await;
        login.assert_redirect().assert_authenticated_as(&user);
        let remember_cookie = login
            .cookie("remember_web")
            .expect("remember_web cookie must be issued");

        // Within 7-day window (day 6): remember cookie still authenticates cleanly.
        app.travel(6.days());
        let still_valid = app.get("/cp").cookie("remember_web", &remember_cookie).await;
        still_valid.assert_ok().assert_authenticated_as(&user);

        // Past 7-day window (day 8): remember cookie is rejected server-side even if replayed.
        app.travel(2.days());
        let expired = app.get("/cp").cookie("remember_web", &remember_cookie).await;
        expired.assert_redirect();
        assert!(
            expired
                .header("location")
                .unwrap_or_default()
                .ends_with("/cp/login"),
            "expired remember_web cookie must redirect to /cp/login"
        );

        Ok(())
    })
    .await
}

#[laravel::test(app = cp_auth_app)]
async fn concurrent_login_attempts_enforce_atomic_limit_and_coalesce_throttled_audit_rows(
    app: Application,
) -> laravel::Result<()> {
    create!(User {
        name: "Concurrent Guard User",
        email: "burst@fieldnotes.dev",
        password: "AtomicThrottlePassword2026!",
        is_super_admin: true,
    })
    .await?;

    // Fire 10 concurrent wrong-password sign-in attempts for the same account.
    // Atomic `rate_limit::attempt` must cap credential checks at strictly 5 (zero TOCTOU bypass),
    // and `auth_audit::on_login_throttled` must coalesce throttled DB rows to 1 per minute.
    let attempt = |idx: usize| {
        let pw = format!("WrongBurstPass-{idx}!");
        app.post("/cp/login")
            .from("/cp/login")
            .form([("email", "burst@fieldnotes.dev"), ("password", pw.as_str())])
    };
    let (r0, r1, r2, r3, r4, r5, r6, r7, r8, r9) = tokio::join!(
        attempt(0),
        attempt(1),
        attempt(2),
        attempt(3),
        attempt(4),
        attempt(5),
        attempt(6),
        attempt(7),
        attempt(8),
        attempt(9),
    );
    for resp in [r0, r1, r2, r3, r4, r5, r6, r7, r8, r9] {
        resp.assert_redirect().assert_guest();
    }

    let failed_rows = AuditLog::query()
        .filter(AuditLog::action.eq("auth.login_failed"))
        .get()
        .await?;
    assert_eq!(
        failed_rows.len(),
        5,
        "atomic rate_limit::attempt must prevent more than 5 concurrent failed attempts, got {}",
        failed_rows.len()
    );

    // Additional throttled attempts within the same minute must NOT amplify audit_logs rows.
    for _ in 0..3 {
        app.post("/cp/login")
            .from("/cp/login")
            .form([
                ("email", "burst@fieldnotes.dev"),
                ("password", "AtomicThrottlePassword2026!"),
            ])
            .await
            .assert_redirect()
            .assert_guest();
    }

    let throttled_rows = AuditLog::query()
        .filter(AuditLog::action.eq("auth.login_throttled"))
        .get()
        .await?;
    assert_eq!(
        throttled_rows.len(),
        1,
        "throttled login audit rows must be coalesced to at most 1 per minute per (login, ip)"
    );

    // After 61 seconds (still inside the 15-minute lockout), the next throttled attempt persists
    // one fresh audit row while subsequent attempts in that minute remain coalesced.
    app.travel(61.seconds());
    for _ in 0..2 {
        app.post("/cp/login")
            .from("/cp/login")
            .form([
                ("email", "burst@fieldnotes.dev"),
                ("password", "AtomicThrottlePassword2026!"),
            ])
            .await
            .assert_redirect()
            .assert_guest();
    }

    let throttled_after_minute = AuditLog::query()
        .filter(AuditLog::action.eq("auth.login_throttled"))
        .get()
        .await?;
    assert_eq!(throttled_after_minute.len(), 2);

    Ok(())
}

#[laravel::test(app = cp_auth_app)]
async fn logout_accepts_all_devices_flag_in_json_and_form_bodies(
    app: Application,
) -> laravel::Result<()> {
    let user = create!(User {
        name: "Body Logout User",
        email: "body-logout@fieldnotes.dev",
        password: "BodyLogoutPassword2026!",
        is_super_admin: true,
    })
    .await?;

    // 1. JSON body `{"all_devices": true}` (Inertia router.post('/cp/logout', { all_devices: true })).
    let dev_a = app
        .post("/cp/login")
        .form([
            ("email", "body-logout@fieldnotes.dev"),
            ("password", "BodyLogoutPassword2026!"),
            ("remember", "true"),
        ])
        .await;
    dev_a.assert_redirect().assert_authenticated_as(&user);

    let dev_b = app
        .post("/cp/login")
        .form([
            ("email", "body-logout@fieldnotes.dev"),
            ("password", "BodyLogoutPassword2026!"),
            ("remember", "true"),
        ])
        .await;
    dev_b.assert_redirect().assert_authenticated_as(&user);
    let remember_b = dev_b.cookie("remember_web").expect("dev B remember cookie");

    let json_logout = app
        .post("/cp/logout")
        .with_cookies_from(&dev_a)
        .json(json!({ "all_devices": true }))
        .await;
    json_logout.assert_redirect();

    let dev_b_replay = app.get("/cp").cookie("remember_web", &remember_b).await;
    dev_b_replay.assert_redirect();
    assert!(
        dev_b_replay
            .header("location")
            .unwrap_or_default()
            .ends_with("/cp/login"),
        "JSON body all_devices=true must revoke other devices' remember cookies"
    );

    // 2. Form body `all_devices=1` (HTML form POST).
    let dev_c = app
        .post("/cp/login")
        .form([
            ("email", "body-logout@fieldnotes.dev"),
            ("password", "BodyLogoutPassword2026!"),
            ("remember", "true"),
        ])
        .await;
    dev_c.assert_redirect().assert_authenticated_as(&user);

    let dev_d = app
        .post("/cp/login")
        .form([
            ("email", "body-logout@fieldnotes.dev"),
            ("password", "BodyLogoutPassword2026!"),
            ("remember", "true"),
        ])
        .await;
    dev_d.assert_redirect().assert_authenticated_as(&user);
    let remember_d = dev_d.cookie("remember_web").expect("dev D remember cookie");

    let form_logout = app
        .post("/cp/logout")
        .with_cookies_from(&dev_c)
        .form([("all_devices", "1")])
        .await;
    form_logout.assert_redirect();

    let dev_d_replay = app.get("/cp").cookie("remember_web", &remember_d).await;
    dev_d_replay.assert_redirect();
    assert!(
        dev_d_replay
            .header("location")
            .unwrap_or_default()
            .ends_with("/cp/login"),
        "form body all_devices=1 must revoke other devices' remember cookies"
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// 10. Interactive CLI Password Prompts (`user:create`) & `console.search` (`user:role`)
// ---------------------------------------------------------------------------

#[laravel::test(app = cp_auth_app)]
async fn cli_user_create_secret_password_prompt_and_user_role_console_search(
    app: Application,
) -> laravel::Result<()> {
    // Seed two RBAC roles.
    let _editor = create!(Role {
        handle: "editor",
        title: "Editor",
        permissions: json!(["entries.view", "entries.edit"]),
    })
    .await?;
    let _author = create!(Role {
        handle: "author",
        title: "Author",
        permissions: json!(["entries.view"]),
    })
    .await?;

    // 1. `user:create` without `--password` prompts via masked `console.password` and attaches
    //    roles chosen via `console.multiselect`.
    let created_cmd = app
        .command(
            "user:create --name \"Prompted Editor\" --email \"prompted@fieldnotes.dev\" --select-roles --json",
        )
        .expects_password("Password", "MaskedSecretPass2026!")
        .expects_multiselect("Assign RBAC roles", ["editor"])
        .await;
    created_cmd.assert_successful();

    let created_json: Value = serde_json::from_str(created_cmd.output()).expect("parse user json");
    let user_id = created_json["id"].as_i64().expect("created user id");
    assert_eq!(created_json["email"], "prompted@fieldnotes.dev");
    assert_eq!(created_json["is_super_admin"], false);
    assert_eq!(created_json["roles"], json!(["editor"]));

    // Verify masked password was hashed and works for CP login immediately.
    app.post("/cp/login")
        .form([
            ("email", "prompted@fieldnotes.dev"),
            ("password", "MaskedSecretPass2026!"),
        ])
        .await
        .assert_redirect()
        .assert_authenticated();

    // 2. `user:role` without `--user` or `--role` uses `console.search` + `console.multiselect`
    //    to locate the user and replace their RBAC roles atomically.
    let role_cmd = app
        .command("user:role --json")
        .expects_search("Select a user", "prompted", user_id)
        .expects_multiselect("Select RBAC roles", ["author"])
        .await;
    role_cmd.assert_successful();

    let role_json: Value = serde_json::from_str(role_cmd.output()).expect("parse user:role json");
    assert_eq!(role_json["id"], user_id);
    assert_eq!(role_json["roles"], json!(["author"]));

    let reloaded = User::query()
        .filter(User::id.eq(user_id))
        .with(User::roles)
        .first()
        .await?
        .expect("reloaded user");
    let handles: Vec<&str> = reloaded.roles.iter().map(|r| r.handle.as_str()).collect();
    assert_eq!(handles, vec!["author"]);

    // Verify `cli.user.create` and `cli.user.role.update` audit log entries were persisted
    // with `actor_id = None` (CLI operator, never attributed to the target user) and zero password leakage.
    let create_audit = AuditLog::query()
        .filter(AuditLog::action.eq("cli.user.create"))
        .first()
        .await?
        .expect("cli.user.create audit log");
    assert_eq!(create_audit.actor_type, "cli");
    assert!(create_audit.actor_id.is_none());
    assert_eq!(create_audit.target_path.as_deref(), Some(format!("users/{user_id}").as_str()));
    assert!(
        !create_audit
            .diff_summary
            .as_deref()
            .unwrap_or_default()
            .contains("MaskedSecretPass2026!"),
        "cli.user.create audit log must never contain plaintext password"
    );

    let audit = AuditLog::query()
        .filter(AuditLog::action.eq("cli.user.role.update"))
        .first()
        .await?
        .expect("cli.user.role.update audit log");
    assert_eq!(audit.actor_type, "cli");
    assert!(
        audit.actor_id.is_none(),
        "CLI privilege updates must record actor_id=None rather than blaming the target user"
    );
    assert_eq!(audit.target_path.as_deref(), Some(format!("users/{user_id}").as_str()));
    assert_eq!(audit.outcome, "ok");

    // 3. `user:create --super` without `--name`, `--email`, or `--password` prompts interactively
    //    for all three fields and creates a working super-admin account.
    let interactive_super = app
        .command("user:create --super --json")
        .expects_question("Name", "Interactive Admin")
        .expects_question("Email address", "InteractiveAdmin@Fieldnotes.Dev")
        .expects_password("Password", "InteractiveSuperPass2026!")
        .await;
    interactive_super.assert_successful();

    let super_json: Value =
        serde_json::from_str(interactive_super.output()).expect("parse interactive super json");
    assert_eq!(super_json["name"], "Interactive Admin");
    assert_eq!(super_json["email"], "interactiveadmin@fieldnotes.dev");
    assert_eq!(super_json["is_super_admin"], true);

    Ok(())
}

// ---------------------------------------------------------------------------
// 9. Wave 5: Laravel Precognition on `/cp/setup`, `/cp/csrf` Cookie Refresh & Inertia DevTools
// ---------------------------------------------------------------------------

#[laravel::test(app = cp_auth_app)]
async fn precognition_validates_setup_refreshes_csrf_and_fails_closed_after_first_admin(
    app: Application,
) -> laravel::Result<()> {
    // 1. Lightweight GET /cp/csrf refreshes the XSRF-TOKEN cookie with strict private no-store headers.
    let csrf_resp = app.get("/cp/csrf").await;
    csrf_resp.assert_status(204);
    assert!(
        csrf_resp
            .header("cache-control")
            .is_some_and(|v| v.contains("no-store")),
        "GET /cp/csrf must be non-cacheable, got: {:?}",
        csrf_resp.header("cache-control")
    );
    assert!(
        csrf_resp.cookie("XSRF-TOKEN").is_some(),
        "GET /cp/csrf must issue a fresh XSRF-TOKEN cookie"
    );

    // 2. While 0 users exist, Precognition validates only the requested field without creating a user.
    let bad_email = app
        .post("/cp/setup")
        .precognitive()
        .header("Precognition-Validate-Only", "email")
        .json(json!({
            "name": "",
            "email": "not-an-email",
            "password": "short",
            "password_confirmation": "mismatch"
        }))
        .await;
    bad_email.assert_unprocessable();
    assert_eq!(bad_email.header("precognition"), Some("true"));
    let bad_email_json: Value = bad_email.json();
    assert!(
        bad_email_json["errors"]["email"].is_array(),
        "expected email error: {bad_email_json}"
    );
    assert!(
        bad_email_json["errors"]["name"].is_null() && bad_email_json["errors"]["password"].is_null(),
        "Precognition-Validate-Only: email must suppress sibling field errors: {bad_email_json}"
    );
    assert_eq!(User::query().count().await?, 0);

    // 3. Valid email passes partial Precognition (`204` + `Precognition-Success: true`) even while
    //    other fields are still blank, and creates ZERO users.
    let valid_email = app
        .post("/cp/setup")
        .precognitive()
        .header("Precognition-Validate-Only", "email")
        .json(json!({
            "name": "",
            "email": "theo@fieldnotes.dev",
            "password": "",
            "password_confirmation": ""
        }))
        .await;
    valid_email.assert_successful_precognition();
    assert_eq!(User::query().count().await?, 0);

    // 4. Full valid Precognition check returns 204 without writing to DB.
    let valid_full = app
        .post("/cp/setup")
        .precognitive()
        .json(json!({
            "name": "Theo Brennan",
            "email": "theo@fieldnotes.dev",
            "password": "CalmStudioPass2026!",
            "password_confirmation": "CalmStudioPass2026!"
        }))
        .await;
    valid_full.assert_successful_precognition();
    assert_eq!(User::query().count().await?, 0);

    // 5. Complete actual first-run setup.
    app.post("/cp/setup")
        .form([
            ("name", "Theo Brennan"),
            ("email", "theo@fieldnotes.dev"),
            ("password", "CalmStudioPass2026!"),
            ("password_confirmation", "CalmStudioPass2026!"),
        ])
        .await
        .assert_redirect();
    assert_eq!(User::query().count().await?, 1);

    // 6. Fail-closed after setup completes: Precognition probes MUST return 403 (zero email enumeration).
    let probe_after_setup = app
        .post("/cp/setup")
        .precognitive()
        .header("Precognition-Validate-Only", "email")
        .json(json!({
            "email": "theo@fieldnotes.dev"
        }))
        .await;
    probe_after_setup.assert_forbidden();
    let probe_json: Value = probe_after_setup.json();
    assert_eq!(probe_json["error"], "setup_closed");

    Ok(())
}

fn devtools_local_app() -> Application {
    app::app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "local"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("INERTIA_DEVTOOLS_ENABLED", "true"),
            ("INERTIA_DEVTOOLS_HOSTS", "localhost"),
        ])
        .create()
}

#[laravel::test(app = devtools_local_app)]
async fn inertia_devtools_enabled_in_local_env_records_cp_entries(
    app: Application,
) -> laravel::Result<()> {
    app.command("migrate --force").await.assert_successful();
    create!(User {
        name: "DevTools Admin",
        email: "devtools@fieldnotes.dev",
        password: "DevToolsPassword2026!",
        is_super_admin: true,
    })
    .await?;

    let login_resp = app
        .get("/cp/login")
        .header("Host", "localhost")
        .await;
    login_resp.assert_ok();
    let devtools_id = login_resp
        .header("x-inertia-devtools-id")
        .expect("INERTIA_DEVTOOLS_ENABLED=true in local env must emit x-inertia-devtools-id")
        .to_owned();

    let entry_resp = app
        .get(format!("/_inertia/devtools/entries/{devtools_id}"))
        .header("Host", "localhost")
        .await;
    entry_resp.assert_ok();
    let entry_json: Value = entry_resp.json();
    assert_eq!(entry_json["__meta"]["component"], "Auth/Login");

    Ok(())
}

#[tokio::test]
async fn logout_all_devices_revokes_other_active_database_sessions() -> laravel::Result<()> {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let db_app = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "database"),
        ])
        .create();
    db_app.command("migrate --force").await.assert_successful();

    db_app
        .scope(async || {
            let user = create!(User {
                name: "Multi Device Admin",
                email: "multi-device@fieldnotes.dev",
                password: "MultiDevicePassword2026!",
                is_super_admin: true,
            })
            .await?;

            // Sign in from Device A.
            let login_a_page = db_app.get("/cp/login").await;
            login_a_page.assert_ok();
            let login_a = db_app
                .post("/cp/login")
                .with_cookies_from(&login_a_page)
                .form([
                    ("email", user.email.as_str()),
                    ("password", "MultiDevicePassword2026!"),
                ])
                .await;
            login_a.assert_redirect();

            // Sign in from Device B (separate session row in `sessions`).
            let login_b_page = db_app.get("/cp/login").await;
            login_b_page.assert_ok();
            let login_b = db_app
                .post("/cp/login")
                .with_cookies_from(&login_b_page)
                .form([
                    ("email", user.email.as_str()),
                    ("password", "MultiDevicePassword2026!"),
                ])
                .await;
            login_b.assert_redirect();

            // Confirm Device B is authenticated before all-devices logout.
            let b_before = db_app.get("/cp").with_cookies_from(&login_b).await;
            b_before.assert_ok();

            // Device A triggers `POST /cp/logout?all_devices=1`.
            let logout_all = db_app
                .post("/cp/logout?all_devices=1")
                .with_cookies_from(&login_a)
                .await;
            logout_all.assert_redirect();

            // Device B's database session MUST now be revoked (redirected to /cp/login).
            let b_after = db_app.get("/cp").with_cookies_from(&login_b).await;
            b_after.assert_redirect();
            assert!(
                b_after
                    .header("location")
                    .is_some_and(|loc| loc.contains("/cp/login")),
                "Device B must be logged out after all_devices=1, got {:?}",
                b_after.header("location")
            );

            Ok(())
        })
        .await
}

#[tokio::test]
async fn cp_setup_encrypt_history_matches_browser_secure_context_and_trusted_proxies()
-> laravel::Result<()> {
    // 1. Default app (no STOKE_TRUSTED_PROXIES): plain HTTP `.test` host disables encryptHistory
    //    so Inertia v3 does not deadlock when `window.crypto.subtle` is absent, while loopback
    //    hosts (`127.0.0.1`, `localhost`, `[::1]`) keep encryptHistory enabled.
    let dir_plain = tempfile::TempDir::new().expect("temp dir");
    let plain_app = app::app::configure_with_root(dir_plain.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "local"),
            ("APP_URL", "http://stoke-website.test"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "database"),
        ])
        .create();
    plain_app.command("migrate --force").await.assert_successful();

    // Plain HTTP `.test` host (e.g. Laravel Herd without `herd secure`) -> encryptHistory = false.
    let herd_http = plain_app
        .get("/cp/setup")
        .header("Host", "stoke-website.test")
        .await;
    herd_http.assert_ok();
    let herd_page = herd_http.assert_inertia();
    herd_page.component("Auth/Setup");
    assert!(
        !herd_page.page().encrypt_history,
        "plain HTTP non-loopback host must disable encryptHistory to avoid Inertia Web Crypto deadlock"
    );

    // Subsequent Inertia XHR visit on plain HTTP `.test` host also omits/disables encryptHistory.
    let version = herd_page.page().version.clone();
    let herd_xhr = plain_app
        .get("/cp/setup")
        .header("Host", "stoke-website.test")
        .header("X-Inertia", "true")
        .header("X-Inertia-Version", &version)
        .await;
    herd_xhr.assert_ok();
    let herd_xhr_json: Value = herd_xhr.json();
    assert!(
        !herd_xhr_json
            .get("encryptHistory")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        "Inertia JSON visit on plain HTTP `.test` host must not enable encryptHistory"
    );

    // Untrusted `X-Forwarded-Proto: https` header without STOKE_TRUSTED_PROXIES is stripped
    // fail-closed -> encryptHistory remains false.
    let untrusted_https = plain_app
        .get("/cp/setup")
        .header("Host", "stoke-website.test")
        .header("X-Forwarded-Proto", "https")
        .await;
    untrusted_https.assert_ok();
    assert!(
        !untrusted_https.assert_inertia().page().encrypt_history,
        "untrusted X-Forwarded-Proto must not enable encryptHistory"
    );

    // Loopback hosts over plain HTTP ARE browser Secure Contexts -> encryptHistory = true.
    for loopback_host in ["127.0.0.1:8000", "localhost:8000", "[::1]:8000"] {
        let resp = plain_app
            .get("/cp/setup")
            .header("Host", loopback_host)
            .await;
        resp.assert_ok();
        assert!(
            resp.assert_inertia().page().encrypt_history,
            "loopback host `{loopback_host}` should keep encryptHistory enabled"
        );
    }

    // 2. Behind a trusted TLS proxy (`STOKE_TRUSTED_PROXIES=127.0.0.1`, e.g. Herd `herd secure`
    //    or Caddy/Nginx): `X-Forwarded-Proto: https` enables encryptHistory AND keeps validation
    //    redirects on `https://`.
    let dir_tls = tempfile::TempDir::new().expect("temp dir");
    let proxied_app = app::app::configure_with_root(dir_tls.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "local"),
            ("APP_URL", "https://stoke-website.test"),
            ("STOKE_TRUSTED_PROXIES", "127.0.0.1"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "database"),
        ])
        .create();
    proxied_app
        .command("migrate --force")
        .await
        .assert_successful();

    let trusted_https = proxied_app
        .get("/cp/setup")
        .header("Host", "stoke-website.test")
        .header("X-Forwarded-Proto", "https")
        .await;
    trusted_https.assert_ok();
    assert!(
        trusted_https.assert_inertia().page().encrypt_history,
        "trusted HTTPS proxy must enable encryptHistory"
    );

    let invalid_submit = proxied_app
        .post("/cp/setup")
        .with_cookies_from(&trusted_https)
        .header("Host", "stoke-website.test")
        .header("X-Forwarded-Proto", "https")
        .header("Referer", "https://stoke-website.test/cp/setup")
        .form([
            ("name", "Theo"),
            ("email", "theo@fieldnotes.dev"),
            ("password", "short"),
            ("password_confirmation", "short"),
        ])
        .await;
    invalid_submit.assert_redirect();
    let loc = invalid_submit.header("location").expect("redirect location");
    assert!(
        loc == "/cp/setup" || loc.starts_with("https://stoke-website.test/cp/setup"),
        "expected HTTPS or relative redirect behind trusted proxy, got: {loc}"
    );

    Ok(())
}

#[tokio::test]
async fn cp_login_throttles_ipv6_by_slash_64_and_preserves_exact_ip_in_audit_log()
-> laravel::Result<()> {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let app = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("STOKE_TRUSTED_PROXIES", "127.0.0.1"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "database"),
            ("CACHE_STORE", "memory"),
        ])
        .create();
    app.command("migrate --force").await.assert_successful();

    app.scope(async || {
        create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "CorrectHorseBattery2026!",
            is_super_admin: true,
        })
        .await
    })
    .await?;

    // Spend all 5 failed attempts rotating across 5 distinct interface IDs inside 2001:db8:abcd:1::/64.
    for idx in 1..=5 {
        let resp = app
            .post("/cp/login")
            .from("/cp/login")
            .header("X-Forwarded-For", format!("2001:db8:abcd:1::{idx}"))
            .form([
                ("email", "theo@fieldnotes.dev"),
                ("password", &format!("wrong-pass-{idx}")),
            ])
            .await;
        resp.assert_redirect().assert_guest();
    }

    // 6th attempt from yet another host in the SAME /64 (even with the correct password!) is throttled.
    let exact_throttled_ip = "2001:db8:abcd:1:dead:beef:0:99";
    let throttled = app
        .post("/cp/login")
        .from("/cp/login")
        .header("X-Forwarded-For", exact_throttled_ip)
        .form([
            ("email", "theo@fieldnotes.dev"),
            ("password", "CorrectHorseBattery2026!"),
        ])
        .await;
    throttled.assert_redirect().assert_guest();
    let throttled_page = app.get("/cp/login").with_cookies_from(&throttled).await;
    let locked_msg = throttled_page
        .assert_inertia()
        .page()
        .props
        .get("errors")
        .and_then(|e| e.get("password"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    assert!(
        locked_msg.contains("Too many failed sign-in attempts"),
        "same /64 IPv6 rotation must trigger lockout, got: {locked_msg}"
    );

    // A second throttled attempt from another host in the SAME /64 must coalesce into the same
    // per-minute audit bucket so IPv6 interface-ID rotation cannot amplify `audit_logs` writes.
    let second_throttled = app
        .post("/cp/login")
        .from("/cp/login")
        .header("X-Forwarded-For", "2001:db8:abcd:1:cafe:babe:0:42")
        .form([
            ("email", "theo@fieldnotes.dev"),
            ("password", "CorrectHorseBattery2026!"),
        ])
        .await;
    second_throttled.assert_redirect().assert_guest();

    // Exact client IP (not the /64 prefix) must be recorded in `LoginThrottled` audit metadata,
    // coalesced to a single row for the locked /64 subnet.
    let audit_rows = app
        .scope(async || {
            AuditLog::query()
                .filter(AuditLog::action.eq("auth.login_throttled"))
                .get()
                .await
        })
        .await?;
    assert_eq!(
        audit_rows.len(),
        1,
        "repeated throttled attempts across the same IPv6 /64 must coalesce to 1 audit row: {audit_rows:#?}"
    );
    assert!(
        audit_rows[0]
            .diff_summary
            .as_deref()
            .is_some_and(|s| s.contains(exact_throttled_ip)),
        "expected exact IPv6 `{exact_throttled_ip}` in auth.login_throttled audit log, got: {audit_rows:#?}"
    );

    // Distinct /64 prefix stays unthrottled and signs in cleanly.
    let other_subnet = app
        .post("/cp/login")
        .header("X-Forwarded-For", "2001:db8:abcd:2::1")
        .form([
            ("email", "theo@fieldnotes.dev"),
            ("password", "CorrectHorseBattery2026!"),
        ])
        .await;
    other_subnet.assert_redirect().assert_authenticated();

    Ok(())
}

#[laravel::test]
async fn shared_nav_git_never_claims_synced_or_branch_when_not_a_git_repo() -> laravel::Result<()> {
    let workspace = tempfile::TempDir::new().expect("temp workspace");
    let opts = stoke_core::scaffold::ScaffoldOptions {
        name: "No Git Site".to_owned(),
        preset: stoke_core::scaffold::ScaffoldPreset::Minimal,
        frontend: stoke_core::scaffold::ScaffoldFrontend::default(),
        force: false,
    };
    stoke_core::scaffold::init_workspace(workspace.path(), &opts).expect("init workspace");

    // Deliberately enable `git.enabled: true` in config even though there is NO `.git/` directory.
    let app = app::app::configure_with_root(workspace.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("STOKE_GIT_ENABLED", "true"),
            ("STOKE_GIT_BRANCH", "main"),
        ])
        .refresh_database()
        .create();

    app.scope(async || {
        let user = create!(User {
            name: "Local Editor",
            email: "local@fieldnotes.dev",
            password: "LocalEditorPass2026!",
            is_super_admin: true,
        })
        .await?;

        let resp = app.get("/cp").acting_as(&user).await;
        resp.assert_ok();
        let page = resp.assert_inertia();
        let git = &page.page().props["nav"]["git"];
        assert_eq!(git["isRepo"], serde_json::json!(false), "got git={git}");
        assert_eq!(git["enabled"], serde_json::json!(false), "got git={git}");
        assert_eq!(git["branch"], serde_json::json!(""), "got git={git}");
        assert_eq!(git["ahead"], serde_json::json!(0), "got git={git}");
        assert_eq!(
            git["syncedLabel"],
            serde_json::json!("local files"),
            "got git={git}"
        );

        Ok(())
    })
    .await
}
