use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use laravel::Application;
use laravel::config::app::Environment;
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::{ApplicationBuilder, ServiceProvider};
use laravel::model::Users;
use stoke_core::config::StokeConfig;

use crate::http::middleware::html_cache::spawn_store_invalidation_listener;
use crate::http::middleware::mcp_auth::McpAuthState;
use crate::http::middleware::security_headers::StokeSecurityHeaders;
use crate::models::User;
use crate::routes;
use crate::services::mcp_sinks::McpHttpRuntime;
use crate::services::webhooks::{WebhookDispatcher, WebhookDispatcherConfig, WebhooksConfig};
use crate::state::{AppState, resolve_media_signing_key_from_config};

/// Service provider that resolves the media HMAC signing key AFTER `laravel-rust` loads `.env`
/// (ensuring `STOKE_MEDIA_SIGNING_KEY` and `APP_KEY` from `.env` are honored and failing closed
/// outside `local`/`testing` environments) and propagates [`AppState`] initialization errors
/// cleanly through [`ServiceProvider::boot`] instead of panicking.
struct StokeCoreProvider {
    root_dir: PathBuf,
    stoke_config: StokeConfig,
    resolved_key: Arc<OnceLock<Result<Arc<[u8]>, String>>>,
    resolved_mcp_env: Arc<OnceLock<(bool, Option<String>)>>,
    init_error: Arc<OnceLock<String>>,
}

impl StokeCoreProvider {
    fn new(root_dir: PathBuf, stoke_config: StokeConfig) -> Self {
        Self {
            root_dir,
            stoke_config,
            resolved_key: Arc::new(OnceLock::new()),
            resolved_mcp_env: Arc::new(OnceLock::new()),
            init_error: Arc::new(OnceLock::new()),
        }
    }
}

impl ServiceProvider for StokeCoreProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        let resolved = resolve_media_signing_key_from_config(config, env);
        let _ = self.resolved_key.set(resolved);
        let include_loopback = matches!(config.app.env, Environment::Local | Environment::Testing);
        let app_url = env.get::<String>("APP_URL");
        let _ = self.resolved_mcp_env.set((include_loopback, app_url));
    }

    fn register(&self, app: &mut Registrar) {
        let signing_key = match self.resolved_key.get() {
            Some(Ok(key)) => Arc::clone(key),
            _ => Arc::from(&[][..]),
        };
        let (include_loopback, app_url) = self
            .resolved_mcp_env
            .get()
            .cloned()
            .unwrap_or((false, None));
        let mcp_auth_state = Arc::new(McpAuthState::from_config(
            &self.stoke_config,
            app_url.as_deref(),
            include_loopback,
        ));
        app.instance(McpHttpRuntime::new(mcp_auth_state));
        app.instance(self.stoke_config.clone());
        match AppState::try_from_config_with_signing_key(
            self.root_dir.clone(),
            self.stoke_config.clone(),
            signing_key,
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
        if let Ok(state) = app.resolve::<AppState>().await {
            let _html_cache_task = spawn_store_invalidation_listener(
                Arc::clone(&state.html_cache),
                &state.content_store,
            );

            if let Err(err) = state.search_index().await {
                tracing::warn!(error = %err, "failed to pre-warm Control Panel FTS5 search index at boot");
            }

            let webhooks_path = state.root().join("config/webhooks.yaml");
            match WebhooksConfig::load_from_file_or_default(&webhooks_path) {
                Ok(webhooks_cfg) if webhooks_cfg.endpoints.iter().any(|ep| ep.enabled) => {
                    let dispatcher = Arc::new(WebhookDispatcher::from_config(
                        webhooks_cfg,
                        WebhookDispatcherConfig::default(),
                    ));
                    let _webhook_task = WebhookDispatcher::spawn_listener(
                        dispatcher,
                        Arc::clone(&state.content_store),
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    return Err(std::io::Error::other(format!(
                        "failed to load {}: {err}",
                        webhooks_path.display()
                    ))
                    .into());
                }
            }
        }
        Ok(())
    }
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
    let stoke_config = StokeConfig::load_from_file_or_default(&config_path).unwrap_or_else(|err| {
        panic!("invalid Stoke configuration: {err}");
    });
    let cp_prefix = stoke_config.brand.cp_prefix.clone();
    let cp_prefix_for_headers = cp_prefix.clone();
    let mcp_path = stoke_config.mcp.http_path.clone();

    Application::configure()
        .with_migrations(laravel::db::migrations!("database/migrations"))
        .with_auth(|auth, _| {
            auth.session::<Users<User>>();
        })
        .with_providers(move |providers| {
            providers.add(StokeCoreProvider::new(root_dir, stoke_config));
        })
        .with_commands(|commands, _| {
            routes::console::register(commands);
        })
        .with_routing(move |routing, _| {
            routing
                .routes(move |route| routes::api::mcp_routes(route, &mcp_path))
                .routes(routes::web::public_routes)
                .web(move |route| routes::web::cp_routes(route, &cp_prefix))
                .channels(routes::channels::routes)
                .api(routes::api::routes)
                .health("/up");
        })
        .with_middleware(move |middleware, config| {
            middleware
                .remove::<laravel::http::middleware::SecurityHeaders>()
                .prepend(StokeSecurityHeaders::from_config(
                    &cp_prefix_for_headers,
                    config,
                ));
        })
}
