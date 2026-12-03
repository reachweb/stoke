use std::path::{Path, PathBuf};
use std::sync::Arc;

use stoke_core::config::{ConfigError, StokeConfig};

/// Shared CMS application state registered in the Laravel Rust service container.
///
/// Handlers extract this via `laravel::container::Inject<AppState>` (or resolve it
/// programmatically via `laravel::resolve::<AppState>()`).
#[derive(Debug, Clone)]
pub struct AppState {
    /// Root path of the Stoke workspace/content repository.
    pub root_dir: Arc<PathBuf>,
    /// Loaded and validated CMS configuration (loaded once at boot).
    pub config: Arc<StokeConfig>,
    /// Brand name synced from `config.brand.name`.
    pub brand_name: Arc<str>,
}

impl AppState {
    /// Load configuration from `<cwd>/config/stoke.yaml` (or defaults) and build state.
    pub fn new() -> Self {
        let root_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::load_from_root(root_dir).unwrap_or_else(|err| {
            panic!("failed to load Stoke configuration: {err}");
        })
    }

    /// Load and validate `config/stoke.yaml` (or zero-config defaults) anchored at `root_dir`.
    pub fn load_from_root(root_dir: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let root_dir = root_dir.into();
        let config_path = root_dir.join("config/stoke.yaml");
        let config = StokeConfig::load_from_file_or_default(&config_path)?;
        Ok(Self::from_config(root_dir, config))
    }

    /// Build application state from an already-loaded [`StokeConfig`].
    pub fn from_config(root_dir: impl Into<PathBuf>, config: StokeConfig) -> Self {
        let brand_name: Arc<str> = Arc::from(config.brand.name.as_str());
        Self {
            root_dir: Arc::new(root_dir.into()),
            config: Arc::new(config),
            brand_name,
        }
    }

    /// Build application state with an explicit workspace root directory and brand name (tests).
    pub fn with_root(root_dir: impl Into<PathBuf>, brand_name: impl Into<Arc<str>>) -> Self {
        let root_dir = root_dir.into();
        let brand_name = brand_name.into();
        let mut config = StokeConfig::default();
        config.brand.name = brand_name.to_string();

        Self {
            root_dir: Arc::new(root_dir),
            config: Arc::new(config),
            brand_name,
        }
    }

    /// Convenience accessor for the workspace root path.
    pub fn root(&self) -> &Path {
        self.root_dir.as_path()
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}
