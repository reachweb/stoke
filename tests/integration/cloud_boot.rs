//! Integration tests for Laravel Cloud zero-config boot (`T12.1` & `T12.2`).
//!
//! Verifies:
//! 1. Split Postgres env vars (`DB_CONNECTION=pgsql`, `DB_HOST`, `DB_PORT`, `DB_DATABASE`,
//!    `DB_USERNAME`, `DB_PASSWORD`, `STOKE_DB_STATEMENT_CACHE_CAPACITY`) synthesize a typed
//!    `PostgresOptions` connection with `SslMode::Require` on `LARAVEL_CLOUD=1`.
//! 2. Explicit `DATABASE_URL` takes precedence over split `DB_*` variables.
//! 3. `LARAVEL_CLOUD_DISK_CONFIG` JSON auto-wires a public `LaravelCloudDisk` for media (including
//!    CP CSP `img-src` / `media-src` origins) and a separate private `LaravelCloudDisk` for private
//!    form uploads with zero `config/stoke.yaml` changes.
//! 4. Fail-closed validation: pointing `STOKE_FORMS_UPLOAD_DISK` at a public bucket fails boot;
//!    `LARAVEL_CLOUD=1` with only a public bucket marks private uploads unavailable instead of
//!    leaking PII into a public bucket or ephemeral disk.
//! 5. Local default sites without Cloud env vars remain 100% identical to `v0.4.4`.
//! 6. `LARAVEL_CLOUD=1` + `PORT=8080` resolves `Server::from_env` to `("::", 8080)`, leaves
//!    Cloud host trust active on multi-site, trusts Cloud LB `X-Forwarded-Host` in trailing-slash
//!    redirects, and suppresses false-positive `https_without_trusted_proxies` upgrade advisories.

use std::fs;
use std::sync::Arc;

use app::compat::cloud::{
    MediaStorageTarget, PrivateUploadsTarget, ResolvedStorageTopology,
    ensure_postgres_connection_from_db_vars, sync_stoke_disks_to_laravel_filesystems,
};
use app::console::upgrade::checks::run_compatibility_checks;
use app::http::middleware::security_headers::StokeSecurityHeaders;
use app::http::middleware::trailing_slash::wrap_public_router_with_config;
use app::state::AppState;
use laravel::config::database::{Source as DbSource, SslMode};
use laravel::config::server::Server;
use laravel::config::{Config, Env};
use laravel::http::header::{CONTENT_SECURITY_POLICY, HOST, LOCATION};
use laravel::http::{Method, StatusCode};
use stoke_core::config::StokeConfig;
use tempfile::TempDir;
use tower::ServiceExt as _;

const CLOUD_DISKS_PUBLIC_AND_PRIVATE: &str = r#"[
  {
    "disk": "r2_media",
    "access_key_id": "pub-key",
    "access_key_secret": "pub-secret",
    "bucket": "stoke-media-pub",
    "url": "https://media.fieldnotes.laravel.cloud/assets",
    "endpoint": "https://0123456789abcdef.r2.cloudflarestorage.com",
    "region": "auto",
    "is_default": true
  },
  {
    "disk": "r2_private",
    "access_key_id": "priv-key",
    "access_key_secret": "priv-secret",
    "bucket": "stoke-uploads-priv",
    "url": null,
    "endpoint": "https://0123456789abcdef.r2.cloudflarestorage.com",
    "region": "auto",
    "is_default": false
  }
]"#;

const CLOUD_DISKS_PUBLIC_ONLY: &str = r#"[
  {
    "disk": "r2_media",
    "access_key_id": "pub-key",
    "access_key_secret": "pub-secret",
    "bucket": "stoke-media-pub",
    "url": "https://media.fieldnotes.laravel.cloud",
    "endpoint": "https://0123456789abcdef.r2.cloudflarestorage.com",
    "region": "auto",
    "is_default": true
  }
]"#;

#[test]
fn split_postgres_env_vars_build_typed_connection_with_cloud_ssl_require_and_statement_cache() {
    let env = Env::from_iter([
        ("LARAVEL_CLOUD", "1"),
        ("DB_CONNECTION", "pgsql"),
        ("DB_HOST", "ep-cool-forest-1234.us-east-2.aws.neon.tech"),
        ("DB_PORT", "5432"),
        ("DB_DATABASE", "fieldnotes"),
        ("DB_USERNAME", "cloud_user"),
        ("DB_PASSWORD", "super-secret-pass"),
        ("DB_MAX_CONNECTIONS", "15"),
        ("STOKE_DB_STATEMENT_CACHE_CAPACITY", "0"),
    ]);
    let mut config = Config::from_env(&env);
    ensure_postgres_connection_from_db_vars(&mut config, &env)
        .expect("split postgres env vars should synthesize connection");

    assert_eq!(config.database.default, "pgsql");
    let conn = config
        .database
        .connections
        .get("pgsql")
        .expect("pgsql connection must be registered");
    assert_eq!(conn.max_connections, 15);
    let DbSource::Postgres(ref opts) = conn.source else {
        panic!("expected typed Source::Postgres connection");
    };
    assert_eq!(opts.host, "ep-cool-forest-1234.us-east-2.aws.neon.tech");
    assert_eq!(opts.port, 5432);
    assert_eq!(opts.database.as_deref(), Some("fieldnotes"));
    assert_eq!(opts.username, "cloud_user");
    assert_eq!(opts.password.as_deref(), Some("super-secret-pass"));
    assert_eq!(opts.ssl_mode, SslMode::Require);
    assert_eq!(opts.statement_cache_capacity, 0);

    // Non-cloud defaults to SslMode::Prefer unless DB_SSLMODE is explicitly given.
    let local_env = Env::from_iter([
        ("DB_CONNECTION", "postgres"),
        ("DB_HOST", "127.0.0.1"),
        ("DB_DATABASE", "stoke_local"),
    ]);
    let mut local_cfg = Config::from_env(&local_env);
    ensure_postgres_connection_from_db_vars(&mut local_cfg, &local_env).unwrap();
    let DbSource::Postgres(ref local_opts) = local_cfg.database.connections["postgres"].source
    else {
        panic!("expected typed Source::Postgres");
    };
    assert_eq!(local_opts.ssl_mode, SslMode::Prefer);

    // Invalid DB_PORT or DB_SSLMODE fails closed.
    let bad_ssl = Env::from_iter([
        ("DB_CONNECTION", "pgsql"),
        ("DB_HOST", "db.internal"),
        ("DB_SSLMODE", "insecure-typo"),
    ]);
    let mut bad_cfg = Config::from_env(&bad_ssl);
    assert!(ensure_postgres_connection_from_db_vars(&mut bad_cfg, &bad_ssl).is_err());

    let bad_port = Env::from_iter([
        ("DB_CONNECTION", "pgsql"),
        ("DB_HOST", "db.internal"),
        ("DB_PORT", "0"),
    ]);
    let mut bad_port_cfg = Config::from_env(&bad_port);
    assert!(ensure_postgres_connection_from_db_vars(&mut bad_port_cfg, &bad_port).is_err());
}

#[test]
fn explicit_database_url_takes_precedence_over_split_db_vars() {
    let env = Env::from_iter([
        ("LARAVEL_CLOUD", "1"),
        ("DB_CONNECTION", "pgsql"),
        ("DATABASE_URL", "postgres://url_user:url_pass@url-host:5432/url_db"),
        ("DB_HOST", "split-host-should-be-ignored"),
        ("DB_DATABASE", "split_db"),
    ]);
    let mut config = Config::from_env(&env);
    ensure_postgres_connection_from_db_vars(&mut config, &env)
        .expect("DATABASE_URL should be preserved cleanly");

    let conn = config
        .database
        .connections
        .get("pgsql")
        .expect("pgsql connection must exist");
    let DbSource::Url(ref url) = conn.source else {
        panic!("expected DATABASE_URL Source::Url to take precedence over split DB_* vars");
    };
    assert!(url.contains("url-host"));
    assert!(!url.contains("split-host"));
}

#[test]
fn laravel_cloud_disk_config_auto_wires_public_media_private_uploads_and_csp_origins() {
    let env = Env::from_iter([
        ("LARAVEL_CLOUD", "1"),
        ("LARAVEL_CLOUD_DISK_CONFIG", CLOUD_DISKS_PUBLIC_AND_PRIVATE),
    ]);
    let mut config = Config::from_env(&env);
    let stoke_cfg = StokeConfig::default();
    sync_stoke_disks_to_laravel_filesystems(&mut config, &env, &stoke_cfg);

    let topology = ResolvedStorageTopology::resolve(&config, &env, &stoke_cfg)
        .expect("Laravel Cloud disk config should auto-wire cleanly without editing stoke.yaml");

    assert!(topology.media_is_remote);
    assert!(topology.media_is_public);
    assert_eq!(
        topology.media,
        MediaStorageTarget::Remote {
            disk_name: "r2_media".to_owned(),
            driver: "laravel_cloud".to_owned(),
            public_url: Some("https://media.fieldnotes.laravel.cloud/assets".to_owned()),
            is_public: true,
        }
    );
    assert_eq!(
        topology.raw_url_prefix,
        "https://media.fieldnotes.laravel.cloud/assets"
    );
    assert_eq!(
        topology.media_csp_origins,
        vec!["https://media.fieldnotes.laravel.cloud".to_owned()]
    );
    assert!(topology.private_uploads_is_remote);
    assert_eq!(
        topology.private_uploads,
        PrivateUploadsTarget::Remote {
            disk_name: "r2_private".to_owned(),
            key_prefix: "_private/form-uploads/".to_owned(),
        }
    );

    // CP CSP must include the R2 origin in both `img-src` and `media-src`.
    let headers = StokeSecurityHeaders::from_config_with_reverb_public_url("/cp", &config, None)
        .with_remote_media_origins(&topology.media_csp_origins);
    let csp = headers.build_cp_csp("testNonce123");
    assert!(
        csp.contains("img-src 'self' data: blob: https://media.fieldnotes.laravel.cloud;"),
        "expected img-src to allow Laravel Cloud bucket origin, got: {csp}"
    );
    assert!(
        csp.contains("media-src 'self' blob: https://media.fieldnotes.laravel.cloud;"),
        "expected media-src to allow Laravel Cloud bucket origin, got: {csp}"
    );
}

#[test]
fn private_form_uploads_fail_closed_on_public_bucket_and_ephemeral_cloud_without_private_disk() {
    // 1. Pointing `STOKE_FORMS_UPLOAD_DISK` at a public Laravel Cloud bucket must fail closed at boot.
    let bad_env = Env::from_iter([
        ("LARAVEL_CLOUD", "1"),
        ("LARAVEL_CLOUD_DISK_CONFIG", CLOUD_DISKS_PUBLIC_AND_PRIVATE),
        ("STOKE_FORMS_UPLOAD_DISK", "r2_media"),
    ]);
    let config = Config::from_env(&bad_env);
    let stoke_cfg = StokeConfig::load_from_str_with_env("", |k| bad_env.get::<String>(k))
        .expect("stoke config accepts disk handle name");
    let err = ResolvedStorageTopology::resolve(&config, &bad_env, &stoke_cfg)
        .expect_err("pointing STOKE_FORMS_UPLOAD_DISK at a public Laravel Cloud bucket must fail");
    assert!(
        err.contains("public Laravel Cloud bucket"),
        "unexpected error: {err}"
    );

    // 2. Pointing `STOKE_FORMS_UPLOAD_DISK` at local `public` disk fails closed right in StokeConfig validation.
    let local_public_err = StokeConfig::load_from_str_with_env("", |k| {
        (k == "STOKE_FORMS_UPLOAD_DISK").then(|| "public".to_owned())
    })
    .expect_err("STOKE_FORMS_UPLOAD_DISK=public must fail closed");
    assert!(local_public_err.to_string().contains("private"));

    // 3. `LARAVEL_CLOUD=1` with ONLY a public bucket must NEVER leak private uploads into it.
    let pub_only_env = Env::from_iter([
        ("LARAVEL_CLOUD", "1"),
        ("LARAVEL_CLOUD_DISK_CONFIG", CLOUD_DISKS_PUBLIC_ONLY),
    ]);
    let pub_only_cfg = Config::from_env(&pub_only_env);
    let topology = ResolvedStorageTopology::resolve(&pub_only_cfg, &pub_only_env, &StokeConfig::default())
        .expect("boot succeeds while marking private uploads unavailable");
    assert!(topology.media_is_remote);
    assert_eq!(topology.media.disk_name(), "r2_media");
    assert!(!topology.private_uploads_is_remote);
    assert_eq!(
        topology.private_uploads,
        PrivateUploadsTarget::UnavailableOnEphemeralCloud
    );
}

#[test]
fn local_default_site_without_cloud_env_matches_v044_behavior() {
    let env = Env::default();
    let config = Config::from_env(&env);
    let stoke_cfg = StokeConfig::default();

    let topology = ResolvedStorageTopology::resolve(&config, &env, &stoke_cfg)
        .expect("local default topology resolves cleanly");
    assert!(!topology.media_is_remote);
    assert!(topology.media_is_public);
    assert_eq!(topology.raw_url_prefix, "/assets");
    assert!(topology.media_csp_origins.is_empty());
    assert!(!topology.private_uploads_is_remote);
    assert_eq!(
        topology.private_uploads,
        PrivateUploadsTarget::Local {
            root_rel: "storage/app/private/form-uploads".to_owned(),
        }
    );
}

#[test]
fn server_from_env_resolves_ipv6_wildcard_and_port_on_laravel_cloud() {
    let env = Env::from_iter([("LARAVEL_CLOUD", "1"), ("PORT", "8080")]);
    let server = Server::from_env(&env);
    assert_eq!(server.host, "::");
    assert_eq!(server.port, 8080);

    // Explicit SERVER_HOST / SERVER_PORT still override when supplied.
    let explicit = Env::from_iter([
        ("LARAVEL_CLOUD", "1"),
        ("PORT", "8080"),
        ("SERVER_HOST", "127.0.0.1"),
        ("SERVER_PORT", "9090"),
    ]);
    let explicit_server = Server::from_env(&explicit);
    assert_eq!(explicit_server.host, "127.0.0.1");
    assert_eq!(explicit_server.port, 9090);
}

#[tokio::test]
async fn laravel_cloud_boot_wires_app_state_csp_proxy_trust_and_upgrade_checks() {
    let dir = TempDir::new().expect("temp site");
    let root = dir.path();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("content/collections/pages")).unwrap();
    fs::create_dir_all(root.join("templates")).unwrap();
    fs::write(
        root.join("config/stoke.yaml"),
        r#"brand:
  name: Fieldnotes Cloud
sites:
  - handle: en
    name: English
    locale: en
    url_prefix: /
    url: https://fieldnotes.example
    default: true
  - handle: fr
    name: French
    locale: fr
    url_prefix: /fr
    url: https://carnets.example
"#,
    )
    .unwrap();
    fs::write(
        root.join("content/collections/pages/collection.yaml"),
        "title: Pages\nroute: \"/{slug}\"\ntemplate: default.html\n",
    )
    .unwrap();
    fs::write(
        root.join("content/collections/pages/about.md"),
        "---\nid: 01J00000000000000000000001\ntitle: About\nslug: about\nstatus: published\n---\nHello cloud.\n",
    )
    .unwrap();
    fs::write(
        root.join("templates/default.html"),
        "<!doctype html><html><body>{{ entry.title }}</body></html>",
    )
    .unwrap();
    fs::write(
        root.join(".env"),
        "APP_ENV=production\nAPP_KEY=base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAPP_URL=https://fieldnotes.example\nLARAVEL_CLOUD=1\n",
    )
    .unwrap();

    // 1. Upgrade checks suppress the false-positive `https_without_trusted_proxies` info advisory on Laravel Cloud.
    let stoke_cfg = StokeConfig::load_from_file(root.join("config/stoke.yaml")).unwrap();
    let advisories = run_compatibility_checks(root, &stoke_cfg, false);
    assert!(
        !advisories
            .iter()
            .any(|a| a.code == "https_without_trusted_proxies"),
        "expected LARAVEL_CLOUD=1 to suppress https_without_trusted_proxies advisory, got: {advisories:?}"
    );

    // 2. Full Laravel Rust Application boot with LARAVEL_CLOUD=1 + LARAVEL_CLOUD_DISK_CONFIG:
    //    - Auto-wires R2 media & private upload buckets into AppState
    //    - Preserves Laravel Cloud host trust on *.laravel.cloud vanity domains even on multi-site
    //    - Honors Cloud LB X-Forwarded-Host in TrailingSlashLayerState
    //    - Emits R2 origin in Control Panel CSP img-src / media-src
    let app = app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "production"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("APP_URL", "https://fieldnotes.example"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("LARAVEL_CLOUD", "1"),
            ("LARAVEL_CLOUD_DISK_CONFIG", CLOUD_DISKS_PUBLIC_AND_PRIVATE),
        ])
        .create();
    app.boot()
        .await
        .expect("Laravel Cloud application should boot cleanly");
    assert!(app.config().app.laravel_cloud);
    assert_eq!(app.config().app.env, laravel::config::app::Environment::Production);

    let state = app.resolve::<AppState>().await;
    assert!(state.uses_remote_storage());
    assert!(state.uses_any_remote_storage());
    assert_eq!(state.media_service.disk_name(), "r2_media");
    assert_eq!(
        state.storage_topology.private_uploads,
        PrivateUploadsTarget::Remote {
            disk_name: "r2_private".to_owned(),
            key_prefix: "_private/form-uploads/".to_owned(),
        }
    );

    let router = wrap_public_router_with_config(
        app.clone().into_router(),
        Arc::new((*state).clone()),
        app.config(),
    );

    // Request arriving on a `*.laravel.cloud` vanity domain via Cloud ingress (no forged
    // `X-Forwarded-Host`) must NOT be rejected with 400 Bad Request by TrustHosts and must
    // canonicalize `/about/` -> 301 `/about` -> 200 OK.
    let redirect_req = laravel::axum::http::Request::builder()
        .method(Method::GET)
        .uri("/about/")
        .header(HOST, "preview-abc.laravel.cloud")
        .body(laravel::axum::body::Body::empty())
        .unwrap();
    let redirect_res = router.clone().oneshot(redirect_req).await.unwrap();
    assert_eq!(
        redirect_res.status(),
        StatusCode::MOVED_PERMANENTLY,
        "expected Cloud ingress *.laravel.cloud trailing-slash 301 redirect"
    );
    assert_eq!(
        redirect_res.headers().get(LOCATION).and_then(|v| v.to_str().ok()),
        Some("/about")
    );

    let canonical_req = laravel::axum::http::Request::builder()
        .method(Method::GET)
        .uri("/about")
        .header(HOST, "preview-abc.laravel.cloud")
        .body(laravel::axum::body::Body::empty())
        .unwrap();
    let canonical_res = router.clone().oneshot(canonical_req).await.unwrap();
    assert_eq!(
        canonical_res.status(),
        StatusCode::OK,
        "expected canonical /about on *.laravel.cloud to render 200 OK"
    );

    // Forged `X-Forwarded-Host` arriving through the trusted Cloud ingress proxy MUST NOT get a
    // 301 from TrailingSlashLayerState and MUST fail closed (400 Bad Request) in TrustHosts
    // (Finding #6).
    let mut spoofed_req = laravel::axum::http::Request::builder()
        .method(Method::GET)
        .uri("/about/")
        .header(HOST, "internal-pod.local")
        .header("x-forwarded-host", "evil.example")
        .header("x-forwarded-proto", "https")
        .body(laravel::axum::body::Body::empty())
        .unwrap();
    spoofed_req
        .extensions_mut()
        .insert(laravel::axum::extract::ConnectInfo(
            std::net::SocketAddr::from(([10, 0, 0, 1], 44321)),
        ));
    let spoofed_res = router.clone().oneshot(spoofed_req).await.unwrap();
    assert_eq!(
        spoofed_res.status(),
        StatusCode::BAD_REQUEST,
        "forged X-Forwarded-Host must fail closed with 400 Bad Request"
    );

    // Health check `/up` works on `*.laravel.cloud` vanity domain.
    let up_req = laravel::axum::http::Request::builder()
        .method(Method::GET)
        .uri("/up")
        .header(HOST, "preview-abc.laravel.cloud")
        .body(laravel::axum::body::Body::empty())
        .unwrap();
    let up_res = router.clone().oneshot(up_req).await.unwrap();
    assert_eq!(up_res.status(), StatusCode::OK);

    // CP login page includes the R2 public URL origin in CSP `img-src` and `media-src`.
    let cp_req = laravel::axum::http::Request::builder()
        .method(Method::GET)
        .uri("/cp/login")
        .header(HOST, "preview-abc.laravel.cloud")
        .body(laravel::axum::body::Body::empty())
        .unwrap();
    let cp_res = router.oneshot(cp_req).await.unwrap();
    let csp = cp_res
        .headers()
        .get(CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .expect("CP HTML response must include Content-Security-Policy");
    assert!(
        csp.contains("img-src 'self' data: blob: https://media.fieldnotes.laravel.cloud;"),
        "expected CP CSP img-src to include R2 origin, got: {csp}"
    );
    assert!(
        csp.contains("media-src 'self' blob: https://media.fieldnotes.laravel.cloud;"),
        "expected CP CSP media-src to include R2 origin, got: {csp}"
    );

    // 3. End-to-end boot MUST fail closed when STOKE_FORMS_UPLOAD_DISK points at a public Cloud bucket.
    let bad_app = app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "production"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("APP_URL", "https://fieldnotes.example"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("LARAVEL_CLOUD", "1"),
            ("LARAVEL_CLOUD_DISK_CONFIG", CLOUD_DISKS_PUBLIC_AND_PRIVATE),
            ("STOKE_FORMS_UPLOAD_DISK", "r2_media"),
        ])
        .create();
    let boot_err = bad_app
        .boot()
        .await
        .expect_err("boot must fail closed when STOKE_FORMS_UPLOAD_DISK points at a public bucket");
    assert!(
        boot_err.to_string().contains("public Laravel Cloud bucket"),
        "unexpected boot error: {boot_err}"
    );
}

#[test]
fn cloud_boot_hardening_db_tls_statement_cache_private_s3_and_csp_guard() {
    use app::compat::cloud::extract_clean_csp_origin;

    // 1. DATABASE_URL + STOKE_DB_STATEMENT_CACHE_CAPACITY=0 injects query param (Finding #7).
    let env_url = Env::from_iter([
        ("DB_CONNECTION", "pgsql"),
        (
            "DATABASE_URL",
            "postgres://u:p@pgbouncer.internal:5432/stoke?sslmode=require",
        ),
        ("STOKE_DB_STATEMENT_CACHE_CAPACITY", "0"),
    ]);
    let mut cfg_url = Config::from_env(&env_url);
    ensure_postgres_connection_from_db_vars(&mut cfg_url, &env_url)
        .expect("statement cache capacity applied to DATABASE_URL");
    let conn = cfg_url.database.connections.get("pgsql").expect("pgsql");
    match &conn.source {
        DbSource::Url(u) => {
            assert!(
                u.contains("statement_cache_capacity=0"),
                "expected statement_cache_capacity=0 in URL, got: {u}"
            );
            assert!(
                u.contains("sslmode=require"),
                "existing sslmode query param must be preserved: {u}"
            );
        }
        other => panic!("expected DbSource::Url, got {other:?}"),
    }

    // 2. DB_SSLROOTCERT=system upgrades omitted sslmode to VerifyFull with ssl_root_cert=None;
    //    custom DB_SSLROOTCERT without DB_SSLMODE upgrades to VerifyFull; Unix socket and
    //    bracketed IPv6 DB_HOST are normalized (Finding #9).
    let env_sys_ca = Env::from_iter([
        ("DB_CONNECTION", "pgsql"),
        ("DB_HOST", "[2001:db8::1]"),
        ("DB_DATABASE", "stoke"),
        ("DB_USERNAME", "stoke"),
        ("DB_SSLROOTCERT", "system"),
    ]);
    let mut cfg_sys_ca = Config::from_env(&env_sys_ca);
    ensure_postgres_connection_from_db_vars(&mut cfg_sys_ca, &env_sys_ca)
        .expect("system CA config");
    match &cfg_sys_ca.database.connections["pgsql"].source {
        DbSource::Postgres(pg) => {
            assert_eq!(pg.host, "2001:db8::1");
            assert_eq!(pg.ssl_mode, SslMode::VerifyFull);
            assert!(pg.ssl_root_cert.is_none());
        }
        other => panic!("expected DbSource::Postgres, got {other:?}"),
    }

    let env_sock_ca = Env::from_iter([
        ("DB_CONNECTION", "pgsql"),
        ("DB_HOST", "/var/run/postgresql"),
        ("DB_DATABASE", "stoke"),
        ("DB_USERNAME", "stoke"),
        ("DB_SSLROOTCERT", "/etc/ssl/certs/ca.pem"),
    ]);
    let mut cfg_sock_ca = Config::from_env(&env_sock_ca);
    ensure_postgres_connection_from_db_vars(&mut cfg_sock_ca, &env_sock_ca)
        .expect("socket + custom CA config");
    match &cfg_sock_ca.database.connections["pgsql"].source {
        DbSource::Postgres(pg) => {
            assert_eq!(
                pg.socket.as_deref(),
                Some(std::path::Path::new("/var/run/postgresql"))
            );
            assert_eq!(pg.ssl_mode, SslMode::VerifyFull);
            assert_eq!(
                pg.ssl_root_cert.as_deref(),
                Some(std::path::Path::new("/etc/ssl/certs/ca.pem"))
            );
        }
        other => panic!("expected DbSource::Postgres, got {other:?}"),
    }

    // 3. Shared public media + private uploads S3 bucket MUST fail closed (Finding #1).
    let env_shared_s3 = Env::from_iter([
        ("FILESYSTEM_DISK", "s3"),
        ("AWS_ACCESS_KEY_ID", "k"),
        ("AWS_SECRET_ACCESS_KEY", "s"),
        ("AWS_DEFAULT_REGION", "us-east-1"),
        ("AWS_BUCKET", "acme-shared"),
        ("STOKE_FORMS_UPLOAD_DISK", "s3"),
    ]);
    let mut cfg_shared_s3 = Config::from_env(&env_shared_s3);
    let default_stoke = StokeConfig::default();
    sync_stoke_disks_to_laravel_filesystems(&mut cfg_shared_s3, &env_shared_s3, &default_stoke);
    let shared_err =
        ResolvedStorageTopology::resolve(&cfg_shared_s3, &env_shared_s3, &default_stoke)
            .expect_err("sharing public media S3 bucket with private uploads must fail closed");
    assert!(
        shared_err.contains("public media"),
        "unexpected error: {shared_err}"
    );

    // 4. STOKE_MEDIA_DISK pointing at a `visibility: private` S3 disk preserves `is_public=false`,
    //    never inherits ambient `AWS_URL`, and emits no CSP origin (Findings #2, #8, #15).
    let stoke_private_s3: StokeConfig = serde_saphyr::from_str(
        r#"
storage:
  default_disk: public
  disks:
    vault:
      driver: s3
      bucket: acme-vault
      region: us-east-1
      visibility: private
"#,
    )
    .expect("parse private S3 stoke.yaml");
    let env_priv_media = Env::from_iter([
        ("STOKE_MEDIA_DISK", "vault"),
        ("AWS_ACCESS_KEY_ID", "k"),
        ("AWS_SECRET_ACCESS_KEY", "s"),
        ("AWS_DEFAULT_REGION", "us-east-1"),
        ("AWS_URL", "https://cdn.ambient.example"),
        ("AWS_PREFIX", "ambient-prefix"),
    ]);
    let mut cfg_priv_media = Config::from_env(&env_priv_media);
    sync_stoke_disks_to_laravel_filesystems(
        &mut cfg_priv_media,
        &env_priv_media,
        &stoke_private_s3,
    );
    let topo_priv =
        ResolvedStorageTopology::resolve(&cfg_priv_media, &env_priv_media, &stoke_private_s3)
            .expect("private S3 media disk resolves cleanly");
    assert!(!topo_priv.media.is_public(), "private S3 disk must never become public");
    assert!(
        topo_priv.media_csp_origins.is_empty(),
        "private S3 media disk must not inherit ambient AWS_URL into CSP: {:?}",
        topo_priv.media_csp_origins
    );

    // 5. Wildcard and non-ASCII CSP origins fail closed (Finding #10).
    assert_eq!(extract_clean_csp_origin("https://*"), None);
    assert_eq!(extract_clean_csp_origin("https://*.evil.example"), None);
    assert_eq!(extract_clean_csp_origin("https://%2A.evil.example"), None);
    assert_eq!(
        extract_clean_csp_origin("https://media.fieldnotes.laravel.cloud/assets"),
        Some("https://media.fieldnotes.laravel.cloud".to_owned())
    );

    // 6. Distinct disk handles sharing a bucket via differently formatted endpoints (trailing slash,
    //    uppercase host, explicit :443, or AWS default None vs s3.<region>.amazonaws.com) MUST fail closed!
    let stoke_same_bucket_diff_handles: StokeConfig = serde_saphyr::from_str(
        r#"
storage:
  default_disk: media_s3
  private_uploads_disk: forms_s3
  disks:
    media_s3:
      driver: s3
      bucket: acme-shared-norm
      region: auto
      endpoint: "https://ACCT.R2.CLOUDFLARESTORAGE.COM:443/"
      visibility: public
    forms_s3:
      driver: s3
      bucket: acme-shared-norm
      region: auto
      endpoint: "https://acct.r2.cloudflarestorage.com"
      visibility: private
"#,
    )
    .expect("parse dual handle config");
    let env_norm = Env::from_iter([
        ("AWS_ACCESS_KEY_ID", "k"),
        ("AWS_SECRET_ACCESS_KEY", "s"),
    ]);
    let mut cfg_norm = Config::from_env(&env_norm);
    sync_stoke_disks_to_laravel_filesystems(&mut cfg_norm, &env_norm, &stoke_same_bucket_diff_handles);
    let norm_err = ResolvedStorageTopology::resolve(
        &cfg_norm,
        &env_norm,
        &stoke_same_bucket_diff_handles,
    )
    .expect_err("distinct disk handles targeting same bucket with different endpoint casing/slash/:443 must fail closed");
    assert!(norm_err.contains("cannot share a public media bucket"), "{norm_err}");

    // 7. Local private uploads root inside `public/` or overlapping public local media MUST fail closed!
    let stoke_local_public_leak: StokeConfig = serde_saphyr::from_str(
        r#"
storage:
  default_disk: public
  private_uploads_disk: bad_private
  disks:
    public:
      driver: local
      root: storage/app/public/assets
      visibility: public
    bad_private:
      driver: local
      root: public/uploads
      visibility: private
"#,
    )
    .expect("parse local leak config");
    let env_empty = Env::from_iter(std::iter::empty::<(&str, &str)>());
    let cfg_empty = Config::from_env(&env_empty);
    let local_err = ResolvedStorageTopology::resolve(
        &cfg_empty,
        &env_empty,
        &stoke_local_public_leak,
    )
    .expect_err("private uploads inside public/ must fail closed");
    assert!(local_err.contains("public/"), "{local_err}");
}

#[tokio::test]
async fn p0_p1_isolated_storage_context_local_root_guards_and_remote_media_git_prefix() {
    use app::compat::cloud::{
        ResolvedStorageTopology, build_isolated_storage_context,
        resolve_workspace_storage_config, sync_stoke_disks_to_laravel_filesystems,
    };
    use app::state::{AppState, AppStateOptions};
    use laravel::config::{Config, Env};
    use std::collections::HashMap;
    use stoke_core::config::StokeConfig;

    // 1. Absolute private root overlapping `<root>/public`, overlapping default relative media
    //    root, containing `..`, or symlinked into `<root>/public` MUST all fail closed (#5).
    let ws = tempfile::TempDir::new().expect("temp ws");
    std::fs::create_dir_all(ws.path().join("public/uploads")).unwrap();
    std::fs::create_dir_all(ws.path().join("storage/app/public/assets")).unwrap();
    std::fs::create_dir_all(ws.path().join("storage/app/private")).unwrap();

    let env_empty = Env::from_iter(std::iter::empty::<(&str, &str)>());
    let cfg_empty = Config::from_env(&env_empty);

    // 1a. Absolute path inside `<root>/public/uploads`
    let abs_public_path = ws.path().join("public/uploads");
    let stoke_abs_pub: StokeConfig = serde_saphyr::from_str(&format!(
        r#"
storage:
  default_disk: public
  private_uploads_disk: abs_priv
  disks:
    public:
      driver: local
      root: storage/app/public/assets
      visibility: public
    abs_priv:
      driver: local
      root: "{}"
      visibility: private
"#,
        abs_public_path.display()
    ))
    .expect("parse abs public leak");
    let err = ResolvedStorageTopology::resolve_with_root(
        ws.path(),
        &cfg_empty,
        &env_empty,
        &stoke_abs_pub,
    )
    .expect_err("absolute private root inside <root>/public/ must fail closed");
    assert!(err.contains("public/"), "{err}");

    // 1b. Absolute path overlapping default relative public media root
    let abs_media_overlap = ws.path().join("storage/app/public/assets/nested");
    let stoke_abs_media: StokeConfig = serde_saphyr::from_str(&format!(
        r#"
storage:
  default_disk: public
  private_uploads_disk: abs_priv
  disks:
    public:
      driver: local
      root: storage/app/public/assets
      visibility: public
    abs_priv:
      driver: local
      root: "{}"
      visibility: private
"#,
        abs_media_overlap.display()
    ))
    .expect("parse abs media overlap");
    let err = ResolvedStorageTopology::resolve_with_root(
        ws.path(),
        &cfg_empty,
        &env_empty,
        &stoke_abs_media,
    )
    .expect_err("absolute private root overlapping relative public media root must fail closed");
    assert!(err.contains("overlap public local media root"), "{err}");

    // 1c. Absolute path containing `..` traversal
    let stoke_abs_dotdot: StokeConfig = serde_saphyr::from_str(
        r#"
storage:
  default_disk: public
  private_uploads_disk: abs_priv
  disks:
    public:
      driver: local
      root: storage/app/public/assets
      visibility: public
    abs_priv:
      driver: local
      root: "/srv/media/../media/uploads"
      visibility: private
"#,
    )
    .expect("parse abs dotdot");
    let err = ResolvedStorageTopology::resolve_with_root(
        ws.path(),
        &cfg_empty,
        &env_empty,
        &stoke_abs_dotdot,
    )
    .expect_err("absolute private root with `..` must fail closed");
    assert!(err.contains(".."), "{err}");

    // 1d. Symlinked local private root pointing into `<root>/public/uploads`
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            ws.path().join("public/uploads"),
            ws.path().join("storage/app/private/form-uploads"),
        )
        .expect("create symlink");
        let stoke_symlink_priv: StokeConfig = serde_saphyr::from_str(
            r#"
storage:
  default_disk: public
  private_uploads_disk: local_priv
  disks:
    public:
      driver: local
      root: storage/app/public/assets
      visibility: public
    local_priv:
      driver: local
      root: storage/app/private/form-uploads
      visibility: private
"#,
        )
        .expect("parse symlink priv");
        let err = ResolvedStorageTopology::resolve_with_root(
            ws.path(),
            &cfg_empty,
            &env_empty,
            &stoke_symlink_priv,
        )
        .expect_err("symlinked local private root pointing into public/ must fail closed");
        assert!(err.contains("public/"), "{err}");
    }

    // 2. `build_isolated_storage_context` uses `replace_env` and never panics on custom host env (#2).
    let cloud_disk_json = r#"[{"disk":"r2_pub","driver":"s3","bucket":"pub-bucket","access_key_id":"k","access_key_secret":"s","endpoint":"https://acct.r2.cloudflarestorage.com","url":"https://cdn.example.com","is_default":true}]"#;
    let mut target_env = HashMap::new();
    target_env.insert("LARAVEL_CLOUD".to_owned(), "1".to_owned());
    target_env.insert("LARAVEL_CLOUD_DISK_CONFIG".to_owned(), cloud_disk_json.to_owned());
    target_env.insert("MAIL_MAILER".to_owned(), "smtp".to_owned());
    let mut stoke_remote_track = StokeConfig::default();
    stoke_remote_track.git.track_media = true;
    let (topology, filesystems, is_cloud) =
        resolve_workspace_storage_config(ws.path(), &target_env, &stoke_remote_track)
            .expect("resolve remote cloud storage config");
    assert!(is_cloud);
    assert!(topology.media_is_remote);
    let isolated_ctx = build_isolated_storage_context(ws.path(), filesystems)
        .await
        .expect("isolated storage context must succeed cleanly");
    let has_r2_pub = isolated_ctx
        .scope(async { laravel::storage::disk("r2_pub").is_ok() })
        .await;
    assert!(has_r2_pub, "isolated context must expose target workspace's r2_pub disk");

    // 3. `build_git_service` returns `None` media prefix when `storage_topology.media_is_remote`
    //    is true, even though `config/stoke.yaml` keeps default local disk + `git.track_media: true` (#4).
    let state = AppState::try_from_config_with_options(
        ws.path(),
        stoke_remote_track,
        std::sync::Arc::from(&b"test-signing-key-32-bytes-minimum"[..]),
        AppStateOptions::default().with_storage_topology(topology),
    )
    .expect("build AppState with remote media topology");
    assert_eq!(
        state.git_service.allowed_media_prefix_async().await,
        None,
        "remote media storage must disable local git media tracking prefix"
    );

    // Keep sync_stoke_disks_to_laravel_filesystems referenced in this test scope.
    let _ = sync_stoke_disks_to_laravel_filesystems;
}
