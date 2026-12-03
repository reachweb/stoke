//! Inertia.js v3 middleware for the Stoke Control Panel (`/cp/*`).
//!
//! Scoped exclusively to Control Panel routes inside the `web` middleware group so
//! public site delivery and `/mcp` remain zero-Inertia and zero-session.

use laravel::http::Request;
use laravel::inertia::{self, Props, RootPage, props};
use laravel::view::Html;
use serde::Serialize;
use stoke_core::config::{BrandConfig, StokeConfig};

use crate::state::AppState;

/// Control Panel branding metadata shared with every Inertia page as `props.brand`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedBrand {
    /// Display name shown in the Control Panel header and navigation.
    pub name: String,
    /// Primary brand accent hex color (`#RGB` or `#RRGGBB`).
    pub accent_hex: String,
    /// URL mount prefix for Control Panel routes (e.g., `"/cp"`).
    pub cp_prefix: String,
}

impl From<&BrandConfig> for SharedBrand {
    fn from(brand: &BrandConfig) -> Self {
        Self {
            name: brand.name.clone(),
            accent_hex: brand.accent_hex.clone(),
            cp_prefix: brand.cp_prefix.clone(),
        }
    }
}

/// Handles Inertia v3 requests for the Stoke Control Panel.
///
/// - Renders `resources/views/app.html` as the root document on initial visits.
/// - Delegates asset versioning (`None`) to `laravel-rust`'s built-in Vite manifest hash
///   (`public/build/.vite/manifest.json` or `public/build/manifest.json`).
/// - Shares Control Panel `brand` (`name`, `accentHex`, `cpPrefix`) resolved from
///   [`StokeConfig`] / [`AppState`] without using the reserved `head` prop name.
#[derive(Debug, Clone, Copy, Default)]
pub struct HandleInertiaRequests;

impl HandleInertiaRequests {
    async fn resolve_brand() -> SharedBrand {
        if let Ok(config) = laravel::resolve::<StokeConfig>().await {
            return SharedBrand::from(&config.brand);
        }

        if let Ok(state) = laravel::resolve::<AppState>().await {
            let config_path = state.root_dir.join("config/stoke.yaml");
            if config_path.is_file()
                && let Ok(config) = StokeConfig::load_from_file(&config_path)
            {
                return SharedBrand::from(&config.brand);
            }

            let mut config = StokeConfig::default();
            let _ = config.apply_env_overrides(|key| std::env::var(key).ok());
            if !state.brand_name.is_empty() && state.brand_name.as_ref() != "Stoke" {
                config.brand.name = state.brand_name.to_string();
            }
            return SharedBrand::from(&config.brand);
        }

        let mut config = StokeConfig::default();
        let _ = config.apply_env_overrides(|key| std::env::var(key).ok());
        SharedBrand::from(&config.brand)
    }
}

impl inertia::Middleware for HandleInertiaRequests {
    fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
        page.view("app").render()
    }

    /// Returning `None` delegates asset versioning to `laravel::inertia`'s Vite manifest hash
    /// (`laravel_vite_rust::Vite::manifest_hash()`).
    fn version(&self) -> Option<String> {
        None
    }

    async fn share(&self, _request: &Request) -> laravel::Result<Props> {
        let brand = Self::resolve_brand().await;

        Ok(props! {
            brand,
        })
    }
}
