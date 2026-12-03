use laravel::Application;

/// Build an isolated test application instance for `#[laravel::test]`.
pub fn create() -> Application {
    crate::app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .create()
}
