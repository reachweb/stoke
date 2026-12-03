use laravel::Application;

/// Build an isolated test application instance for `#[laravel::test]`.
///
/// Uses an isolated per-test in-memory SQLite database with all embedded
/// migrations applied automatically via `.refresh_database()`.
pub fn create() -> Application {
    crate::app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .refresh_database()
        .create()
}
