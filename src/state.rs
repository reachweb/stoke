use std::path::PathBuf;
use std::sync::Arc;

/// Shared CMS application state registered in the Laravel Rust service container.
///
/// Handlers extract this via `laravel::container::Inject<AppState>` (or resolve it
/// programmatically via `laravel::resolve::<AppState>()`).
#[derive(Debug, Clone)]
pub struct AppState {
    /// Root path of the Stoke workspace/content repository.
    pub root_dir: Arc<PathBuf>,
    /// Default brand name shown in the Control Panel and CLI.
    pub brand_name: Arc<str>,
}

impl AppState {
    /// Build default application state anchored to the current working directory.
    pub fn new() -> Self {
        let root_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let brand_name = std::env::var("STOKE_BRAND_NAME").unwrap_or_else(|_| "Stoke".to_owned());

        Self {
            root_dir: Arc::new(root_dir),
            brand_name: Arc::from(brand_name),
        }
    }

    /// Build application state with an explicit workspace root directory (useful in tests).
    pub fn with_root(root_dir: impl Into<PathBuf>, brand_name: impl Into<Arc<str>>) -> Self {
        Self {
            root_dir: Arc::new(root_dir.into()),
            brand_name: brand_name.into(),
        }
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}
