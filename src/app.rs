use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::sync::{Arc, OnceLock};

use laravel::Application;
use laravel::config::app::Environment;
use laravel::config::database::Source as DbSource;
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
use stoke_core::config::{MAX_AUTH_REMEMBER_DAYS, StokeConfig};
use stoke_core::search::sqlite_file_has_table;
use stoke_core::store::ContentWatcher;
use stoke_templates::TemplateWatcher;

use crate::compat::ai::{
    AiEnvBaseline, configure_laravel_ai_from_stoke, sanitize_unregistered_ai_defaults,
};
use crate::compat::cloud::{
    ResolvedStorageTopology, ensure_postgres_connection_from_db_vars,
    ensure_sqlite_connection_from_db_database, sync_stoke_disks_to_laravel_filesystems,
};
use crate::compat::mail::{configure_stoke_mail, register_stoke_mail_drivers};
use crate::console::PruneRetentionConfig;
use crate::http::errors::{
    ApiErrorFormat, JsonErrorEnvelope, StartupConfigError, cp_json_error, format_handled_error,
    log_reported_server_error,
};
use crate::http::handlers::cp::shared::ReverbPublicUrl;
use crate::http::middleware::html_cache::{
    spawn_distributed_epoch_worker, spawn_store_invalidation_listener_with_epoch_tx,
};
use crate::http::middleware::mcp_auth::McpAuthState;
use crate::http::middleware::reverb_hardening::{
    ReverbHardeningEnv, ReverbHardeningMiddleware, parse_trusted_forwarded_headers_env,
    parse_trusted_proxies_env,
};
use crate::http::middleware::security_headers::StokeSecurityHeaders;
use crate::http::origin::parse_origin_header;
use crate::models::User;
use crate::routes;
use crate::services::ai_audit::register_ai_audit_listeners;
use crate::services::auth_audit::register_auth_audit_listeners;
use crate::services::form_connect::{FormConnectConfig, register_form_connect_job_listeners};
use crate::services::form_spam::FormSpamConfig;
use crate::services::git_automation::{
    GitAutomationService, register_git_job_listeners, spawn_in_process_git_worker,
};
use crate::services::mcp_sinks::McpHttpRuntime;
use crate::services::semantic_search::{
    attach_auto_index_store_hook, spawn_auto_index_out_of_context_worker,
};
use crate::services::webhooks::{
    WebhookDispatcher, WebhookDispatcherConfig, WebhooksConfig, register_webhook_job_listeners,
};
use crate::state::{
    AppState, AppStateOptions, TrustedProxySettings, resolve_media_signing_key_from_config,
};

/// Service provider that resolves the media HMAC signing key AFTER `laravel-rust` loads `.env`
/// (ensuring `STOKE_MEDIA_SIGNING_KEY` and `APP_KEY` from `.env` are honored and failing closed
/// outside `local`/`testing` environments) and propagates [`AppState`] initialization errors
/// cleanly through [`ServiceProvider::boot`] instead of panicking.
type ConfigEnvSnapshot = Arc<std::collections::HashMap<String, Option<String>>>;

struct StokeCoreProvider {
    root_dir: PathBuf,
    stoke_config: StokeConfig,
    resolved_stoke_config: Arc<OnceLock<StokeConfig>>,
    resolved_config_env: Arc<OnceLock<ConfigEnvSnapshot>>,
    resolved_ai_env_baseline: Arc<OnceLock<AiEnvBaseline>>,
    resolved_key: Arc<OnceLock<Result<Arc<[u8]>, String>>>,
    resolved_mcp_env: Arc<OnceLock<(bool, Option<String>)>>,
    resolved_is_local_env: Arc<OnceLock<bool>>,
    resolved_asset_url: Arc<OnceLock<Option<String>>>,
    resolved_reverb_public_url: Arc<OnceLock<Option<String>>>,
    resolved_reverb_hardening_env: Arc<OnceLock<ReverbHardeningEnv>>,
    resolved_trusted_proxies: Arc<OnceLock<TrustedProxySettings>>,
    resolved_storage_topology: Arc<OnceLock<ResolvedStorageTopology>>,
    resolved_prune_retention: Arc<OnceLock<PruneRetentionConfig>>,
    resolved_git_webhook_secret: Arc<OnceLock<Option<String>>>,
    resolved_git_sync_on_boot: Arc<OnceLock<bool>>,
    sqlite_parent_dir: Arc<OnceLock<PathBuf>>,
    content_watcher: OnceLock<ContentWatcher>,
    template_watcher: OnceLock<TemplateWatcher>,
    init_error: Arc<OnceLock<String>>,
    ai_init_error: Arc<OnceLock<String>>,
}

struct StokeProviderSharedCells {
    resolved_stoke_config: Arc<OnceLock<StokeConfig>>,
    resolved_reverb_public_url: Arc<OnceLock<Option<String>>>,
    resolved_reverb_hardening_env: Arc<OnceLock<ReverbHardeningEnv>>,
    resolved_trusted_proxies: Arc<OnceLock<TrustedProxySettings>>,
    resolved_storage_topology: Arc<OnceLock<ResolvedStorageTopology>>,
    init_error: Arc<OnceLock<String>>,
}

impl StokeCoreProvider {
    fn new(
        root_dir: PathBuf,
        stoke_config: StokeConfig,
        shared: StokeProviderSharedCells,
    ) -> Self {
        Self {
            root_dir,
            stoke_config,
            resolved_stoke_config: shared.resolved_stoke_config,
            resolved_config_env: Arc::new(OnceLock::new()),
            resolved_ai_env_baseline: Arc::new(OnceLock::new()),
            resolved_key: Arc::new(OnceLock::new()),
            resolved_mcp_env: Arc::new(OnceLock::new()),
            resolved_is_local_env: Arc::new(OnceLock::new()),
            resolved_asset_url: Arc::new(OnceLock::new()),
            resolved_reverb_public_url: shared.resolved_reverb_public_url,
            resolved_reverb_hardening_env: shared.resolved_reverb_hardening_env,
            resolved_trusted_proxies: shared.resolved_trusted_proxies,
            resolved_storage_topology: shared.resolved_storage_topology,
            resolved_prune_retention: Arc::new(OnceLock::new()),
            resolved_git_webhook_secret: Arc::new(OnceLock::new()),
            resolved_git_sync_on_boot: Arc::new(OnceLock::new()),
            sqlite_parent_dir: Arc::new(OnceLock::new()),
            content_watcher: OnceLock::new(),
            template_watcher: OnceLock::new(),
            init_error: shared.init_error,
            ai_init_error: Arc::new(OnceLock::new()),
        }
    }
}

impl ServiceProvider for StokeCoreProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        if crate::console::is_cli_process()
            && env.get::<String>("RUST_LOG").is_none()
            && env.get::<String>("LOG_LEVEL").is_none()
        {
            match crate::console::cli_process_verbosity() {
                laravel::console::Verbosity::VeryVerbose => {
                    if let Ok(level) = "debug".parse() {
                        config.logging.level = level;
                    }
                }
                laravel::console::Verbosity::Debug => {
                    if let Ok(level) = "trace".parse() {
                        config.logging.level = level;
                    }
                }
                _ => {}
            }
        }
        configure_stoke_mail(config, env);
        if let Some(parent_dir) =
            ensure_sqlite_connection_from_db_database(config, env, &self.root_dir)
        {
            let _ = self.sqlite_parent_dir.set(parent_dir);
        }
        if let Err(err) = ensure_postgres_connection_from_db_vars(config, env) {
            let _ = self.init_error.set(err);
        }
        // Offline keyless commands (e.g. `stoke build --static`, `stoke skills:sync`) use
        // `#[command(isolated)]` cache locks. When `.env` sets `CACHE_STORE=database` on a fresh
        // static-only workspace, pre-000009 SQLite DB, or CI runner pointing at an unreachable
        // Postgres `DATABASE_URL`, fall back to the in-process memory cache store so offline
        // flat-file commands never fail on missing or unreachable `cache_locks`.
        //
        // Exception: mutating `stoke upgrade` runs against a non-SQLite database (e.g. PostgreSQL)
        // preserve `CACHE_STORE=database` so multi-host deployments keep cross-process DB locks
        // active alongside the workspace OS file lock.
        let keep_remote_db_cache_locks =
            crate::console::is_mutating_upgrade_cli_invocation(std::env::args_os())
                && config
                    .database
                    .connections
                    .get(&config.database.default)
                    .is_some_and(|db_cfg| !is_sqlite_db_source(&db_cfg.source));
        if crate::console::is_keyless_cli_invocation(std::env::args_os())
            && !keep_remote_db_cache_locks
            && config.cache.default == "database"
            && config
                .database
                .connections
                .get(&config.database.default)
                .is_none_or(|db_cfg| {
                    !connection_source_ready_for_cache_locks(&db_cfg.source, &self.root_dir)
                })
        {
            config.cache.default = "memory".to_owned();
        }
        // Reload `config/stoke.yaml` AFTER `laravel-rust` has loaded `.env` and test
        // `.with_env(...)` overrides so `${APP_URL:-...}` and `STOKE_*` overrides resolve
        // against the active environment instead of only pre-dotenv process env.
        let config_path = self.root_dir.join("config/stoke.yaml");
        let captured_env =
            std::sync::Mutex::new(std::collections::HashMap::<String, Option<String>>::new());
        match StokeConfig::load_from_file_or_default_with_env(&config_path, |key| {
            let val = env.get::<String>(key);
            if let Ok(mut map) = captured_env.lock() {
                map.insert(key.to_owned(), val.clone());
            }
            val
        }) {
            Ok(resolved_cfg) => {
                if let Ok(map) = captured_env.into_inner() {
                    let _ = self.resolved_config_env.set(Arc::new(map));
                }
                sync_stoke_disks_to_laravel_filesystems(config, env, &resolved_cfg);
                match ResolvedStorageTopology::resolve_with_root(
                    &self.root_dir,
                    config,
                    env,
                    &resolved_cfg,
                ) {
                    Ok(topology) => {
                        let _ = self.resolved_storage_topology.set(topology);
                    }
                    Err(err) => {
                        let _ = self
                            .init_error
                            .set(format!("invalid Stoke storage configuration: {err}"));
                    }
                }
                match configure_laravel_ai_from_stoke(config, env, &resolved_cfg) {
                    Ok(baseline) => {
                        let _ = self.resolved_ai_env_baseline.set(baseline);
                    }
                    Err(err) => {
                        // Keep a sanitized `Ai` on `config` (while preserving the raw env
                        // `AiEnvBaseline`) so `laravel::ai::provider::registry` and keyless /
                        // diagnostic CLI invocations (`stoke --help`, `stoke init`, `stoke ai:status`)
                        // are never bricked by AI provider configuration errors.
                        let baseline = AiEnvBaseline::from_env(env);
                        let mut safe_ai = baseline.ai.clone();
                        sanitize_unregistered_ai_defaults(&mut safe_ai);
                        config.set(baseline.clone());
                        config.set(safe_ai);
                        let _ = self.resolved_ai_env_baseline.set(baseline);
                        let _ = self.ai_init_error.set(err);
                    }
                }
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
        let _ = self
            .resolved_mcp_env
            .set((include_loopback, app_url.clone()));
        let _ = self.resolved_is_local_env.set(is_local_env);
        let asset_url = match config
            .app
            .asset_url
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            Some(raw) => match stoke_templates::sanitize_asset_base_url(raw) {
                Some(valid) => {
                    config.app.asset_url = Some(valid.clone());
                    Some(valid)
                }
                None => {
                    tracing::warn!(
                        target: "stoke::config",
                        "ignoring invalid ASSET_URL (expected clean http:// or https:// base URL without credentials, query, fragment, or traversal)"
                    );
                    config.app.asset_url = None;
                    None
                }
            },
            None => {
                config.app.asset_url = None;
                None
            }
        };
        let _ = self.resolved_asset_url.set(asset_url);
        let reverb_public_url = env
            .get::<String>("STOKE_REVERB_PUBLIC_URL")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let _ = self.resolved_reverb_public_url.set(reverb_public_url);
        let trusted_proxies = match env
            .get::<String>("STOKE_TRUSTED_PROXIES")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
        {
            Some(raw) => match parse_trusted_proxies_env(&raw) {
                Ok(parsed) => parsed,
                Err(err) => {
                    let _ = self.init_error.set(err);
                    Vec::new()
                }
            },
            None => Vec::new(),
        };
        let trusted_forwarded_headers = match env
            .get::<String>("STOKE_TRUSTED_FORWARDED_HEADERS")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
        {
            Some(raw) => match parse_trusted_forwarded_headers_env(&raw) {
                Ok(parsed) => parsed,
                Err(err) => {
                    let _ = self.init_error.set(err);
                    Vec::new()
                }
            },
            None => Vec::new(),
        };
        let _ = self.resolved_trusted_proxies.set(TrustedProxySettings {
            proxies: trusted_proxies.clone(),
            forwarded_headers: trusted_forwarded_headers.clone(),
        });

        let reverb_hardening_env = ReverbHardeningEnv {
            explicit_app_url: app_url,
            extra_allowed_origins: env
                .get::<String>("STOKE_REVERB_ALLOWED_ORIGINS")
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty()),
            upgrade_rpm: env.get::<u32>("STOKE_REVERB_UPGRADE_RPM"),
            api_rpm: env.get::<u32>("STOKE_REVERB_API_RPM"),
            trusted_proxies,
            trusted_forwarded_headers,
        };
        let _ = self.resolved_reverb_hardening_env.set(reverb_hardening_env);
        let _ = self
            .resolved_prune_retention
            .set(PruneRetentionConfig::from_env(env));

        let workspace_dotenv =
            crate::console::workspace_db::parse_dotenv_file(&self.root_dir.join(".env"));
        let webhook_secret = env
            .get::<String>(crate::http::handlers::webhooks_inbound::ENV_GIT_WEBHOOK_SECRET)
            .or_else(|| {
                workspace_dotenv
                    .get(crate::http::handlers::webhooks_inbound::ENV_GIT_WEBHOOK_SECRET)
                    .cloned()
            })
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let _ = self.resolved_git_webhook_secret.set(webhook_secret);

        let sync_on_boot = env
            .get::<String>(crate::http::handlers::webhooks_inbound::ENV_GIT_SYNC_ON_BOOT)
            .or_else(|| {
                workspace_dotenv
                    .get(crate::http::handlers::webhooks_inbound::ENV_GIT_SYNC_ON_BOOT)
                    .cloned()
            })
            .as_deref()
            .and_then(crate::console::serve::parse_env_bool)
            .unwrap_or(false);
        let _ = self.resolved_git_sync_on_boot.set(sync_on_boot);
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
        let reverb_public_url = self.resolved_reverb_public_url.get().cloned().flatten();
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
        app.instance(FormConnectConfig::default());
        app.instance(FormSpamConfig::default());
        app.instance(GitAutomationService::new());
        app.instance(active_stoke_config.clone());
        if let Some(ai_baseline) = self.resolved_ai_env_baseline.get().cloned() {
            app.instance(ai_baseline);
        }
        let allow_vite_hmr = self.resolved_is_local_env.get().copied().unwrap_or(false);
        let asset_url = self.resolved_asset_url.get().cloned().flatten();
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
                let _ = self
                    .init_error
                    .set(format!("failed to load {}: {err}", webhooks_path.display()));
            }
        }
        // Never register a fallback `AppState` when `config/stoke.yaml` (or `webhooks.yaml` /
        // trusted proxies) failed to load; otherwise config-tolerant commands like `stoke validate`
        // would resolve the default `AppState` and silently exit 0 on broken configuration.
        if self.init_error.get().is_none() {
            let trusted_proxies = self
                .resolved_trusted_proxies
                .get()
                .cloned()
                .unwrap_or_default();
            let mut app_state_options = AppStateOptions::default()
                .with_vite_hmr(allow_vite_hmr)
                .with_asset_url(asset_url)
                .with_trusted_proxies(trusted_proxies)
                .with_git_webhook_secret(
                    self.resolved_git_webhook_secret
                        .get()
                        .cloned()
                        .flatten(),
                );
            if let Some(topology) = self.resolved_storage_topology.get().cloned() {
                app_state_options = app_state_options.with_storage_topology(topology);
            }
            match AppState::try_from_config_with_options(
                self.root_dir.clone(),
                active_stoke_config,
                signing_key,
                app_state_options,
            ) {
                Ok(state) => {
                    if let Some(env_snapshot) = self.resolved_config_env.get().cloned() {
                        state
                            .content_store
                            .set_config_env_lookup(Arc::new(move |k| match env_snapshot.get(k) {
                                Some(recorded) => recorded.clone(),
                                None => std::env::var(k).ok(),
                            }));
                    }
                    app.instance(state.media_transform_state.clone());
                    app.instance(state);
                }
                Err(err) => {
                    let _ = self.init_error.set(err);
                }
            }
        }
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let keyless_cli = crate::console::is_keyless_cli_invocation(std::env::args_os());
        let config_tolerant_cli =
            crate::console::is_config_tolerant_cli_invocation(std::env::args_os());
        let readonly_diag_cli =
            crate::console::is_readonly_diagnostic_cli_invocation(std::env::args_os());
        let explicit_workspace_path_cli =
            crate::console::has_explicit_workspace_path_arg(std::env::args_os());
        if !keyless_cli
            && !readonly_diag_cli
            && !explicit_workspace_path_cli
            && let Some(Err(msg)) = self.resolved_key.get()
        {
            return Err(StartupConfigError(msg.clone()).into());
        }
        if !config_tolerant_cli
            && !explicit_workspace_path_cli
            && let Some(msg) = self.init_error.get()
        {
            return Err(StartupConfigError(msg.clone()).into());
        }
        if !keyless_cli
            && !readonly_diag_cli
            && !explicit_workspace_path_cli
            && let Some(msg) = self.ai_init_error.get()
        {
            return Err(StartupConfigError(msg.clone()).into());
        }
        if keyless_cli || readonly_diag_cli || explicit_workspace_path_cli {
            crate::console::mark_cli_daemon_booted();
            return Ok(());
        }
        if let Some(parent_dir) = self.sqlite_parent_dir.get()
            && let Err(err) = std::fs::create_dir_all(parent_dir)
        {
            return Err(StartupConfigError(format!(
                "failed to create SQLite database directory {}: {err}",
                parent_dir.display()
            ))
            .into());
        }
        if let Ok(state) = app.resolve::<AppState>().await {
            if state.uses_any_remote_storage()
                && let Some(ctx) = laravel::context::Context::current()
            {
                state.attach_storage_context(ctx);
            }

            let is_serve = crate::console::is_serve_invocation(std::env::args_os());
            let html_cache_epoch_tx = if is_serve {
                let (tx, rx) = tokio::sync::watch::channel(0u64);
                let _epoch_worker =
                    spawn_distributed_epoch_worker(Arc::clone(&state.html_cache), rx);
                Some(tx)
            } else {
                None
            };
            let _html_cache_task = spawn_store_invalidation_listener_with_epoch_tx(
                Arc::clone(&state.html_cache),
                &state.content_store,
                html_cache_epoch_tx,
            );

            if is_serve {
                if let Err(err) = state.search_index().await {
                    tracing::warn!(error = %err, "failed to pre-warm Control Panel FTS5 search index at boot");
                }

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

                // Optional boot-time GitHub API content refresh (`STOKE_GIT_SYNC_ON_BOOT=true`)
                // for multi-replica ephemeral containers (`T12.13`).
                if self.resolved_git_sync_on_boot.get().copied().unwrap_or(false) {
                    let boot_state = (*state).clone();
                    let boot_git_cfg = boot_state.content_store.config().git.clone();
                    let is_cloud = laravel::config().app.laravel_cloud;
                    if boot_git_cfg.enabled
                        && stoke_git::resolve_effective_transport_for_env(
                            boot_state.root(),
                            &boot_git_cfg,
                            is_cloud,
                        ) == stoke_git::EffectiveGitTransport::GithubApi
                        && let Ok(automation) = app.resolve::<GitAutomationService>().await
                    {
                        spawn_boot_git_sync_task(boot_state, (*automation).clone());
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

            // Attach the semantic auto-index hook unconditionally so toggling AI / embeddings on
            // live via `PUT /cp/settings/ai` starts indexing saves without a server restart.
            // The hook itself checks `graph.config.ai.{enabled, embeddings.enabled, auto_index_on_save}`.
            let out_of_context_tx = if is_serve {
                let (tx, rx) = tokio::sync::mpsc::channel(256);
                let _auto_index_worker = spawn_auto_index_out_of_context_worker(rx);
                Some(tx)
            } else {
                None
            };
            attach_auto_index_store_hook(&state.content_store, out_of_context_tx);

            // Spawn the lightweight single-process Git fallback receiver on sync/discard queue
            // connections so enabling `git.queue.in_process_fallback` live via `/cp/settings/git`
            // takes effect immediately without requiring a server restart.
            if is_serve
                && matches!(laravel::config().queue.default.as_str(), "sync" | "discard")
                && let Ok(git_automation) = app.resolve::<GitAutomationService>().await
            {
                let (tx, rx) = tokio::sync::mpsc::channel(64);
                git_automation.attach_in_process_sender(tx);
                let _git_worker =
                    spawn_in_process_git_worker((*state).clone(), (*git_automation).clone(), rx);
            }
        }
        crate::console::mark_cli_daemon_booted();
        Ok(())
    }
}

laravel::db::migrations!(fn migrations = "database/migrations");

/// Clean startup preflight error returned before `Application::run()` boots so CLI users get a
/// concise, actionable error message (plus optional `-v` diagnostic context) instead of framework
/// provider-boot wrapper text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupPreflightError {
    pub message: String,
    pub hint: Option<String>,
    pub details: String,
}

/// Pre-checks `./config/stoke.yaml` before `Application::run()` boots so structural errors
/// (such as unknown keys written by a newer Stoke version or YAML syntax errors) exit cleanly
/// with a short message on `stderr` instead of wrapping the failure in framework provider text.
///
/// Only reports structural/schema-key failures that `.env` placeholder expansion cannot resolve
/// (`UnknownKey`, `YamlParse`, `InvalidRootType`, `FileTooLarge`, `Io`); `Deserialize` errors
/// (such as `${ENV_VAR:-direct}` placeholders in enum fields) proceed through normal `.env`-expanded
/// boot where genuine errors still surface cleanly via [`StartupConfigError`].
#[must_use]
pub fn preflight_cwd_config_error() -> Option<String> {
    let config_path = Path::new("config/stoke.yaml");
    if !config_path.is_file() {
        return None;
    }
    match StokeConfig::load_from_file_raw(config_path) {
        Ok(_) => None,
        Err(
            err @ (stoke_core::config::ConfigError::UnknownKey { .. }
            | stoke_core::config::ConfigError::YamlParse(_)
            | stoke_core::config::ConfigError::InvalidRootType
            | stoke_core::config::ConfigError::FileTooLarge { .. }
            | stoke_core::config::ConfigError::Io { .. }),
        ) => Some(err.to_string()),
        Err(_) => None,
    }
}

/// Pre-checks production media signing key configuration (`STOKE_MEDIA_SIGNING_KEY` or `APP_KEY`)
/// against process environment + `./.env` before `Application::run()` boots so commands invoked
/// outside a Stoke site (or in production without keys) fail cleanly with an actionable hint
/// instead of a raw `booting \`app::app::StokeCoreProvider\` failed:` provider error.
///
/// Defers to `Application::run()` when `.env` itself has syntax/validation errors so those
/// surface directly.
#[must_use]
pub fn preflight_cwd_signing_key_error() -> Option<StartupPreflightError> {
    let env = Env::from_process();
    if env.validate().is_err() {
        return None;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    preflight_signing_key_error_for_dir(&cwd, &env)
}

pub(crate) fn preflight_signing_key_error_for_dir(
    root_dir: &Path,
    env: &Env,
) -> Option<StartupPreflightError> {
    let mut cfg = Config::default();
    cfg.app = laravel::config::app::App::from_env(env);
    let Err(message) = resolve_media_signing_key_from_config(&cfg, env) else {
        return None;
    };

    let has_config = root_dir.join("config/stoke.yaml").is_file();
    let has_dotenv = root_dir.join(".env").is_file();
    let app_env_explicit = env
        .get::<String>("APP_ENV")
        .is_some_and(|v| !v.trim().is_empty());
    let app_env_label = if app_env_explicit {
        cfg.app.env.as_str().to_owned()
    } else {
        format!("{} (default)", cfg.app.env.as_str())
    };

    let hint = if !has_config && !has_dotenv {
        "This directory does not look like a Stoke site (no `config/stoke.yaml` or `.env` found). Run `stoke new <dir>` to create a site, or run this command from a Stoke site directory.".to_owned()
    } else {
        "Run `stoke key:generate` or set `APP_KEY` / `STOKE_MEDIA_SIGNING_KEY` in `.env` (or set `APP_ENV=local` for local development).".to_owned()
    };

    let details = format!(
        "Details:\n  cwd: {}\n  APP_ENV: {app_env_label}\n  .env: {}\n  config/stoke.yaml: {}\n  APP_KEY: unset\n  STOKE_MEDIA_SIGNING_KEY: unset",
        root_dir.display(),
        if has_dotenv { "present" } else { "not found" },
        if has_config { "present" } else { "not found" },
    );

    Some(StartupPreflightError {
        message,
        hint: Some(hint),
        details,
    })
}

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
    // Never panic before `Application::run()` boots: `StokeCoreProvider::config` reloads
    // `config/stoke.yaml` against the full `.env` and surfaces any error cleanly via `boot()`
    // (or defers it to config-tolerant commands like `validate`, `upgrade`, `build`, and `mcp`).
    let stoke_config = StokeConfig::load_from_file_or_default(&config_path)
        .unwrap_or_else(|_| StokeConfig::default());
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
    let resolved_trusted_proxies: Arc<OnceLock<TrustedProxySettings>> = Arc::new(OnceLock::new());
    let trusted_proxies_for_middleware = Arc::clone(&resolved_trusted_proxies);
    let resolved_storage_topology: Arc<OnceLock<ResolvedStorageTopology>> =
        Arc::new(OnceLock::new());
    let storage_topology_for_headers = Arc::clone(&resolved_storage_topology);
    let provider_init_error: Arc<OnceLock<String>> = Arc::new(OnceLock::new());
    let init_error_for_middleware = Arc::clone(&provider_init_error);
    let fallback_stoke_for_hosts = stoke_config.clone();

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
            register_ai_audit_listeners(events);
            register_auth_audit_listeners(events);
            register_git_job_listeners(events);
            register_webhook_job_listeners(events);
            register_form_connect_job_listeners(events);
        })
        .with_providers(move |providers| {
            providers.add(StokeCoreProvider::new(
                root_dir,
                stoke_config,
                StokeProviderSharedCells {
                    resolved_stoke_config,
                    resolved_reverb_public_url,
                    resolved_reverb_hardening_env,
                    resolved_trusted_proxies,
                    resolved_storage_topology,
                    init_error: provider_init_error,
                },
            ));
        })
        .with_services(|app| {
            register_stoke_mail_drivers(app);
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
                .routes(move |route| {
                    routes::web::public_routes_with_upload_limit(route, max_upload_bytes)
                })
                .web(move |route| {
                    routes::web::cp_routes_with_upload_limit(route, &cp_prefix, max_upload_bytes)
                })
                .channels(routes::channels::routes)
                .api(move |route| routes::api::routes_with_upload_limit(route, max_upload_bytes))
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
                    return Some(render_inertia_csrf_redirect(request, cp_prefix));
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
                // Ensure outer Web-group and route-limit CP JSON errors (`403 TokenMismatch`,
                // `413 Payload Too Large` from `LimitUploads`, `405 Method Not Allowed`,
                // `StartSession` `5xx`) share Stoke's `{ error, message }` envelope and
                // `Cache-Control: private, no-store` while preserving `X-CSRF-Error` and `Allow`.
                if is_cp_request_path(path, cp_prefix)
                    && !is_inertia_request(request)
                    && (request.wants_json() || request.expects_json())
                    && !error.is::<laravel::validation::InvalidInput>()
                {
                    return format_handled_error(response, error, ApiErrorFormat::Api, true);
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
            let active_stoke = resolved_for_headers
                .get()
                .unwrap_or(&fallback_stoke_for_hosts);
            let cp_prefix = resolved_for_headers
                .get()
                .map_or(fallback_cp_for_headers.as_str(), |c| {
                    c.brand.cp_prefix.as_str()
                });
            let reverb_public_url = reverb_public_url_for_headers
                .get()
                .and_then(|v| v.as_deref());
            if let Some(proxy_settings) = trusted_proxies_for_middleware.get() {
                if !proxy_settings.proxies.is_empty()
                    && let Err(err) = middleware.try_trust_proxies(&proxy_settings.proxies)
                {
                    let _ = init_error_for_middleware.set(format!(
                        "invalid STOKE_TRUSTED_PROXIES configuration: {err}"
                    ));
                }
                if !proxy_settings.forwarded_headers.is_empty() {
                    middleware.trust_forwarded_headers(&proxy_settings.forwarded_headers);
                }
            }
            if let Some(trusted_hosts) = compute_multi_site_trusted_hosts(active_stoke, config) {
                middleware.trust_hosts(trusted_hosts);
            }
            let remote_media_origins: &[String] = storage_topology_for_headers
                .get()
                .map(|t| t.media_csp_origins.as_slice())
                .unwrap_or(&[]);
            middleware
                .remove::<laravel::http::middleware::SecurityHeaders>()
                .prepend(
                    crate::http::middleware::response_optimization::ResponseOptimizationMiddleware::with_mcp_path(
                        cp_prefix,
                        &active_stoke.mcp.http_path,
                    ),
                )
                .prepend(
                    StokeSecurityHeaders::from_config_with_reverb_public_url(
                        cp_prefix,
                        config,
                        reverb_public_url,
                    )
                    .with_storage_config(&active_stoke.storage)
                    .with_remote_media_origins(remote_media_origins),
                )
                .api(|api| {
                    api.prepend(JsonErrorEnvelope::api());
                });
        })
        .with_reverb(move |reverb, config| {
            let active_stoke = resolved_for_reverb
                .get()
                .unwrap_or(&fallback_stoke_for_reverb);
            let env_overrides = reverb_env_for_middleware.get().cloned().unwrap_or_default();
            reverb.middleware(ReverbHardeningMiddleware::from_config(
                active_stoke,
                config,
                &env_overrides,
            ));
        })
}

/// Spawns the boot-time GitHub API content refresh task (`STOKE_GIT_SYNC_ON_BOOT=true`) via
/// `laravel::task::background`, fetching changed allowlisted blobs into memory before acquiring
/// `ContentStore::lock_writes()`, preserving any unpushed local edits in `git_pending_mutations`,
/// registering self-echo hashes prior to atomic writes/deletes, reloading templates and
/// `ContentStore`, and recording THIS replica's synced commit tip.
pub fn spawn_boot_git_sync_task(boot_state: AppState, boot_automation: GitAutomationService) {
    let _ = laravel::task::background(async move {
        let _sync_guard = boot_state.webhook_sync_lock().lock().await;
        let live_cfg = boot_state.content_store.config();
        let tip_repo = live_cfg
            .git
            .repository
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_ascii_lowercase();
        let tip_branch = live_cfg.git.branch.trim().to_owned();
        let media_prefix = boot_state
            .git_service
            .allowed_media_prefix_async()
            .await;
        let opts = boot_automation
            .build_remote_options(&boot_state.root_dir, live_cfg.git.clone());
        let pending_paths =
            crate::services::git_automation::list_pending_mutation_paths().await;
        match stoke_git::prepare_allowlisted_tree_sync_from_github(
            &opts,
            boot_state.root(),
            media_prefix.as_deref(),
            &pending_paths,
        )
        .await
        {
            Ok(batch) => {
                let synced_ref = batch.ref_name.clone();
                match crate::http::handlers::webhooks_inbound::apply_prepared_sync_batch_and_reload(
                    &boot_state,
                    media_prefix.as_deref(),
                    batch,
                )
                .await
                {
                    Ok((report, reloaded)) => {
                        if reloaded {
                            tracing::info!(
                                target: "stoke::git::boot_sync",
                                updated = report.updated_files.len(),
                                deleted = report.deleted_files.len(),
                                "boot GitHub content refresh updated workspace files and reloaded ContentStore"
                            );
                        } else {
                            tracing::debug!(
                                target: "stoke::git::boot_sync",
                                "boot GitHub content refresh found workspace already up to date"
                            );
                        }
                        if (synced_ref.len() == 40 || synced_ref.len() == 64)
                            && synced_ref.bytes().all(|b| b.is_ascii_hexdigit())
                        {
                            boot_state.record_last_synced_tip(&tip_repo, &tip_branch, &synced_ref);
                        }
                    }
                    Err(crate::http::handlers::webhooks_inbound::ApplySyncBatchError::Disk(err)) => {
                        tracing::warn!(
                            target: "stoke::git::boot_sync",
                            error_code = err.error_code(),
                            "boot GitHub content refresh failed writing files to disk (continuing with baked container content)"
                        );
                    }
                    Err(crate::http::handlers::webhooks_inbound::ApplySyncBatchError::Reload(err)) => {
                        tracing::error!(
                            target: "stoke::git::boot_sync",
                            error = %err,
                            "boot GitHub content refresh updated files on disk but failed reloading ContentStore"
                        );
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    target: "stoke::git::boot_sync",
                    error_code = err.error_code(),
                    "boot GitHub content refresh failed (continuing with baked container content)"
                );
            }
        }
        Ok(())
    });
}

const CORE_OPERATIONAL_TABLES: &[&str] = &["sessions", "users", "cache"];

const HEADER_X_ROBOTS_TAG: HeaderName = HeaderName::from_static("x-robots-tag");

/// Extracts a normalized trusted hostname (lowercase, unbracketed, no wildcard) from a URL.
fn extract_trusted_host_from_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let host = parsed.host_str()?;
    let normalized = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if normalized.is_empty() || normalized.contains('*') {
        return None;
    }
    Some(normalized)
}

fn is_subdomain_of(host: &str, base: &str) -> bool {
    host.strip_suffix(base)
        .is_some_and(|prefix| prefix.ends_with('.') && prefix.len() > 1)
}

/// Computes an explicit `TrustHosts` host allowlist whenever configured `sites[].url` includes
/// any valid hostname not already covered by `TrustHosts::default()` (`APP_URL` and its
/// subdomains), preventing production multi-site deployments from returning `400 Bad Request`.
///
/// On Laravel Cloud (`config.app.laravel_cloud == true`), returns `None` so `laravel-rust`'s
/// native Cloud host trust remains active (allowing Cloud-routed `*.laravel.cloud` preview/vanity
/// domains and custom domains without overriding Cloud's ingress allowlist).
pub(crate) fn compute_multi_site_trusted_hosts(
    stoke_config: &StokeConfig,
    config: &Config,
) -> Option<Vec<String>> {
    if config.app.laravel_cloud {
        return None;
    }
    let app_host = extract_trusted_host_from_url(&config.app.url);
    let mut site_hosts: Vec<String> = Vec::new();
    for site in &stoke_config.sites {
        if let Some(host) = extract_trusted_host_from_url(&site.url)
            && !site_hosts.iter().any(|existing| existing == &host)
        {
            site_hosts.push(host);
        }
    }

    let has_distinct_site_host = site_hosts
        .iter()
        .any(|site_host| match app_host.as_deref() {
            Some(base) => site_host != base && !is_subdomain_of(site_host, base),
            None => true,
        });

    if !has_distinct_site_host {
        return None;
    }

    let mut trusted: Vec<String> = Vec::new();
    let mut push_unique = |candidate: String| {
        if !candidate.is_empty()
            && candidate != "*"
            && !trusted.iter().any(|existing| existing == &candidate)
        {
            trusted.push(candidate);
        }
    };

    if let Some(base) = app_host {
        let is_ip = IpAddr::from_str(&base).is_ok();
        push_unique(base.clone());
        if !is_ip {
            push_unique(format!("*.{base}"));
        }
    }

    for host in site_hosts {
        push_unique(host);
    }

    (!trusted.is_empty()).then_some(trusted)
}

/// Resolves a file-backed SQLite path from a [`DbSource`], returning `None` for non-SQLite
/// connections (e.g. Postgres) or in-memory SQLite databases.
fn sqlite_file_path_from_source(source: &DbSource, base_path: &Path) -> Option<PathBuf> {
    match source {
        DbSource::Url(url) => {
            let rest = url.strip_prefix("sqlite:")?;
            if rest.contains(":memory:") || rest.contains("mode=memory") {
                return None;
            }
            let path_part = rest.split('?').next().unwrap_or("");
            let path_str = path_part.strip_prefix("//").unwrap_or(path_part);
            if path_str.is_empty() || path_str == ":memory:" {
                return None;
            }
            let candidate = Path::new(path_str);
            Some(if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                base_path.join(candidate)
            })
        }
        DbSource::Sqlite(opts) => {
            if opts.in_memory {
                return None;
            }
            let raw = opts.filename.to_string_lossy();
            if raw == ":memory:" || raw.is_empty() {
                return None;
            }
            Some(if opts.filename.is_absolute() {
                opts.filename.clone()
            } else {
                base_path.join(&opts.filename)
            })
        }
        _ => None,
    }
}

/// Returns `true` when `source` targets SQLite (either explicit `DbSource::Sqlite` or a
/// `sqlite:` URL).
pub(crate) fn is_sqlite_db_source(source: &DbSource) -> bool {
    match source {
        DbSource::Sqlite(_) => true,
        DbSource::Url(url) => url.trim().starts_with("sqlite:"),
        _ => false,
    }
}

/// Returns `true` ONLY when `source` is a local SQLite database file on disk that already
/// contains the `cache_locks` table (safe for offline keyless CLI commands without network I/O
/// or missing-table crashes on Postgres or pre-`000009` SQLite workspaces).
pub(crate) fn connection_source_ready_for_cache_locks(source: &DbSource, base_path: &Path) -> bool {
    let Some(path) = sqlite_file_path_from_source(source, base_path) else {
        return false;
    };
    sqlite_file_has_table(&path, "cache_locks")
}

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
        "agent_conversations",
        "agent_conversation_messages",
        "entry_embeddings",
        "ai_proposals",
        "git_pending_mutations",
        "git_sync_runs",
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

fn render_inertia_csrf_redirect(request: &laravel::http::Request, cp_prefix: &str) -> Response {
    const EXPIRED_MSG: &str = "Your session expired. Please try again.";
    let normalized = normalize_cp_prefix(cp_prefix);
    let request_origin = request.origin();
    let back = Redirect::back()
        .status(StatusCode::SEE_OTHER)
        .with("error", EXPIRED_MSG)
        .with_header("vary", "X-Inertia")
        .with_header("cache-control", "private, no-store")
        .into_response();

    let safe_relative_target = back
        .headers()
        .get(laravel::http::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|loc| validated_cp_redirect_target(loc, Some(&request_origin), &normalized));

    if let Some(target) = safe_relative_target {
        return Redirect::to(target)
            .status(StatusCode::SEE_OTHER)
            .with("error", EXPIRED_MSG)
            .with_header("vary", "X-Inertia")
            .with_header("cache-control", "private, no-store")
            .into_response();
    }

    Redirect::to(normalized)
        .status(StatusCode::SEE_OTHER)
        .with("error", EXPIRED_MSG)
        .with_header("vary", "X-Inertia")
        .with_header("cache-control", "private, no-store")
        .into_response()
}

/// Extracts and validates the path component of a `Location` header, rejecting backslashes,
/// control characters, protocol-relative URLs, non-HTTP(S) schemes, and (when `expected_origin`
/// is supplied) cross-origin absolute URLs.
fn location_path(location: &str, expected_origin: Option<&str>) -> Option<String> {
    if location.is_empty() || location.contains('\\') || location.chars().any(char::is_control) {
        return None;
    }
    if location.starts_with('/') && !location.starts_with("//") {
        let path = location.split(['?', '#']).next().unwrap_or("/");
        return Some(path.to_owned());
    }
    let parsed = url::Url::parse(location)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))?;
    if let Some(expected_raw) = expected_origin {
        let actual_origin = parse_origin_header(&parsed.origin().ascii_serialization(), false)?;
        let expected_parsed = parse_origin_header(expected_raw, false)?;
        if actual_origin != expected_parsed {
            return None;
        }
    }
    Some(parsed.path().to_owned())
}

/// Validates a redirect `Location` against `expected_origin` and `cp_prefix`, returning a
/// normalized relative path (plus optional query string) guaranteed to stay on-origin inside CP.
fn validated_cp_redirect_target(
    location: &str,
    expected_origin: Option<&str>,
    normalized_cp_prefix: &str,
) -> Option<String> {
    let path = location_path(location, expected_origin)?;
    if !is_inertia_cp_page_path(&path, normalized_cp_prefix) {
        return None;
    }
    if location.starts_with('/') && !location.starts_with("//") {
        let without_fragment = location.split('#').next().unwrap_or(&path);
        return Some(without_fragment.to_owned());
    }
    let parsed = url::Url::parse(location).ok()?;
    let mut relative = parsed.path().to_owned();
    if let Some(query) = parsed.query() {
        relative.push('?');
        relative.push_str(query);
    }
    Some(relative)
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
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        HEADER_X_ROBOTS_TAG,
        HeaderValue::from_static("noindex, nofollow"),
    );
    response
}

#[cfg(test)]
mod tests {
    use laravel::config::database::{ConnectionConfig as DbConnectionConfig, SqliteOptions};

    use super::*;

    #[test]
    fn sqlite_db_database_env_registers_connection_when_database_url_is_absent() {
        let root = Path::new("/tmp/stoke-sqlite-test");
        let mut config = Config::default();
        config.database.default = "sqlite".to_owned();
        let env = Env::from_iter([("DB_DATABASE", "storage/stoke.sqlite")]);

        let parent = ensure_sqlite_connection_from_db_database(&mut config, &env, root);
        assert_eq!(
            parent.as_deref(),
            Some(Path::new("/tmp/stoke-sqlite-test/storage"))
        );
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
        let mem_parent = ensure_sqlite_connection_from_db_database(&mut config_mem, &mem_env, root);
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
        assert!(is_missing_operational_table_message(
            "no such table: entry_embeddings"
        ));
        assert!(is_missing_operational_table_message(
            r#"ERROR: relation "public.ai_proposals" does not exist"#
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

        let missing_opts =
            DbSource::Sqlite(SqliteOptions::new().filename("storage/missing.sqlite"));
        assert!(!connection_source_ready(&missing_opts, dir.path()));

        let existing_opts = DbSource::Sqlite(SqliteOptions::new().filename(&db_file));
        assert!(connection_source_ready(&existing_opts, dir.path()));

        let pg = DbSource::Url("postgres://user:pass@localhost/stoke".to_owned());
        assert!(connection_source_ready(&pg, dir.path()));
    }

    #[test]
    fn location_path_parses_paths_safely_without_query_or_scheme_confusion() {
        assert_eq!(
            location_path(
                "http://localhost:8000/cp/collections/articles?tab=main#top",
                Some("http://localhost:8000")
            )
            .as_deref(),
            Some("/cp/collections/articles")
        );
        assert_eq!(
            location_path("/cp/settings?saved=1", Some("http://localhost:8000")).as_deref(),
            Some("/cp/settings")
        );
        // Slashes inside query strings must never be mistaken for a `/cp` path.
        assert_eq!(
            location_path(
                "http://localhost:8000?next=/cp/articles",
                Some("http://localhost:8000")
            )
            .as_deref(),
            Some("/")
        );
        // Cross-origin absolute URLs, backslashes, control chars, protocol-relative URLs,
        // and non-HTTP schemes must fail closed (`None`).
        assert_eq!(
            location_path(
                "https://evil.example/cp/login",
                Some("https://cms.example.com")
            ),
            None
        );
        assert_eq!(
            location_path("/\\evil.example/cp/login", Some("https://cms.example.com")),
            None
        );
        assert_eq!(
            location_path(
                "/cp/login\r\nX-Injected: 1",
                Some("https://cms.example.com")
            ),
            None
        );
        assert_eq!(location_path("//evil.example/cp/login", None), None);
        assert_eq!(location_path("javascript:alert(1)//cp", None), None);

        assert_eq!(
            validated_cp_redirect_target(
                "https://cms.example.com/cp/entries?site=fr#top",
                Some("https://cms.example.com"),
                "/cp"
            )
            .as_deref(),
            Some("/cp/entries?site=fr")
        );
        assert_eq!(
            validated_cp_redirect_target(
                "https://evil.example/cp/entries",
                Some("https://cms.example.com"),
                "/cp"
            ),
            None
        );
    }

    #[test]
    fn compute_multi_site_trusted_hosts_registers_distinct_site_domains_without_wildcards() {
        let mut stoke = StokeConfig::default();
        stoke.sites[0].url = "https://fieldnotes.dev".to_owned();
        let mut cfg = Config::default();
        cfg.app.url = "https://fieldnotes.dev".to_owned();

        // Single site matching APP_URL leaves Laravel's default `TrustHosts` untouched.
        assert!(compute_multi_site_trusted_hosts(&stoke, &cfg).is_none());

        // Adding a second distinct site domain triggers explicit TrustHosts allowlist.
        let mut fr_site = stoke.sites[0].clone();
        fr_site.handle = "fr".to_owned();
        fr_site.url = "https://carnets.fr".to_owned();
        stoke.sites.push(fr_site);

        let trusted = compute_multi_site_trusted_hosts(&stoke, &cfg)
            .expect("multi-site distinct domain requires explicit trusted hosts");
        assert_eq!(
            trusted,
            vec![
                "fieldnotes.dev".to_owned(),
                "*.fieldnotes.dev".to_owned(),
                "carnets.fr".to_owned()
            ]
        );

        // On Laravel Cloud (`LARAVEL_CLOUD=1`), leave Cloud's native routed-host trust untouched.
        cfg.app.laravel_cloud = true;
        assert!(compute_multi_site_trusted_hosts(&stoke, &cfg).is_none());
    }

    #[test]
    fn connection_source_ready_for_cache_locks_rejects_postgres_and_unmigrated_sqlite() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        // Postgres URL returns false for offline keyless CLI commands.
        let pg = DbSource::Url("postgres://user:pass@prod-db:5432/stoke".to_owned());
        assert!(!connection_source_ready_for_cache_locks(&pg, dir.path()));

        // Missing or empty/unmigrated SQLite file returns false without creating files.
        let db_file = dir.path().join("storage/stoke.sqlite");
        let sqlite_url = DbSource::Url("sqlite://storage/stoke.sqlite?mode=rwc".to_owned());
        assert!(!connection_source_ready_for_cache_locks(
            &sqlite_url,
            dir.path()
        ));
        std::fs::create_dir_all(db_file.parent().unwrap()).unwrap();
        std::fs::write(&db_file, b"").unwrap();
        assert!(!connection_source_ready_for_cache_locks(
            &sqlite_url,
            dir.path()
        ));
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
        assert!(!is_inertia_cp_page_path(
            "/cp/api/taxonomies/tags/terms",
            "/cp"
        ));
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
                server_side_encryption: Some("aws:kms".to_owned()),
                kms_key_id: Some("alias/stoke-media".to_owned()),
                bucket_key_enabled: true,
                storage_class: Some("STANDARD_IA".to_owned()),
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
        assert_eq!(s3.server_side_encryption.as_deref(), Some("aws:kms"));
        assert_eq!(s3.kms_key_id.as_deref(), Some("alias/stoke-media"));
        assert!(s3.bucket_key_enabled);
        assert_eq!(s3.storage_class.as_deref(), Some("STANDARD_IA"));
        assert_eq!(
            s3.connect_timeout.map(std::time::Duration::from),
            Some(std::time::Duration::from_millis(2_500))
        );
        assert_eq!(
            s3.timeout.map(std::time::Duration::from),
            Some(std::time::Duration::from_millis(15_000))
        );
    }

    #[test]
    fn parse_trusted_forwarded_headers_validates_known_headers_fail_closed() {
        let parsed = parse_trusted_forwarded_headers_env(
            "X-Forwarded-For, x-forwarded-proto, X-Forwarded-For",
        )
        .expect("valid forwarded headers");
        assert_eq!(parsed, vec!["x-forwarded-for", "x-forwarded-proto"]);

        let err = parse_trusted_forwarded_headers_env("X-Forwarded-For, X-Evil-Header")
            .expect_err("unknown forwarded header must fail closed");
        assert!(err.contains("X-Evil-Header"));

        // Separator-only strings must fail closed instead of silently trusting all headers.
        for empty_list in [",", " , , ", "   "] {
            assert!(
                parse_trusted_forwarded_headers_env(empty_list).is_err(),
                "expected separator-only STOKE_TRUSTED_FORWARDED_HEADERS '{empty_list}' to fail closed"
            );
            assert!(
                parse_trusted_proxies_env(empty_list).is_err(),
                "expected separator-only STOKE_TRUSTED_PROXIES '{empty_list}' to fail closed"
            );
        }
    }

    #[test]
    fn ensure_sqlite_clamps_private_in_memory_pools_including_sqlite_url_and_mode_memory() {
        let root = Path::new("/tmp/stoke-sqlite-clamp-test");

        // Existing private `DATABASE_URL=sqlite::memory:` pool is clamped to 1.
        let mut cfg_url = Config::default();
        let mut conn = DbConnectionConfig::new("sqlite::memory:");
        conn.max_connections = 5;
        cfg_url.database.add_connection("sqlite", conn);
        ensure_sqlite_connection_from_db_database(&mut cfg_url, &Env::default(), root);
        assert_eq!(cfg_url.database.connections["sqlite"].max_connections, 1);

        // `DB_DATABASE=sqlite::memory:` and `sqlite://file:memdb?mode=memory` are clamped to 1.
        for db_val in [
            "sqlite::memory:",
            "sqlite://:memory:",
            "sqlite:file::memory:",
            "sqlite://file:memdb?mode=memory",
            "sqlite::memory:?not_cache=shared",
        ] {
            let mut cfg = Config::default();
            cfg.database.default = "sqlite".to_owned();
            let env = Env::from_iter([("DB_DATABASE", db_val)]);
            ensure_sqlite_connection_from_db_database(&mut cfg, &env, root);
            assert_eq!(
                cfg.database.connections["sqlite"].max_connections, 1,
                "expected private in-memory SQLite '{db_val}' to clamp max_connections to 1"
            );
        }

        // Shared-cache in-memory SQLite keeps multi-connection pool sizing intact.
        for shared_url in [
            "sqlite::memory:?cache=shared",
            "sqlite://file:memdb?mode=memory&cache=shared",
        ] {
            let mut cfg = Config::default();
            let mut conn = DbConnectionConfig::new(shared_url);
            conn.max_connections = 4;
            cfg.database.add_connection("sqlite", conn);
            ensure_sqlite_connection_from_db_database(&mut cfg, &Env::default(), root);
            assert_eq!(
                cfg.database.connections["sqlite"].max_connections, 4,
                "expected shared-cache SQLite '{shared_url}' to preserve max_connections"
            );
        }
    }

    #[test]
    fn preflight_signing_key_error_distinguishes_outside_site_vs_in_site_and_never_leaks_keys() {
        let outside = tempfile::TempDir::new().expect("outside dir");
        let empty_env = Env::default();
        let outside_err = preflight_signing_key_error_for_dir(outside.path(), &empty_env)
            .expect("missing key in production must fail preflight");
        assert!(
            outside_err
                .message
                .contains("STOKE_MEDIA_SIGNING_KEY or APP_KEY must be configured")
        );
        assert!(
            outside_err
                .hint
                .as_deref()
                .unwrap_or("")
                .contains("does not look like a Stoke site")
        );
        assert!(outside_err.details.contains("APP_ENV: production (default)"));
        assert!(outside_err.details.contains("APP_KEY: unset"));

        let site = tempfile::TempDir::new().expect("site dir");
        std::fs::create_dir_all(site.path().join("config")).unwrap();
        std::fs::write(site.path().join("config/stoke.yaml"), "brand:\n  name: Test\n").unwrap();
        let site_err = preflight_signing_key_error_for_dir(site.path(), &empty_env)
            .expect("missing key in site dir must fail preflight");
        assert!(
            site_err
                .hint
                .as_deref()
                .unwrap_or("")
                .contains("stoke key:generate")
        );
        assert!(site_err.details.contains("config/stoke.yaml: present"));

        // Local env or configured key passes preflight cleanly.
        assert!(
            preflight_signing_key_error_for_dir(
                outside.path(),
                &Env::from_iter([("APP_ENV", "local")])
            )
            .is_none()
        );
        assert!(
            preflight_signing_key_error_for_dir(
                site.path(),
                &Env::from_iter([("APP_KEY", "base64:super-secret-test-key")])
            )
            .is_none()
        );
    }
}
