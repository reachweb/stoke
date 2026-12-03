use laravel::Application;
use laravel::foundation::ApplicationBuilder;

use crate::routes;
use crate::state::AppState;

/// Configure the Stoke Laravel Rust application.
pub fn configure() -> ApplicationBuilder {
    Application::configure()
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
