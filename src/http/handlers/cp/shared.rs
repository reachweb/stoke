//! Shared Control Panel Inertia v3 props builder (`T4.3`).
//!
//! Shares strictly typed global props across every `/cp/*` request without ever using
//! Inertia's reserved `head` prop name:
//! - `brand` (`name`, `accentHex`, `cpPrefix`, `version`)
//! - `auth.user` (`id`, `name`, `email`, `initials`, `isSuperAdmin`, `roles`, `primaryRole`, `permissions`)
//! - `nav` (`collections`, `taxonomies`, `globals`, `navigationsCount`, `assetsCount`, `git`)
//! - `sites` & `activeSite`
//! - `flash` (`success`, `error`, `info`, `warning`, `toast`)
//! - `aiPendingCount`

use laravel::http::Request;
use laravel::inertia::{Props, props};
use serde::Serialize;
use serde_json::Value;
use stoke_core::config::{BrandConfig, SiteConfig, StokeConfig};
use url::Url;

use crate::models::{EditorialReview, User};
use crate::state::AppState;

/// Session key tracking the currently selected multi-site handle inside the Control Panel.
pub const ACTIVE_SITE_SESSION_KEY: &str = "stoke.active_site";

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
    /// Running Stoke CMS package version.
    pub version: String,
}

impl From<&BrandConfig> for SharedBrand {
    fn from(brand: &BrandConfig) -> Self {
        Self {
            name: brand.name.clone(),
            accent_hex: brand.accent_hex.clone(),
            cp_prefix: brand.cp_prefix.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }
}

/// Sanitized authenticated Control Panel user shared as `props.auth.user`.
///
/// Explicitly omits `password` and `remember_token` (defense-in-depth alongside `#[serde(skip)]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedUser {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub initials: String,
    pub is_super_admin: bool,
    pub roles: Vec<String>,
    pub primary_role: String,
    pub permissions: Vec<String>,
}

/// Wrapper for `props.auth`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedAuth {
    pub user: Option<SharedUser>,
}

/// Sidebar collection link summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedNavCollection {
    pub handle: String,
    pub title: String,
    pub entry_count: usize,
    pub route_pattern: Option<String>,
}

/// Sidebar taxonomy link summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedNavTaxonomy {
    pub handle: String,
    pub title: String,
    pub term_count: usize,
}

/// Sidebar global set link summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedNavGlobal {
    pub handle: String,
    pub title: String,
}

/// Sidebar Git footer & badge summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedGitSummary {
    pub enabled: bool,
    pub branch: String,
    pub ahead: usize,
    pub synced_label: String,
}

/// Control Panel navigation counts & lists shared as `props.nav`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedNav {
    pub collections: Vec<SharedNavCollection>,
    pub taxonomies: Vec<SharedNavTaxonomy>,
    pub globals: Vec<SharedNavGlobal>,
    pub navigations_count: usize,
    pub assets_count: usize,
    pub git: SharedGitSummary,
}

/// Site summary shared in `props.sites` and `props.activeSite`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedSite {
    pub handle: String,
    pub name: String,
    pub locale: String,
    pub url_prefix: String,
    pub domain: String,
    pub monogram: String,
    pub is_default: bool,
}

/// Flashed toast messages shared as `props.flash`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedFlash {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub success: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toast: Option<Value>,
}

/// Computes deterministic 1–2 character initials from a display name.
#[must_use]
pub fn initials_for_name(name: &str) -> String {
    let chars: Vec<char> = name
        .split_whitespace()
        .filter_map(|part| part.chars().next())
        .take(2)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if chars.is_empty() {
        "ST".to_owned()
    } else {
        chars.into_iter().collect()
    }
}

/// Extracts a clean display domain (host[:port]) from a configured site URL.
#[must_use]
pub fn extract_site_domain(site: &SiteConfig) -> String {
    if !site.url.trim().is_empty()
        && let Ok(parsed) = Url::parse(site.url.trim())
        && let Some(host) = parsed.host_str()
    {
        return match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
    }

    if site.url_prefix == "/" {
        "localhost".to_owned()
    } else {
        site.url_prefix.clone()
    }
}

impl From<&SiteConfig> for SharedSite {
    fn from(site: &SiteConfig) -> Self {
        Self {
            handle: site.handle.clone(),
            name: site.name.clone(),
            locale: site.locale.clone(),
            url_prefix: site.url_prefix.clone(),
            domain: extract_site_domain(site),
            monogram: initials_for_name(&site.name),
            is_default: site.default,
        }
    }
}

/// Projects an authenticated [`User`] (with eager-loaded roles/permissions) into [`SharedUser`].
pub async fn project_shared_user(user: &User) -> SharedUser {
    let roles_models = match user.roles.try_loaded() {
        Some(loaded) => loaded.to_vec(),
        None => user.roles().get().await.unwrap_or_default(),
    };

    let mut role_titles: Vec<String> = Vec::with_capacity(roles_models.len());
    let mut permissions: Vec<String> = Vec::new();

    if user.is_super_admin {
        permissions.push("*".to_owned());
    }

    for role in &roles_models {
        role_titles.push(role.title.clone());
        for perm in role.permissions_iter() {
            if !permissions.iter().any(|existing| existing == perm) {
                permissions.push(perm.to_owned());
            }
        }
    }

    let primary_role = if user.is_super_admin {
        "Admin".to_owned()
    } else {
        role_titles
            .first()
            .cloned()
            .unwrap_or_else(|| "Member".to_owned())
    };

    SharedUser {
        id: user.id,
        name: user.name.clone(),
        email: user.email.clone(),
        initials: initials_for_name(&user.name),
        is_super_admin: user.is_super_admin,
        roles: role_titles,
        primary_role,
        permissions,
    }
}

/// Resolves the active [`StokeConfig`] from the live `ContentStore` inside `AppState` (so
/// runtime edits to `config/stoke.yaml` reflect immediately), falling back to container
/// `StokeConfig` or defaults.
pub async fn resolve_stoke_config() -> StokeConfig {
    if let Ok(state) = laravel::resolve::<AppState>().await {
        return (*state.content_store.config()).clone();
    }
    if let Ok(config) = laravel::resolve::<StokeConfig>().await {
        return (*config).clone();
    }
    StokeConfig::default()
}

/// Builds the full global Inertia [`Props`] shared on every `/cp/*` request.
pub async fn build_shared_props(request: &Request) -> laravel::Result<Props> {
    let config = resolve_stoke_config().await;
    let brand = SharedBrand::from(&config.brand);

    // Resolve authenticated user (gracefully `None` on guest routes or minimal non-DB smoke apps).
    let maybe_user: Option<User> = request.user().await.ok().flatten();
    let shared_user = match maybe_user.as_ref() {
        Some(user) => Some(project_shared_user(user).await),
        None => None,
    };
    let auth = SharedAuth { user: shared_user };

    // Resolve sites + active site from session (validated strictly against configured sites).
    let sites: Vec<SharedSite> = config.sites.iter().map(SharedSite::from).collect();
    let session_site: Option<String> = request
        .session()
        .ok()
        .and_then(|s| s.get::<String>(ACTIVE_SITE_SESSION_KEY));
    let active_site = session_site
        .as_deref()
        .and_then(|handle| sites.iter().find(|s| s.handle == handle))
        .or_else(|| sites.iter().find(|s| s.is_default))
        .or_else(|| sites.first())
        .cloned()
        .unwrap_or_else(|| SharedSite {
            handle: "default".to_owned(),
            name: brand.name.clone(),
            locale: "en".to_owned(),
            url_prefix: "/".to_owned(),
            domain: "localhost".to_owned(),
            monogram: initials_for_name(&brand.name),
            is_default: true,
        });

    // Build live navigation metadata and full site roster strictly for authenticated CP users.
    // Unauthenticated `/cp/login` and `/cp/setup` visits receive empty nav metadata and only
    // the active public site branding so internal collection names, counts, and Git branches
    // are never disclosed to guests.
    let (nav, exposed_sites) = if auth.user.is_some() {
        (build_shared_nav(&config, &active_site.handle).await, sites)
    } else {
        (
            SharedNav {
                collections: Vec::new(),
                taxonomies: Vec::new(),
                globals: Vec::new(),
                navigations_count: 0,
                assets_count: 0,
                git: SharedGitSummary {
                    enabled: false,
                    branch: String::new(),
                    ahead: 0,
                    synced_label: String::new(),
                },
            },
            vec![active_site.clone()],
        )
    };

    // Pull flashed messages from the session if present.
    let flash = request
        .session()
        .ok()
        .map(|session| SharedFlash {
            success: session.get::<String>("success"),
            error: session.get::<String>("error"),
            info: session.get::<String>("info"),
            warning: session.get::<String>("warning"),
            toast: session.get::<Value>("toast"),
        })
        .unwrap_or_default();

    // Count pending AI/MCP & editorial reviews when operational DB is available and user is signed in.
    let ai_pending_count: u64 = if auth.user.is_some() {
        EditorialReview::query()
            .filter(EditorialReview::status.eq("in_review"))
            .count()
            .await
            .unwrap_or(0)
    } else {
        0
    };

    Ok(props! {
        brand,
        auth,
        nav,
        sites => exposed_sites,
        activeSite => active_site,
        flash,
        aiPendingCount => ai_pending_count,
    })
}

async fn build_shared_nav(config: &StokeConfig, active_site: &str) -> SharedNav {
    let git = SharedGitSummary {
        enabled: config.git.enabled,
        branch: config.git.branch.clone(),
        ahead: 0,
        synced_label: if config.git.enabled {
            "synced".to_owned()
        } else {
            "local files".to_owned()
        },
    };

    let Ok(state) = laravel::resolve::<AppState>().await else {
        return SharedNav {
            collections: Vec::new(),
            taxonomies: Vec::new(),
            globals: Vec::new(),
            navigations_count: 0,
            assets_count: 0,
            git,
        };
    };

    let graph = state.content_store.load();

    let mut collections: Vec<SharedNavCollection> = graph
        .collections
        .values()
        .map(|col| {
            let entry_count = graph
                .entries_by_collection
                .get(&col.handle)
                .map(|ids| {
                    ids.iter()
                        .filter(|id| {
                            graph
                                .entries_by_id
                                .get(*id)
                                .is_some_and(|entry| entry.site == active_site)
                        })
                        .count()
                })
                .unwrap_or(0);
            SharedNavCollection {
                handle: col.handle.clone(),
                title: col.title.clone(),
                entry_count,
                route_pattern: col.route.clone(),
            }
        })
        .collect();
    collections.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));

    let mut taxonomies: Vec<SharedNavTaxonomy> = graph
        .taxonomies
        .values()
        .map(|tax| {
            let term_count = graph
                .terms_by_id
                .values()
                .filter(|term| term.taxonomy == tax.handle && term.site == active_site)
                .count();
            SharedNavTaxonomy {
                handle: tax.handle.clone(),
                title: tax.title.clone(),
                term_count,
            }
        })
        .collect();
    taxonomies.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));

    let mut globals: Vec<SharedNavGlobal> = graph
        .globals
        .values()
        .filter(|g| g.site == active_site)
        .map(|g| SharedNavGlobal {
            handle: g.handle.clone(),
            title: g.title.clone().unwrap_or_else(|| g.handle.clone()),
        })
        .collect();
    globals.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));

    let navigations_count = graph
        .navigations
        .keys()
        .filter(|(site, _)| site == active_site)
        .count();

    let assets_count = state
        .media_service
        .list_folder("", true)
        .await
        .map(|list| list.len())
        .unwrap_or(0);

    SharedNav {
        collections,
        taxonomies,
        globals,
        navigations_count,
        assets_count,
        git,
    }
}
