use laravel::Application;

/// Build an isolated test application instance for `#[laravel::test]`.
///
/// Anchors `AppState` to `CARGO_MANIFEST_DIR` and uses an isolated per-test
/// in-memory SQLite database with all embedded migrations applied automatically
/// via `.refresh_database()`.
pub fn create() -> Application {
    crate::app::configure_with_root(env!("CARGO_MANIFEST_DIR"))
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .refresh_database()
        .create()
}
