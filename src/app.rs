use std::path::PathBuf;

use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::model::Users;

use crate::models::User;
use crate::routes;
use crate::state::AppState;

/// Configure the Stoke Laravel Rust application anchored to the current working directory.
pub fn configure() -> ApplicationBuilder {
    let root_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    configure_with_root(root_dir)
}

/// Configure the Stoke Laravel Rust application anchored to an explicit workspace root.
///
/// Loads `config/stoke.yaml` once at boot, registers both `StokeConfig` and `AppState`
/// in the service container (eliminating per-request disk I/O), mounts public routes
/// statelessly via `routing.routes(...)`, and mounts the Control Panel at
/// `config.brand.cp_prefix` inside `routing.web(...)`.
pub fn configure_with_root(root_dir: impl Into<PathBuf>) -> ApplicationBuilder {
    let state = AppState::load_from_root(root_dir).unwrap_or_else(|err| {
        panic!("invalid Stoke configuration: {err}");
    });
    let config = (*state.config).clone();
    let cp_prefix = config.brand.cp_prefix.clone();
    let media_transform_state = state.media_transform_state.clone();

    Application::configure()
        .with_migrations(laravel::db::migrations!("database/migrations"))
        .with_auth(|auth, _| {
            auth.session::<Users<User>>();
        })
        .with_services(move |services| {
            services.instance(config);
            services.instance(media_transform_state);
            services.instance(state);
        })
        .with_routing(move |routing, _| {
            routing
                .routes(routes::web::public_routes)
                .web(move |route| routes::web::cp_routes(route, &cp_prefix))
                .api(routes::api::routes)
                .health("/up");
        })
        .with_middleware(|_middleware, _| {})
}
