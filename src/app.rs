use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use laravel::Application;
use laravel::config::app::Environment;
use laravel::config::database::{ConnectionConfig as DbConnectionConfig, Source as DbSource};
use laravel::config::filesystems::{S3Credentials, S3Disk};
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::{ApplicationBuilder, ServiceProvider};
use laravel::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, HeaderName, HeaderValue, X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::middleware::TokenMismatch;
use laravel::http::{IntoResponse, Redirect, Response, StatusCode};
use laravel::model::Users;
use laravel::time::ToSpan;
use stoke_core::config::{ConfigError, MAX_AUTH_REMEMBER_DAYS, StokeConfig};
use stoke_core::store::ContentWatcher;
use stoke_templates::TemplateWatcher;

use crate::console::PruneRetentionConfig;
use crate::http::errors::{
    ApiErrorFormat, JsonErrorEnvelope, cp_json_error, format_handled_error,
    log_reported_server_error,
};
use crate::http::handlers::cp::shared::ReverbPublicUrl;
use crate::http::middleware::html_cache::spawn_store_invalidation_listener;
use crate::http::middleware::mcp_auth::McpAuthState;
use crate::http::middleware::reverb_hardening::{ReverbHardeningEnv, ReverbHardeningMiddleware};
use crate::http::middleware::security_headers::StokeSecurityHeaders;
use crate::models::User;
use crate::routes;
use crate::services::auth_audit::register_auth_audit_listeners;
use crate::services::mcp_sinks::McpHttpRuntime;
use crate::services::webhooks::{
    WebhookDispatcher, WebhookDispatcherConfig, WebhooksConfig, register_webhook_job_listeners,
};
use crate::state::{AppState, resolve_media_signing_key_from_config};

/// Service provider that resolves the media HMAC signing key AFTER `laravel-rust` loads `.env`
/// (ensuring `STOKE_MEDIA_SIGNING_KEY` and `APP_KEY` from `.env` are honored and failing closed
/// outside `local`/`testing` environments) and propagates [`AppState`] initialization errors
/// cleanly through [`ServiceProvider::boot`] instead of panicking.
struct StokeCoreProvider {
    root_dir: PathBuf,
    stoke_config: StokeConfig,
    resolved_stoke_config: Arc<OnceLock<StokeConfig>>,
    resolved_key: Arc<OnceLock<Result<Arc<[u8]>, String>>>,
    resolved_mcp_env: Arc<OnceLock<(bool, Option<String>)>>,
    resolved_is_local_env: Arc<OnceLock<bool>>,
    resolved_reverb_public_url: Arc<OnceLock<Option<String>>>,
    resolved_reverb_hardening_env: Arc<OnceLock<ReverbHardeningEnv>>,
    resolved_prune_retention: Arc<OnceLock<PruneRetentionConfig>>,
    sqlite_parent_dir: Arc<OnceLock<PathBuf>>,
    content_watcher: OnceLock<ContentWatcher>,
    template_watcher: OnceLock<TemplateWatcher>,
    init_error: Arc<OnceLock<String>>,
}

impl StokeCoreProvider {
    fn new(
        root_dir: PathBuf,
        stoke_config: StokeConfig,
        resolved_stoke_config: Arc<OnceLock<StokeConfig>>,
        resolved_reverb_public_url: Arc<OnceLock<Option<String>>>,
        resolved_reverb_hardening_env: Arc<OnceLock<ReverbHardeningEnv>>,
    ) -> Self {
        Self {
            root_dir,
            stoke_config,
            resolved_stoke_config,
            resolved_key: Arc::new(OnceLock::new()),
            resolved_mcp_env: Arc::new(OnceLock::new()),
            resolved_is_local_env: Arc::new(OnceLock::new()),
            resolved_reverb_public_url,
            resolved_reverb_hardening_env,
            resolved_prune_retention: Arc::new(OnceLock::new()),
            sqlite_parent_dir: Arc::new(OnceLock::new()),
            content_watcher: OnceLock::new(),
            template_watcher: OnceLock::new(),
            init_error: Arc::new(OnceLock::new()),
        }
    }
}

/// Bridges Laravel-style `DB_CONNECTION=sqlite` + `DB_DATABASE=storage/stoke.sqlite` `.env`
/// configuration into `laravel-rust`'s `Config::database` when `DATABASE_URL` is not explicitly set.
fn ensure_sqlite_connection_from_db_database(
    config: &mut Config,
    env: &Env,
    root_dir: &Path,
) -> Option<PathBuf> {
    if config.database.default != "sqlite" || config.database.connections.contains_key("sqlite") {
        return None;
    }

    let db_database = env
        .get::<String>("DB_DATABASE")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())?;

    if db_database == ":memory:" {
        let mut conn = DbConnectionConfig::new("sqlite::memory:");
        conn.max_connections = 1;
        config.database.add_connection("sqlite", conn);
        return None;
    }

    if db_database.starts_with("sqlite:") {
        config
            .database
            .add_connection("sqlite", DbConnectionConfig::new(db_database));
        return None;
    }

    let resolved = if Path::new(&db_database).is_absolute() {
        PathBuf::from(&db_database)
    } else {
        root_dir.join(&db_database)
    };
    let parent_dir = resolved.parent().map(Path::to_path_buf);
    let url = if db_database.contains('?') {
        format!("sqlite://{}", resolved.display())
    } else {
        format!("sqlite://{}?mode=rwc", resolved.display())
    };
    config
        .database
        .add_connection("sqlite", DbConnectionConfig::new(url));
    parent_dir
}

/// Registers any S3 disks declared in `config/stoke.yaml` into `laravel-rust`'s
/// `Config::filesystems` with `S3Disk::{prefix, connect_timeout, timeout, endpoint, path_style,
/// public_url, credentials}` so [`crate::compat::storage::LaravelStorageDisk`] resolves them
/// cleanly through `laravel::storage::disk(...)`.
pub(crate) fn sync_stoke_disks_to_laravel_filesystems(
    config: &mut Config,
    env: &Env,
    stoke_config: &StokeConfig,
) {
    let env_prefix = env
        .get::<String>("AWS_PREFIX")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    let env_region = env
        .get::<String>("AWS_DEFAULT_REGION")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "us-east-1".to_owned());
    let env_endpoint = env
        .get::<String>("AWS_ENDPOINT")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    let env_public_url = env
        .get::<String>("AWS_URL")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    let env_path_style = env.get::<bool>("AWS_USE_PATH_STYLE_ENDPOINT").unwrap_or(false);
    let env_connect_timeout_ms = env
        .get::<u64>("AWS_CONNECT_TIMEOUT_MS")
        .or_else(|| env.get::<u64>("STOKE_S3_CONNECT_TIMEOUT_MS"))
        .filter(|&ms| ms > 0);
    let env_timeout_ms = env
        .get::<u64>("AWS_TIMEOUT_MS")
        .or_else(|| env.get::<u64>("STOKE_S3_TIMEOUT_MS"))
        .filter(|&ms| ms > 0);
    let env_credentials = match (
        env.get::<String>("AWS_ACCESS_KEY_ID"),
        env.get::<String>("AWS_SECRET_ACCESS_KEY"),
    ) {
        (Some(access_key), Some(secret_key))
            if !access_key.trim().is_empty() && !secret_key.trim().is_empty() =>
        {
            Some(S3Credentials {
                access_key,
                secret_key,
                session_token: env
                    .get::<String>("AWS_SESSION_TOKEN")
                    .filter(|v| !v.trim().is_empty()),
            })
        }
        _ => None,
    };

    for (disk_name, settings) in &stoke_config.storage.disks {
        if settings.driver != "s3" {
            continue;
        }
        let Some(bucket) = settings
            .bucket
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
        else {
            continue;
        };
        let region = settings
            .region
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| env_region.clone());

        let mut s3 = S3Disk::new(bucket, region);

        if let Some(prefix) = settings
            .prefix
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .or_else(|| env_prefix.clone())
        {
            s3 = s3.prefix(prefix);
        }

        if let Some(endpoint) = settings
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|ep| !ep.is_empty())
            .map(str::to_owned)
            .or_else(|| env_endpoint.clone())
        {
            s3 = s3.endpoint(endpoint);
        }

        if settings.path_style || env_path_style {
            s3 = s3.path_style();
        }

        if let Some(public_url) = settings
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_owned)
            .or_else(|| env_public_url.clone())
        {
            s3 = s3.public_url(public_url);
        }

        if let Some(ms) = settings.connect_timeout_ms.or(env_connect_timeout_ms)
            && let Ok(ms_i64) = i64::try_from(ms)
        {
            s3 = s3.connect_timeout(ms_i64.milliseconds());
        }

        if let Some(ms) = settings.timeout_ms.or(env_timeout_ms)
            && let Ok(ms_i64) = i64::try_from(ms)
        {
            s3 = s3.timeout(ms_i64.milliseconds());
        }

        s3.credentials = env_credentials.clone();

        config.filesystems.add_disk(disk_name.clone(), s3);
        if disk_name == &stoke_config.storage.default_disk {
            config.filesystems.default = disk_name.clone();
        }
    }
}

impl ServiceProvider for StokeCoreProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        if let Some(parent_dir) =
            ensure_sqlite_connection_from_db_database(config, env, &self.root_dir)
        {
            let _ = self.sqlite_parent_dir.set(parent_dir);
        }
        // Offline keyless commands (e.g. `stoke build --static`, `stoke skills:sync`) use
        // `#[command(isolated)]` cache locks. When `.env` sets `CACHE_STORE=database` on a fresh
        // static-only workspace whose SQLite file has not been migrated yet, fall back to the
        // in-process memory cache store so offline static builds never fail on a missing DB.
        if crate::console::is_keyless_cli_invocation(std::env::args_os())
            && config.cache.default == "database"
            && config
                .database
                .connections
                .get(&config.database.default)
                .is_none_or(|db_cfg| !connection_source_ready(&db_cfg.source, &self.root_dir))
        {
            config.cache.default = "memory".to_owned();
        }
        // Reload `config/stoke.yaml` AFTER `laravel-rust` has loaded `.env` and test
        // `.with_env(...)` overrides so `${APP_URL:-...}` and `STOKE_*` overrides resolve
        // against the active environment instead of only pre-dotenv process env.
        let config_path = self.root_dir.join("config/stoke.yaml");
        match StokeConfig::load_from_file_or_default_with_env(&config_path, |key| {
            env.get::<String>(key)
        }) {
            Ok(resolved_cfg) => {
                sync_stoke_disks_to_laravel_filesystems(config, env, &resolved_cfg);
                let _ = self.resolved_stoke_config.set(resolved_cfg);
            }
            Err(err) => {
                let _ = self
                    .init_error
                    .set(format!("invalid Stoke configuration: {err}"));
            }
        }
        let resolved = resolve_media_signing_key_from_config(config, env);
        let _ = self.resolved_key.set(resolved);
        let include_loopback = matches!(config.app.env, Environment::Local | Environment::Testing);
        let is_local_env = config.app.env == Environment::Local;
        let app_url = env.get::<String>("APP_URL");
        let _ = self.resolved_mcp_env.set((include_loopback, app_url.clone()));
        let _ = self.resolved_is_local_env.set(is_local_env);
        let reverb_public_url = env
            .get::<String>("STOKE_REVERB_PUBLIC_URL")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let _ = self.resolved_reverb_public_url.set(reverb_public_url);
        let reverb_hardening_env = ReverbHardeningEnv {
            explicit_app_url: app_url,
            extra_allowed_origins: env
                .get::<String>("STOKE_REVERB_ALLOWED_ORIGINS")
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty()),
            upgrade_rpm: env.get::<u32>("STOKE_REVERB_UPGRADE_RPM"),
            api_rpm: env.get::<u32>("STOKE_REVERB_API_RPM"),
        };
        let _ = self.resolved_reverb_hardening_env.set(reverb_hardening_env);
        let _ = self
            .resolved_prune_retention
            .set(PruneRetentionConfig::from_env(env));
    }

    fn register(&self, app: &mut Registrar) {
        let active_stoke_config = self
            .resolved_stoke_config
            .get()
            .cloned()
            .unwrap_or_else(|| self.stoke_config.clone());
        let signing_key = match self.resolved_key.get() {
            Some(Ok(key)) => Arc::clone(key),
            _ => Arc::from(&[][..]),
        };
        let (include_loopback, app_url) = self
            .resolved_mcp_env
            .get()
            .cloned()
            .unwrap_or((false, None));
        let reverb_public_url = self
            .resolved_reverb_public_url
            .get()
            .cloned()
            .flatten();
        app.instance(ReverbPublicUrl(reverb_public_url));
        app.instance(
            self.resolved_prune_retention
                .get()
                .cloned()
                .unwrap_or_default(),
        );
        let mcp_auth_state = Arc::new(McpAuthState::from_config(
            &active_stoke_config,
            app_url.as_deref(),
            include_loopback,
        ));
        app.instance(McpHttpRuntime::new(mcp_auth_state));
        app.instance(active_stoke_config.clone());
        let allow_vite_hmr = self.resolved_is_local_env.get().copied().unwrap_or(false);
        let webhooks_path = self.root_dir.join("config/webhooks.yaml");
        match WebhooksConfig::load_from_file_or_default(&webhooks_path) {
            Ok(webhooks_cfg) => {
                app.instance(WebhookDispatcher::from_config(
                    webhooks_cfg,
                    WebhookDispatcherConfig::default(),
                ));
            }
            Err(err) => {
                app.instance(WebhookDispatcher::new(
                    Vec::new(),
                    WebhookDispatcherConfig::default(),
                ));
                let _ = self.init_error.set(format!(
                    "failed to load {}: {err}",
                    webhooks_path.display()
                ));
            }
        }
        match AppState::try_from_config_with_signing_key_and_hmr(
            self.root_dir.clone(),
            active_stoke_config,
            signing_key,
            allow_vite_hmr,
        ) {
            Ok(state) => {
                app.instance(state.media_transform_state.clone());
                app.instance(state);
            }
            Err(err) => {
                let _ = self.init_error.set(err);
            }
        }
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let keyless_cli = crate::console::is_keyless_cli_invocation(std::env::args_os());
        if !keyless_cli
            && let Some(Err(msg)) = self.resolved_key.get()
        {
            return Err(std::io::Error::other(msg.clone()).into());
        }
        if let Some(msg) = self.init_error.get() {
            return Err(std::io::Error::other(msg.clone()).into());
        }
        if keyless_cli {
            return Ok(());
        }
        if let Some(parent_dir) = self.sqlite_parent_dir.get()
            && let Err(err) = std::fs::create_dir_all(parent_dir)
        {
            return Err(std::io::Error::other(format!(
                "failed to create SQLite database directory {}: {err}",
                parent_dir.display()
            ))
            .into());
        }
        if let Ok(state) = app.resolve::<AppState>().await {
            let _html_cache_task = spawn_store_invalidation_listener(
                Arc::clone(&state.html_cache),
                &state.content_store,
            );

            if let Err(err) = state.search_index().await {
                tracing::warn!(error = %err, "failed to pre-warm Control Panel FTS5 search index at boot");
            }

            let is_serve = crate::console::is_serve_invocation(std::env::args_os());
            if is_serve {
                warn_if_operational_tables_missing().await;

                match ContentWatcher::start(Arc::clone(&state.content_store)) {
                    Ok(watcher) => {
                        let _ = self.content_watcher.set(watcher);
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to start flat-file ContentWatcher");
                    }
                }
                match state.templates.watch() {
                    Ok(watcher) => {
                        let _ = self.template_watcher.set(watcher);
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to start MiniJinja TemplateWatcher");
                    }
                }
            }

            if let Ok(dispatcher) = app.resolve::<WebhookDispatcher>().await
                && dispatcher.has_active_endpoints()
            {
                let dispatcher_arc = Arc::new((*dispatcher).clone());
                let out_of_context_tx = if is_serve {
                    let (tx, rx) = tokio::sync::mpsc::channel(256);
                    let _webhook_worker = WebhookDispatcher::spawn_out_of_context_worker(
                        Arc::clone(&dispatcher_arc),
                        rx,
                    );
                    Some(tx)
                } else {
                    None
                };
                WebhookDispatcher::attach_store_hook(
                    dispatcher_arc,
                    &state.content_store,
                    out_of_context_tx,
                );
            }
        }
        Ok(())
    }
}

laravel::db::migrations!(fn migrations = "database/migrations");

/// Configure the Stoke Laravel Rust application anchored to the current working directory.
pub fn configure() -> ApplicationBuilder {
    let root_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    configure_with_root(root_dir)
}

/// Configure the Stoke Laravel Rust application anchored to an explicit workspace root.
///
/// Loads `config/stoke.yaml` once at boot, registers [`StokeCoreProvider`] so `AppState` and
/// `MediaTransformState` initialize AFTER `laravel-rust` loads `.env` (`APP_KEY` /
/// `STOKE_MEDIA_SIGNING_KEY`), mounts public routes statelessly via `routing.routes(...)`, and
/// mounts the Control Panel at `config.brand.cp_prefix` inside `routing.web(...)`.
pub fn configure_with_root(root_dir: impl Into<PathBuf>) -> ApplicationBuilder {
    let root_dir = root_dir.into();
    let config_path = root_dir.join("config/stoke.yaml");
    // Allow missing `${ENV_VAR}` placeholders before `laravel-rust` loads `.env`;
    // `StokeCoreProvider::config` reloads `config/stoke.yaml` against the full `Env`
    // and surfaces any still-missing variables cleanly via `boot()`.
    let stoke_config = match StokeConfig::load_from_file_or_default(&config_path) {
        Ok(cfg) => cfg,
        Err(ConfigError::MissingEnvVar { .. }) => StokeConfig::default(),
        Err(err) => panic!("invalid Stoke configuration: {err}"),
    };
    let fallback_cp_prefix = stoke_config.brand.cp_prefix.clone();
    let fallback_mcp_path = stoke_config.mcp.http_path.clone();
    let fallback_max_upload_bytes = stoke_config.media.max_upload_bytes;
    let fallback_remember_days = stoke_config.auth.remember_days;
    let fallback_stoke_for_reverb = stoke_config.clone();
    let resolved_stoke_config: Arc<OnceLock<StokeConfig>> = Arc::new(OnceLock::new());
    let resolved_for_auth = Arc::clone(&resolved_stoke_config);
    let resolved_for_routing = Arc::clone(&resolved_stoke_config);
    let resolved_for_errors = Arc::clone(&resolved_stoke_config);
    let resolved_for_headers = Arc::clone(&resolved_stoke_config);
    let resolved_for_reverb = Arc::clone(&resolved_stoke_config);
    let fallback_cp_for_routing = fallback_cp_prefix.clone();
    let fallback_cp_for_errors = fallback_cp_prefix.clone();
    let fallback_cp_for_headers = fallback_cp_prefix;
    let fallback_mcp_for_routing = fallback_mcp_path.clone();
    let fallback_mcp_for_errors = fallback_mcp_path;
    let resolved_reverb_public_url: Arc<OnceLock<Option<String>>> = Arc::new(OnceLock::new());
    let reverb_public_url_for_headers = Arc::clone(&resolved_reverb_public_url);
    let resolved_reverb_hardening_env: Arc<OnceLock<ReverbHardeningEnv>> =
        Arc::new(OnceLock::new());
    let reverb_env_for_middleware = Arc::clone(&resolved_reverb_hardening_env);

    Application::configure()
        .with_migrations(migrations())
        .with_auth(move |auth, _| {
            let remember_days = resolved_for_auth
                .get()
                .map_or(fallback_remember_days, |c| c.auth.remember_days)
                .clamp(1, MAX_AUTH_REMEMBER_DAYS);
            auth.session::<Users<User>>()
                .remember_for(i64::from(remember_days).days());
        })
        .with_events(|events, _| {
            register_auth_audit_listeners(events);
            register_webhook_job_listeners(events);
        })
        .with_providers(move |providers| {
            providers.add(StokeCoreProvider::new(
                root_dir,
                stoke_config,
                resolved_stoke_config,
                resolved_reverb_public_url,
                resolved_reverb_hardening_env,
            ));
        })
        .with_views(|views, _| {
            views.namespace("stoke", laravel::embed!("resources/views"));
        })
        .with_commands(|commands, _| {
            routes::console::register(commands);
        })
        .with_schedule(|schedule, _| {
            schedule
                .command("maintenance:prune")
                .daily()
                .without_overlapping();
        })
        .with_routing(move |routing, _| {
            let cp_prefix = resolved_for_routing
                .get()
                .map_or(fallback_cp_for_routing.as_str(), |c| {
                    c.brand.cp_prefix.as_str()
                })
                .to_owned();
            let mcp_path = resolved_for_routing
                .get()
                .map_or(fallback_mcp_for_routing.as_str(), |c| {
                    c.mcp.http_path.as_str()
                })
                .to_owned();
            let max_upload_bytes = resolved_for_routing
                .get()
                .map_or(fallback_max_upload_bytes, |c| c.media.max_upload_bytes);
            routing
                .routes(move |route| routes::api::mcp_routes(route, &mcp_path))
                .routes(routes::web::public_routes)
                .web(move |route| {
                    routes::web::cp_routes_with_upload_limit(route, &cp_prefix, max_upload_bytes)
                })
                .channels(routes::channels::routes)
                .api(routes::api::routes)
                .health("/up");
        })
        .with_errors(move |errors, _| {
            // Capture unresolved backtraces for 5xx failures and panics even when APP_DEBUG=false,
            // logging structured `error.frames()` strictly to server-side tracing.
            errors.capture_backtraces(true);
            errors.report_all(log_reported_server_error);

            let resolved_for_csrf = Arc::clone(&resolved_for_errors);
            let fallback_cp_for_csrf = fallback_cp_for_errors.clone();
            errors.render(move |_: &TokenMismatch, request, _| {
                let cp_prefix = resolved_for_csrf
                    .get()
                    .map_or(fallback_cp_for_csrf.as_str(), |c| {
                        c.brand.cp_prefix.as_str()
                    });
                if is_inertia_request(request) && is_inertia_cp_page_path(request.path(), cp_prefix)
                {
                    return Some(render_inertia_csrf_redirect(cp_prefix));
                }
                None
            });

            let resolved_for_errors = Arc::clone(&resolved_for_errors);
            let fallback_cp = fallback_cp_for_errors.clone();
            let fallback_mcp = fallback_mcp_for_errors.clone();
            errors.respond(move |response, error, request| {
                let cp_prefix = resolved_for_errors
                    .get()
                    .map_or(fallback_cp.as_str(), |c| c.brand.cp_prefix.as_str());
                if is_cp_request_path(request.path(), cp_prefix)
                    && is_missing_operational_table_error(error)
                {
                    return render_migrations_required_response(request);
                }
                let path = request.path();
                let mcp_path = resolved_for_errors
                    .get()
                    .map_or(fallback_mcp.as_str(), |c| c.mcp.http_path.as_str());
                // Ensure router-level MCP errors (such as 405 Method Not Allowed on PUT/PATCH
                // before `mcp_routes` middleware runs) use the MCP JSON envelope and keep `Allow`.
                if is_mcp_request_path(path, mcp_path) {
                    return format_handled_error(response, error, ApiErrorFormat::Mcp, false);
                }
                // Ensure router-level `/api/*` errors (such as 405 Method Not Allowed dispatched
                // before `middleware.api` runs) share Stoke's unified `{ error, message }` JSON contract.
                if (path == "/api" || path.starts_with("/api/"))
                    && !error.is::<laravel::validation::InvalidInput>()
                {
                    return format_handled_error(response, error, ApiErrorFormat::Api, false);
                }
                response
            });
        })
        .with_middleware(move |middleware, config| {
            let cp_prefix = resolved_for_headers
                .get()
                .map_or(fallback_cp_for_headers.as_str(), |c| {
                    c.brand.cp_prefix.as_str()
                });
            let reverb_public_url = reverb_public_url_for_headers
                .get()
                .and_then(|v| v.as_deref());
            middleware
                .remove::<laravel::http::middleware::SecurityHeaders>()
                .prepend(StokeSecurityHeaders::from_config_with_reverb_public_url(
                    cp_prefix,
                    config,
                    reverb_public_url,
                ))
                .api(|api| {
                    api.prepend(JsonErrorEnvelope::api());
                });
        })
        .with_reverb(move |reverb, config| {
            let active_stoke = resolved_for_reverb
                .get()
                .unwrap_or(&fallback_stoke_for_reverb);
            let env_overrides = reverb_env_for_middleware
                .get()
                .cloned()
                .unwrap_or_default();
            reverb.middleware(ReverbHardeningMiddleware::from_config(
                active_stoke,
                config,
                &env_overrides,
            ));
        })
}

const CORE_OPERATIONAL_TABLES: &[&str] = &["sessions", "users", "cache"];

const HEADER_X_ROBOTS_TAG: HeaderName = HeaderName::from_static("x-robots-tag");

/// Returns `true` when `source` can be probed without creating a new empty SQLite file on disk.
pub(crate) fn connection_source_ready(source: &DbSource, base_path: &Path) -> bool {
    match source {
        DbSource::Url(url) => sqlite_url_is_ready(url, base_path),
        DbSource::Sqlite(opts) => {
            if opts.in_memory {
                return true;
            }
            let filename = &opts.filename;
            let raw = filename.to_string_lossy();
            if raw == ":memory:" || raw.is_empty() {
                return true;
            }
            let resolved = if filename.is_absolute() {
                filename.clone()
            } else {
                base_path.join(filename)
            };
            resolved.is_file()
        }
        _ => true,
    }
}

/// Returns `true` for non-SQLite URLs, in-memory SQLite URLs, or file-backed SQLite URLs whose
/// backing database file already exists on disk.
pub(crate) fn sqlite_url_is_ready(url: &str, base_path: &Path) -> bool {
    let Some(rest) = url.strip_prefix("sqlite:") else {
        return true;
    };
    if rest.contains(":memory:") || rest.contains("mode=memory") {
        return true;
    }
    let path_part = rest.split('?').next().unwrap_or("");
    let path_str = path_part.strip_prefix("//").unwrap_or(path_part);
    if path_str.is_empty() || path_str == ":memory:" {
        return true;
    }
    let candidate = Path::new(path_str);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        base_path.join(candidate)
    };
    resolved.is_file()
}

async fn warn_if_operational_tables_missing() {
    let manager = laravel::db::manager();
    let default_name = manager.default_connection_name();
    let Ok(cfg) = manager.configuration(&default_name) else {
        return;
    };
    let base_path = laravel::config().app.base_path.clone();
    if !connection_source_ready(&cfg.source, &base_path) {
        tracing::warn!(
            "Operational database file does not exist yet. Run `stoke migrate --force` to enable the Control Panel."
        );
        return;
    }
    let Ok(conn) = manager.connection(&default_name) else {
        return;
    };
    let mut missing = Vec::new();
    for &table in CORE_OPERATIONAL_TABLES {
        match conn.schema().has_table(table).await {
            Ok(false) => missing.push(table),
            Ok(true) => {}
            Err(err) => {
                tracing::warn!(
                    table,
                    error = %err,
                    "could not verify operational database tables at startup"
                );
                return;
            }
        }
    }
    if !missing.is_empty() {
        tracing::warn!(
            missing_tables = ?missing,
            "Operational database tables are missing. Run `stoke migrate --force` to enable the Control Panel."
        );
    }
}

/// Returns `true` when the request carries the `X-Inertia` protocol header, matching
/// `inertia-laravel-rust`'s own header-presence detection.
pub(crate) fn is_inertia_request(request: &laravel::http::Request) -> bool {
    request.header("x-inertia").is_some()
}

fn normalize_cp_prefix(cp_prefix: &str) -> String {
    let trimmed = cp_prefix.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_owned();
    }
    if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    }
}

fn is_cp_request_path(path: &str, cp_prefix: &str) -> bool {
    let normalized = normalize_cp_prefix(cp_prefix);
    if normalized == "/" {
        return true;
    }
    path == normalized
        || path
            .strip_prefix(normalized.as_str())
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_mcp_request_path(path: &str, mcp_path: &str) -> bool {
    let trimmed = mcp_path.trim().trim_end_matches('/');
    let normalized = if trimmed.is_empty() {
        "/mcp".to_owned()
    } else if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    };
    path == normalized
}

/// Returns `true` strictly for Control Panel Inertia page routes under `cp_prefix`,
/// excluding `/broadcasting/auth` and non-Inertia CP sub-endpoints (`/api/*`, `/preview/*`,
/// `/assets/file/*`, `/favicon.svg`) even when `cp_prefix` is `"/"`.
fn is_inertia_cp_page_path(path: &str, cp_prefix: &str) -> bool {
    if path == "/broadcasting/auth" || path.starts_with("/broadcasting/") {
        return false;
    }

    let normalized = normalize_cp_prefix(cp_prefix);
    let subpath = if normalized == "/" {
        path
    } else if path == normalized {
        ""
    } else if let Some(rest) = path.strip_prefix(normalized.as_str())
        && rest.starts_with('/')
    {
        rest
    } else {
        return false;
    };

    !(subpath == "/favicon.svg"
        || subpath == "/api"
        || subpath.starts_with("/api/")
        || subpath == "/preview"
        || subpath.starts_with("/preview/")
        || subpath == "/assets/file"
        || subpath.starts_with("/assets/file/"))
}

fn normalize_extracted_table_name(raw: &str) -> &str {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '[' | ']' | ';'));
    let unqualified = trimmed.rsplit('.').next().unwrap_or(trimmed);
    unqualified.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '[' | ']'))
}

fn extract_missing_table_name(message: &str) -> Option<&str> {
    // SQLite: "no such table: main.sessions" / "no such table: sessions"
    if let Some(idx) = message.find("no such table:") {
        let after = message[idx + "no such table:".len()..].trim_start();
        let token = after
            .split(|c: char| c.is_whitespace() || matches!(c, ')' | ',' | ';'))
            .next()?;
        let table = normalize_extracted_table_name(token);
        if !table.is_empty() {
            return Some(table);
        }
    }

    // PostgreSQL: `relation "public.sessions" does not exist` / `relation "sessions" does not exist`
    if let Some(idx) = message.find("relation \"") {
        let after = &message[idx + "relation \"".len()..];
        if let Some(end_quote) = after.find('"') {
            let tail = &after[end_quote + 1..];
            if tail.trim_start().starts_with("does not exist") {
                let table = normalize_extracted_table_name(&after[..end_quote]);
                if !table.is_empty() {
                    return Some(table);
                }
            }
        }
    }

    // MySQL / MariaDB: `table 'stoke.sessions' doesn't exist`
    if let Some(idx) = message.find("table '") {
        let after = &message[idx + "table '".len()..];
        if let Some(end_quote) = after.find('\'') {
            let tail = &after[end_quote + 1..];
            if tail.trim_start().starts_with("doesn't exist") {
                let table = normalize_extracted_table_name(&after[..end_quote]);
                if !table.is_empty() {
                    return Some(table);
                }
            }
        }
    }

    None
}

fn is_missing_operational_table_message(raw_message: &str) -> bool {
    let lowered = raw_message.to_ascii_lowercase();
    let Some(table) = extract_missing_table_name(&lowered) else {
        return false;
    };
    const OPERATIONAL_TABLES: &[&str] = &[
        "sessions",
        "users",
        "roles",
        "user_roles",
        "cache",
        "cache_locks",
        "jobs",
        "failed_jobs",
        "job_batches",
        "job_batch_jobs",
        "mcp_tokens",
        "audit_logs",
        "editorial_reviews",
        "revisions",
        "draft_autosaves",
        "entry_schedules",
        "entry_localization_field_states",
        "workflow_runs",
        "workflow_steps",
        "workflow_waits",
        "workflow_resumes",
        "workflow_attributes",
        "content_fts",
        "webhook_deliveries",
    ];
    OPERATIONAL_TABLES.contains(&table)
}

pub(crate) fn is_missing_operational_table_error(error: &laravel::Error) -> bool {
    let combined = format!("{error:#} {error:?}");
    is_missing_operational_table_message(&combined)
}

const MIGRATIONS_REQUIRED_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="robots" content="noindex, nofollow">
  <title>Database migrations required</title>
  <style>
    :root { color-scheme: light dark; }
    body { margin: 0; font-family: system-ui, -apple-system, sans-serif; background: #FAFAFB; color: #1B1B1F; line-height: 1.6; }
    main { max-width: 36rem; margin: 4rem auto; padding: 0 1.5rem; }
    .card { background: #FFFFFF; border: 1px solid #E4E4E8; border-radius: 0.75rem; padding: 1.75rem; }
    h1 { margin: 0 0 0.75rem; font-size: 1.25rem; line-height: 1.3; }
    p { margin: 0 0 1rem; color: #56565F; font-size: 0.95rem; }
    pre { margin: 0 0 1rem; padding: 0.75rem 1rem; background: #F2F2F4; border: 1px solid #E4E4E8; border-radius: 0.5rem; overflow-x: auto; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.9rem; color: #1B1B1F; }
    @media (prefers-color-scheme: dark) {
      body { background: #0D0D0F; color: #F5F5F6; }
      .card { background: #151518; border-color: #2A2A30; }
      p { color: #B2B2BA; }
      pre { background: #1D1D21; border-color: #2A2A30; color: #F5F5F6; }
    }
  </style>
</head>
<body>
  <main>
    <div class="card">
      <h1>Database migrations haven't been run yet</h1>
      <p>The public site works without a database, but the Control Panel requires its operational tables. Run the command below in your site directory, then reload this page.</p>
      <pre>stoke migrate --force</pre>
      <p>After migrations finish, refresh to continue to Control Panel setup or sign-in.</p>
    </div>
  </main>
</body>
</html>
"#;

fn render_inertia_csrf_redirect(cp_prefix: &str) -> Response {
    const EXPIRED_MSG: &str = "Your session expired. Please try again.";
    let normalized = normalize_cp_prefix(cp_prefix);
    let back = Redirect::back()
        .status(StatusCode::SEE_OTHER)
        .with("error", EXPIRED_MSG)
        .with_header("vary", "X-Inertia")
        .with_header("cache-control", "private, no-store")
        .into_response();

    let stays_in_cp = back
        .headers()
        .get(laravel::http::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .and_then(location_path)
        .is_some_and(|path| is_inertia_cp_page_path(&path, &normalized));

    if stays_in_cp {
        return back;
    }

    Redirect::to(normalized)
        .status(StatusCode::SEE_OTHER)
        .with("error", EXPIRED_MSG)
        .with_header("vary", "X-Inertia")
        .with_header("cache-control", "private, no-store")
        .into_response()
}

fn location_path(location: &str) -> Option<String> {
    if location.starts_with('/') && !location.starts_with("//") {
        let path = location.split(['?', '#']).next().unwrap_or("/");
        return Some(path.to_owned());
    }
    url::Url::parse(location)
        .ok()
        .filter(|parsed| matches!(parsed.scheme(), "http" | "https"))
        .map(|parsed| parsed.path().to_owned())
}

fn render_migrations_required_response(request: &laravel::http::Request) -> Response {
    let mut response = if request.expects_json() {
        cp_json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "DATABASE_NOT_MIGRATED",
            "Database migrations have not been run. Run `stoke migrate --force` and reload.",
        )
    } else {
        let mut resp = (StatusCode::SERVICE_UNAVAILABLE, MIGRATIONS_REQUIRED_HTML).into_response();
        resp.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        resp
    };
    let headers = response.headers_mut();
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        HEADER_X_ROBOTS_TAG,
        HeaderValue::from_static("noindex, nofollow"),
    );
    response
}

#[cfg(test)]
mod tests {
    use laravel::config::database::SqliteOptions;

    use super::*;

    #[test]
    fn sqlite_db_database_env_registers_connection_when_database_url_is_absent() {
        let root = Path::new("/tmp/stoke-sqlite-test");
        let mut config = Config::default();
        config.database.default = "sqlite".to_owned();
        let env = Env::from_iter([("DB_DATABASE", "storage/stoke.sqlite")]);

        let parent = ensure_sqlite_connection_from_db_database(&mut config, &env, root);
        assert_eq!(parent.as_deref(), Some(Path::new("/tmp/stoke-sqlite-test/storage")));
        assert!(config.database.connections.contains_key("sqlite"));

        // Existing sqlite connection (e.g. from DATABASE_URL) must NOT be clobbered.
        let mut config_existing = Config::default();
        config_existing.database.default = "sqlite".to_owned();
        config_existing
            .database
            .add_connection("sqlite", DbConnectionConfig::new("sqlite::memory:"));
        let existing_parent =
            ensure_sqlite_connection_from_db_database(&mut config_existing, &env, root);
        assert!(existing_parent.is_none());

        // In-memory DB_DATABASE sets max_connections = 1 and needs no parent directory.
        let mut config_mem = Config::default();
        config_mem.database.default = "sqlite".to_owned();
        let mem_env = Env::from_iter([("DB_DATABASE", ":memory:")]);
        let mem_parent =
            ensure_sqlite_connection_from_db_database(&mut config_mem, &mem_env, root);
        assert!(mem_parent.is_none());
        assert_eq!(config_mem.database.connections["sqlite"].max_connections, 1);

        // Non-sqlite default ignores DB_DATABASE.
        let mut config_pg = Config::default();
        config_pg.database.default = "pgsql".to_owned();
        assert!(ensure_sqlite_connection_from_db_database(&mut config_pg, &env, root).is_none());
        assert!(!config_pg.database.connections.contains_key("sqlite"));
    }

    #[test]
    fn missing_operational_table_matcher_extracts_exact_table_and_avoids_false_positives() {
        assert!(is_missing_operational_table_message(
            "database error: no such table: sessions"
        ));
        assert!(is_missing_operational_table_message(
            "error returned from database: (code: 1) no such table: main.cache"
        ));
        assert!(is_missing_operational_table_message(
            r#"ERROR: relation "public.sessions" does not exist"#
        ));
        assert!(is_missing_operational_table_message(
            r#"ERROR: relation "users" does not exist"#
        ));
        assert!(is_missing_operational_table_message(
            "Table 'stoke.sessions' doesn't exist"
        ));

        // Unrelated missing tables must NOT false-positive even if "cache" or "users" appears elsewhere.
        assert!(!is_missing_operational_table_message(
            "no such table: custom_analytics (raised inside cache middleware)"
        ));
        assert!(!is_missing_operational_table_message(
            r#"relation "public.widget_cache" does not exist (users query)"#
        ));
        assert!(!is_missing_operational_table_message(
            "connection refused while opening sessions store"
        ));
    }

    #[test]
    fn connection_source_ready_checks_sqlite_file_without_creating_it() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let missing = DbSource::Url("sqlite://storage/stoke.sqlite?mode=rwc".to_owned());
        assert!(!connection_source_ready(&missing, dir.path()));
        assert!(!dir.path().join("storage/stoke.sqlite").exists());

        let db_file = dir.path().join("storage/stoke.sqlite");
        std::fs::create_dir_all(db_file.parent().unwrap()).unwrap();
        std::fs::write(&db_file, b"").unwrap();
        assert!(connection_source_ready(&missing, dir.path()));

        let mem = DbSource::Url("sqlite::memory:".to_owned());
        assert!(connection_source_ready(&mem, dir.path()));

        let mem_opts = DbSource::Sqlite(SqliteOptions::new().in_memory(true));
        assert!(connection_source_ready(&mem_opts, dir.path()));

        let missing_opts = DbSource::Sqlite(SqliteOptions::new().filename("storage/missing.sqlite"));
        assert!(!connection_source_ready(&missing_opts, dir.path()));

        let existing_opts = DbSource::Sqlite(SqliteOptions::new().filename(&db_file));
        assert!(connection_source_ready(&existing_opts, dir.path()));

        let pg = DbSource::Url("postgres://user:pass@localhost/stoke".to_owned());
        assert!(connection_source_ready(&pg, dir.path()));
    }

    #[test]
    fn location_path_parses_paths_safely_without_query_or_scheme_confusion() {
        assert_eq!(
            location_path("http://localhost:8000/cp/collections/articles?tab=main#top").as_deref(),
            Some("/cp/collections/articles")
        );
        assert_eq!(
            location_path("/cp/settings?saved=1").as_deref(),
            Some("/cp/settings")
        );
        // Slashes inside query strings must never be mistaken for a `/cp` path.
        assert_eq!(
            location_path("http://localhost:8000?next=/cp/articles").as_deref(),
            Some("/")
        );
        // Protocol-relative URLs and non-HTTP schemes must fail closed (`None`).
        assert_eq!(location_path("//evil.example/cp/login"), None);
        assert_eq!(location_path("javascript:alert(1)//cp"), None);
    }

    #[test]
    fn inertia_cp_page_path_normalizes_prefix_and_excludes_non_inertia_endpoints() {
        assert_eq!(normalize_cp_prefix("/cp"), "/cp");
        assert_eq!(normalize_cp_prefix("/cp/"), "/cp");
        assert_eq!(normalize_cp_prefix("cp/"), "/cp");
        assert_eq!(normalize_cp_prefix("/"), "/");
        assert_eq!(normalize_cp_prefix("   "), "/");

        assert!(is_inertia_cp_page_path("/cp", "/cp/"));
        assert!(is_inertia_cp_page_path("/cp/collections/articles", "/cp/"));
        assert!(is_inertia_cp_page_path("/cp/login", "cp"));
        assert!(!is_inertia_cp_page_path("/", "/cp"));
        assert!(!is_inertia_cp_page_path("/cp-other", "/cp"));

        // Non-Inertia CP sub-endpoints and `/broadcasting/auth` are excluded even when `cp_prefix == "/"`.
        assert!(!is_inertia_cp_page_path("/broadcasting/auth", "/cp"));
        assert!(!is_inertia_cp_page_path("/broadcasting/auth", "/"));
        assert!(!is_inertia_cp_page_path("/cp/api/search", "/cp"));
        assert!(!is_inertia_cp_page_path("/cp/api/taxonomies/tags/terms", "/cp"));
        assert!(!is_inertia_cp_page_path("/cp/preview/session", "/cp"));
        assert!(!is_inertia_cp_page_path("/cp/preview/tok_123", "/cp"));
        assert!(!is_inertia_cp_page_path("/cp/assets/file/hero.png", "/cp"));
        assert!(!is_inertia_cp_page_path("/cp/favicon.svg", "/cp"));
        assert!(!is_inertia_cp_page_path("/api/search", "/"));
        assert!(!is_inertia_cp_page_path("/preview/session", "/"));
    }

    #[test]
    fn sync_stoke_disks_maps_s3_prefix_and_timeouts_into_laravel_filesystems() {
        use laravel::config::filesystems::DiskConfig;
        use stoke_core::config::DiskSettings;

        let mut stoke_cfg = StokeConfig::default();
        stoke_cfg.storage.default_disk = "s3".to_owned();
        stoke_cfg.storage.disks.insert(
            "s3".to_owned(),
            DiskSettings {
                driver: "s3".to_owned(),
                root: None,
                url: Some("https://cdn.fieldnotes.dev".to_owned()),
                bucket: Some("fieldnotes-media".to_owned()),
                region: Some("eu-west-1".to_owned()),
                prefix: Some("site-media".to_owned()),
                endpoint: Some("https://r2.fieldnotes.dev".to_owned()),
                path_style: true,
                connect_timeout_ms: Some(2_500),
                timeout_ms: Some(15_000),
                visibility: "public".to_owned(),
            },
        );
        stoke_cfg.validate().expect("valid s3 stoke config");

        let mut config = Config::default();
        let env = Env::from_iter([
            ("AWS_ACCESS_KEY_ID", "test-access-key"),
            ("AWS_SECRET_ACCESS_KEY", "test-secret-key"),
        ]);
        sync_stoke_disks_to_laravel_filesystems(&mut config, &env, &stoke_cfg);

        assert_eq!(config.filesystems.default, "s3");
        let Some(DiskConfig::S3(s3)) = config.filesystems.disks.get("s3") else {
            panic!("expected S3 disk registered in config.filesystems");
        };
        assert_eq!(s3.bucket, "fieldnotes-media");
        assert_eq!(s3.region, "eu-west-1");
        assert_eq!(s3.prefix, "site-media");
        assert_eq!(s3.endpoint.as_deref(), Some("https://r2.fieldnotes.dev"));
        assert_eq!(s3.public_url.as_deref(), Some("https://cdn.fieldnotes.dev"));
        assert!(s3.path_style);
        assert!(s3.credentials.is_some());
        assert_eq!(
            s3.connect_timeout.map(std::time::Duration::from),
            Some(std::time::Duration::from_millis(2_500))
        );
        assert_eq!(
            s3.timeout.map(std::time::Duration::from),
            Some(std::time::Duration::from_millis(15_000))
        );
    }
}
