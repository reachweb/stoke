use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::model::Users;

use crate::models::User;
use crate::routes;
use crate::state::AppState;

/// Configure the Stoke Laravel Rust application.
pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(laravel::db::migrations!("database/migrations"))
        .with_auth(|auth, _| {
            auth.session::<Users<User>>();
        })
        .with_services(|services| {
            services.instance(AppState::new());
        })
        .with_routing(|routing, _| {
            routing
                .web(routes::web::routes)
                .api(routes::api::routes)
                .health("/up");
        })
        .with_middleware(|_middleware, _| {})
}
