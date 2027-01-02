//! Shared Control Panel Inertia v3 props builder (`T4.3`, `T5.1`).
//!
//! Shares strictly typed global props across every `/cp/*` request without ever using
//! Inertia's reserved `head` prop name:
//! - `brand` (`name`, `accentHex`, `cpPrefix`, `version`)
//! - `auth.user` (`id`, `name`, `email`, `initials`, `isSuperAdmin`, `roles`, `primaryRole`, `permissions`)
//! - `nav` (`collections`, `taxonomies`, `globals`, `navigationsCount`, `assetsCount`, `git`)
//! - `sites` & `activeSite`
//! - `flash` (`success`, `error`, `info`, `warning`, `toast`)
//! - `aiPendingCount`
//! - `reverb` (public browser WebSocket config; NEVER includes `REVERB_APP_SECRET` or `REVERB_APP_ID`)
//! - `ai` (sanitized read-only AI feature/capability/budget flags; NEVER includes API keys or secrets)

use laravel::config::ai::Ai;
use laravel::config::broadcasting::{Broadcasting, ConnectionConfig};
use laravel::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderValue, X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::inertia::{Props, props};
use serde::Serialize;
use serde_json::Value;
use stoke_core::config::{BrandConfig, MediaFit, SiteConfig, StokeConfig};
use stoke_templates::SiteRouter;
use url::Url;

use crate::compat::ai::{
    AiStatusReport, build_ai_config_for_workspace, configured_capabilities_map,
    read_daily_token_usage_readonly,
};
use crate::http::handlers::cp::ai_inbox::AI_INBOX_VIEW_PERMISSIONS;
use crate::http::handlers::cp::forms::{FORMS_VIEW_PERMISSIONS, SUBMISSIONS_VIEW_PERMISSIONS};
use crate::http::handlers::cp::git::GIT_VIEW_PERMISSIONS;
use crate::http::handlers::cp::taxonomies::can_view_taxonomy;
use crate::models::{AiProposal, EditorialReview, User};
use crate::services::form_submissions::FormSubmissionService;
use crate::services::git_automation::{LatestGitSyncSnapshot, load_latest_git_sync_snapshot};
use crate::state::AppState;

/// Session key tracking the currently selected multi-site handle inside the Control Panel.
pub const ACTIVE_SITE_SESSION_KEY: &str = "stoke.active_site";

/// Raw bytes of `resources/brand/favicon.svg` embedded verbatim into the Stoke binary so
/// `/cp/favicon.svg` works regardless of the runtime working directory.
pub const STOKE_FAVICON_SVG: &[u8] = include_bytes!("../../../../resources/brand/favicon.svg");

/// Serves `resources/brand/favicon.svg` for the Control Panel with strict SVG sandboxing
/// (`style-src 'unsafe-inline'` allows the embedded `prefers-color-scheme: dark` media query).
pub async fn serve_favicon() -> Response {
    let mut response = (StatusCode::OK, STOKE_FAVICON_SVG).into_response();
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("image/svg+xml; charset=utf-8"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    response
}

/// Control Panel branding metadata shared with every Inertia page as `props.brand`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedBrand {
    /// Display name shown in the Control Panel header and navigation.
    pub name: String,
    /// Optional custom brand logo SVG override (`None` displays Stoke's robin logo when name is `"Stoke"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo_svg: Option<String>,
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
            logo_svg: brand.logo_svg.clone(),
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
    pub is_repo: bool,
    pub branch: String,
    pub ahead: usize,
    pub behind: usize,
    pub syncing: bool,
    pub has_conflict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    pub synced_label: String,
}

impl SharedGitSummary {
    fn from_live_git(live_git: Option<&stoke_git::GitSummary>) -> Self {
        match live_git {
            Some(live) if live.is_repo => Self {
                enabled: true,
                is_repo: true,
                branch: live.branch.clone(),
                ahead: live.ahead,
                behind: live.behind,
                syncing: false,
                has_conflict: false,
                sync_status: None,
                pr_url: None,
                synced_label: live.synced_label.clone(),
            },
            Some(live) => Self {
                enabled: false,
                is_repo: false,
                branch: String::new(),
                ahead: 0,
                behind: 0,
                syncing: false,
                has_conflict: false,
                sync_status: None,
                pr_url: None,
                synced_label: if live.synced_label.trim().is_empty() {
                    "local files".to_owned()
                } else {
                    live.synced_label.clone()
                },
            },
            None => Self {
                enabled: false,
                is_repo: false,
                branch: String::new(),
                ahead: 0,
                behind: 0,
                syncing: false,
                has_conflict: false,
                sync_status: None,
                pr_url: None,
                synced_label: "local files".to_owned(),
            },
        }
    }

    fn with_sync_snapshot(mut self, snap: LatestGitSyncSnapshot) -> Self {
        if !self.is_repo && !self.enabled {
            return self;
        }
        self.syncing = snap.syncing;
        self.has_conflict = snap.has_conflict;
        self.sync_status = snap.status;
        self.pr_url = snap.pr_url;
        if self.syncing {
            self.synced_label = "syncing…".to_owned();
        } else if self.has_conflict {
            self.synced_label = "conflict".to_owned();
        }
        self
    }
}

/// Control Panel navigation counts & lists shared as `props.nav`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedNav {
    pub collections: Vec<SharedNavCollection>,
    pub taxonomies: Vec<SharedNavTaxonomy>,
    pub globals: Vec<SharedNavGlobal>,
    pub forms_count: usize,
    pub forms_unread_count: u64,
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
    /// Public homepage: a path on the current host, or an absolute URL when another host serves it.
    pub home_url: String,
    pub monogram: String,
    pub is_default: bool,
}

/// Configured responsive image preset exposed to Control Panel dialogs (`V2.5`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedMediaPreset {
    pub name: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fit: String,
}

/// Configured media dimension limits exposed to Control Panel crop dialogs (`V2.5`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedMediaLimits {
    pub max_width: u32,
    pub max_height: u32,
}

fn media_fit_slug(fit: MediaFit) -> &'static str {
    match fit {
        MediaFit::Cover => "cover",
        MediaFit::Contain => "contain",
        MediaFit::Crop => "crop",
        MediaFit::Inside => "inside",
    }
}

fn build_shared_media_presets(config: &StokeConfig) -> Vec<SharedMediaPreset> {
    config
        .media
        .presets
        .iter()
        .map(|(name, preset)| SharedMediaPreset {
            name: name.clone(),
            width: preset.width,
            height: preset.height,
            fit: media_fit_slug(preset.fit).to_owned(),
        })
        .collect()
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

/// Resolved optional browser-facing Reverb origin (`STOKE_REVERB_PUBLIC_URL`) captured at boot
/// from `.env` / test environment overrides so handlers stay isolated from process-global env.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReverbPublicUrl(pub Option<String>);

/// Public browser-safe Laravel Reverb WebSocket configuration shared as `props.reverb` (`T5.1`).
///
/// Strictly omits `REVERB_APP_SECRET` and `REVERB_APP_ID`. Always emitted with `enabled: false`
/// for unauthenticated guests and whenever `BROADCAST_CONNECTION` is not a valid Reverb driver
/// so the browser degrades cleanly to HTTP polling without attempting dead WebSocket connections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedReverbConfig {
    pub enabled: bool,
    pub key: Option<String>,
    pub ws_host: Option<String>,
    pub ws_port: Option<u16>,
    pub wss_port: Option<u16>,
    pub ws_path: String,
    pub force_tls: bool,
    pub auth_endpoint: String,
}

impl SharedReverbConfig {
    /// Disabled Reverb configuration prompting the browser client to degrade to HTTP polling.
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            key: None,
            ws_host: None,
            ws_port: None,
            wss_port: None,
            ws_path: String::new(),
            force_tls: false,
            auth_endpoint: "/broadcasting/auth".to_owned(),
        }
    }

    /// Derives browser-safe Reverb connection parameters from the application's broadcasting and
    /// Reverb server configuration. Never reads or exposes `REVERB_APP_SECRET` or `REVERB_APP_ID`.
    #[must_use]
    pub fn from_broadcasting(
        broadcasting: &Broadcasting,
        server_path: &str,
        authenticated: bool,
    ) -> Self {
        Self::from_broadcasting_with_public_url(broadcasting, server_path, None, authenticated)
    }

    /// Derives browser-safe Reverb connection parameters from broadcasting settings and an optional
    /// browser-facing `STOKE_REVERB_PUBLIC_URL` override (`http://`, `https://`, `ws://`, or
    /// `wss://` origin).
    ///
    /// Separating internal server-to-Reverb publishing (`REVERB_HOST=reverb` in Docker Compose or
    /// `REVERB_HOST=127.0.0.1` behind a reverse proxy) from the browser-facing WebSocket origin
    /// lets browsers connect over the public host/TLS scheme while the app publishes internally.
    /// Fails closed to [`Self::disabled`] if `public_url` is non-empty and malformed/unsafe.
    #[must_use]
    pub fn from_broadcasting_with_public_url(
        broadcasting: &Broadcasting,
        server_path: &str,
        public_url: Option<&str>,
        authenticated: bool,
    ) -> Self {
        if !authenticated {
            return Self::disabled();
        }

        let Some(ConnectionConfig::Reverb(settings)) =
            broadcasting.connections.get(&broadcasting.default)
        else {
            return Self::disabled();
        };

        let app_id = settings.app_id.trim();
        let key = settings.key.trim();
        if app_id.is_empty()
            || !app_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            || key.is_empty()
            || settings.secret.trim().is_empty()
        {
            return Self::disabled();
        }

        let Some(internal_origin) = parse_clean_reverb_origin(settings.endpoint.trim(), false)
        else {
            return Self::disabled();
        };

        let target_origin = match public_url.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw_public) => {
                let Some(parsed) = parse_clean_reverb_origin(raw_public, true) else {
                    return Self::disabled();
                };
                parsed
            }
            None => internal_origin,
        };

        let Some(host) = target_origin.host_str() else {
            return Self::disabled();
        };

        let force_tls = matches!(target_origin.scheme(), "https" | "wss");
        let port = target_origin
            .port_or_known_default()
            .unwrap_or(if force_tls { 443 } else { 80 });
        let trimmed_path = server_path.trim().trim_matches('/');
        let ws_path = if trimmed_path.is_empty() {
            String::new()
        } else {
            format!("/{trimmed_path}")
        };

        Self {
            enabled: true,
            key: Some(key.to_owned()),
            ws_host: Some(host.to_owned()),
            ws_port: Some(port),
            wss_port: Some(port),
            ws_path,
            force_tls,
            auth_endpoint: "/broadcasting/auth".to_owned(),
        }
    }
}

fn parse_clean_reverb_origin(raw: &str, allow_ws_schemes: bool) -> Option<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | ',' | '\'' | '"'))
    {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    let valid_scheme = if allow_ws_schemes {
        matches!(parsed.scheme(), "http" | "https" | "ws" | "wss")
    } else {
        matches!(parsed.scheme(), "http" | "https")
    };
    if !valid_scheme
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || (parsed.path() != "/" && !parsed.path().is_empty())
    {
        return None;
    }
    parsed.host_str().filter(|h| !h.is_empty())?;
    Some(parsed)
}

/// Sanitized per-capability readiness booleans exposed inside `props.ai.capabilities` (`R8.1` Wave 6).
///
/// Strictly boolean readiness flags — zero API keys, endpoints, or secrets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedAiCapabilities {
    pub text: bool,
    pub embeddings: bool,
    pub classification: bool,
    pub images: bool,
    pub audio: bool,
    pub transcription: bool,
    pub alt_text: bool,
}

/// Sanitized read-only AI feature posture shared as `props.ai` across Control Panel pages (`R8.1` Wave 6).
///
/// Always emitted with `enabled: false` and zero usage metrics for unauthenticated guests
/// (`/cp/login`, `/cp/setup`). Never serializes API keys, secrets, or provider credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedAiConfig {
    pub enabled: bool,
    pub draft_only_policy: bool,
    pub model_tier: String,
    pub capabilities: SharedAiCapabilities,
    pub semantic_search_enabled: bool,
    pub daily_token_usage: u64,
    pub daily_token_budget: Option<u64>,
}

impl SharedAiConfig {
    /// Fail-closed disabled AI posture returned for unauthenticated guests or disabled workspaces.
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            draft_only_policy: true,
            model_tier: "balanced".to_owned(),
            capabilities: SharedAiCapabilities::default(),
            semantic_search_enabled: false,
            daily_token_usage: 0,
            daily_token_budget: None,
        }
    }

    /// Computes browser-safe [`SharedAiConfig`] directly from `stoke_config` and `ai_config`
    /// without running `agent_conversations` schema introspection or provider vector allocations.
    #[must_use]
    pub fn from_live_configs(
        stoke_config: &StokeConfig,
        ai_config: &Ai,
        daily_token_usage: u64,
        authenticated: bool,
    ) -> Self {
        if !authenticated {
            return Self::disabled();
        }
        let configured = configured_capabilities_map(stoke_config, ai_config);
        let cap = |name: &str| configured.get(name).copied().unwrap_or(false);
        let text = cap("text");
        let embeddings = cap("embeddings");
        let capabilities = SharedAiCapabilities {
            text,
            embeddings,
            classification: cap("classification"),
            images: cap("images"),
            audio: cap("audio"),
            transcription: cap("transcription"),
            alt_text: stoke_config.ai.enabled && stoke_config.ai.media.alt_text_enabled && text,
        };
        Self {
            enabled: stoke_config.ai.enabled,
            draft_only_policy: stoke_config.ai.draft_only_policy,
            model_tier: stoke_config.ai.model_tier.as_str().to_owned(),
            semantic_search_enabled: stoke_config.ai.enabled && embeddings,
            capabilities,
            daily_token_usage,
            daily_token_budget: stoke_config.ai.daily_token_budget,
        }
    }

    /// Projects a secret-free [`AiStatusReport`] into browser-safe [`SharedAiConfig`].
    #[must_use]
    pub fn from_status_report(report: &AiStatusReport, authenticated: bool) -> Self {
        if !authenticated {
            return Self::disabled();
        }
        let cap = |name: &str| {
            report
                .configured_capabilities
                .get(name)
                .copied()
                .unwrap_or(false)
        };
        let text = cap("text");
        let embeddings = cap("embeddings");
        let capabilities = SharedAiCapabilities {
            text,
            embeddings,
            classification: cap("classification"),
            images: cap("images"),
            audio: cap("audio"),
            transcription: cap("transcription"),
            alt_text: report.enabled && report.alt_text_enabled && text,
        };
        Self {
            enabled: report.enabled,
            draft_only_policy: report.draft_only_policy,
            model_tier: report.model_tier.as_str().to_owned(),
            semantic_search_enabled: report.enabled && embeddings,
            capabilities,
            daily_token_usage: report.token_budget.used_tokens,
            daily_token_budget: report.token_budget.daily_limit,
        }
    }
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

impl SharedSite {
    /// Projects `site` for a Control Panel visitor on `host`.
    #[must_use]
    pub fn for_host(config: &StokeConfig, host: &str, site: &SiteConfig) -> Self {
        Self {
            handle: site.handle.clone(),
            name: site.name.clone(),
            locale: site.locale.clone(),
            url_prefix: site.url_prefix.clone(),
            domain: extract_site_domain(site),
            home_url: SiteRouter::home_url(config, host, site),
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
    let host = request.host();
    let sites: Vec<SharedSite> = config
        .sites
        .iter()
        .map(|site| SharedSite::for_host(&config, &host, site))
        .collect();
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
            home_url: "/".to_owned(),
            monogram: initials_for_name(&brand.name),
            is_default: true,
        });

    // Build live navigation metadata, pending AI/MCP counts, and daily token usage concurrently
    // via `tokio::join!` so independent DB/disk/Git lookups run in parallel instead of serially.
    let app_config = laravel::config();
    let (nav, exposed_sites, ai_pending_count, ai) = if let Some(user) = auth.user.as_ref() {
        let base_ai = app_config.section::<Ai>();
        let effective_ai =
            build_ai_config_for_workspace(base_ai, &config).unwrap_or_else(|_| base_ai.clone());
        let can_view_ai_inbox = shared_user_allows_any(user, AI_INBOX_VIEW_PERMISSIONS, None);

        let nav_fut = build_shared_nav(&active_site.handle, user);
        let pending_fut = async {
            if can_view_ai_inbox {
                count_visible_ai_pending(user).await
            } else {
                0
            }
        };
        let tokens_fut = read_daily_token_usage_readonly();

        let (nav, pending_count, used_tokens) = tokio::join!(nav_fut, pending_fut, tokens_fut);
        let ai_cfg = SharedAiConfig::from_live_configs(&config, &effective_ai, used_tokens, true);
        (nav, sites, pending_count, ai_cfg)
    } else {
        (
            SharedNav {
                collections: Vec::new(),
                taxonomies: Vec::new(),
                globals: Vec::new(),
                forms_count: 0,
                forms_unread_count: 0,
                navigations_count: 0,
                assets_count: 0,
                git: SharedGitSummary::from_live_git(None),
            },
            vec![active_site.clone()],
            0,
            SharedAiConfig::disabled(),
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

    let reverb_public_url = match laravel::resolve::<ReverbPublicUrl>().await {
        Ok(configured) => configured.0.clone(),
        Err(_) => std::env::var("STOKE_REVERB_PUBLIC_URL")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty()),
    };
    let reverb = SharedReverbConfig::from_broadcasting_with_public_url(
        &app_config.broadcasting,
        &app_config.reverb.path,
        reverb_public_url.as_deref(),
        auth.user.is_some(),
    );

    let (media_presets, media_limits) = if auth.user.is_some() {
        (
            build_shared_media_presets(&config),
            SharedMediaLimits {
                max_width: config.media.max_width,
                max_height: config.media.max_height,
            },
        )
    } else {
        (
            Vec::new(),
            SharedMediaLimits {
                max_width: config.media.max_width,
                max_height: config.media.max_height,
            },
        )
    };

    Ok(props! {
        brand,
        auth,
        nav,
        sites => exposed_sites,
        activeSite => active_site,
        flash,
        aiPendingCount => ai_pending_count,
        reverb,
        ai,
        mediaPresets => media_presets,
        mediaLimits => media_limits,
    })
}

fn shared_user_allows_any(user: &SharedUser, permissions: &[&str], scope: Option<&str>) -> bool {
    user.is_super_admin
        || user.permissions.iter().any(|granted| {
            permissions
                .iter()
                .any(|perm| User::permission_matches(granted, perm, scope))
        })
}

/// Returns `true` when `user` is permitted to view entry content in collection `handle`
/// (mirroring `ai_proposals::user_can_view_collection`: excludes `collections.manage` and
/// `blueprints.manage`).
fn shared_user_can_view_collection_entries(user: &SharedUser, handle: &str) -> bool {
    if user.is_super_admin {
        return true;
    }
    user.permissions.iter().any(|granted| {
        User::permission_matches(granted, "settings.manage", None)
            || User::permission_matches(granted, "entries.view", Some(handle))
            || User::permission_matches(granted, "entries.edit", Some(handle))
            || User::permission_matches(granted, "entries.publish", Some(handle))
            || User::permission_matches(granted, "entries.create", Some(handle))
    })
}

async fn count_visible_ai_pending(user: &SharedUser) -> u64 {
    let has_global_reviews =
        shared_user_allows_any(user, &["reviews.manage", "settings.manage"], None);
    let has_all_entry_collections = shared_user_allows_any(
        user,
        &[
            "settings.manage",
            "entries.view",
            "entries.edit",
            "entries.publish",
            "entries.create",
        ],
        None,
    );
    let can_view_assets = shared_user_allows_any(
        user,
        &[
            "assets.view",
            "assets.upload",
            "assets.edit",
            "assets.manage",
        ],
        None,
    );

    let visible_collections: Vec<String> = if has_all_entry_collections {
        Vec::new()
    } else {
        let mut set: std::collections::HashSet<String> = std::collections::HashSet::new();
        if let Ok(state) = laravel::resolve::<AppState>().await {
            let graph = state.content_store.load();
            for col in graph.collections.keys() {
                if shared_user_can_view_collection_entries(user, col) {
                    set.insert(col.clone());
                }
            }
        }
        for granted in &user.permissions {
            if let Some((_, scope)) = granted.trim().split_once(':') {
                let s = scope.trim();
                if !s.is_empty() && s != "*" && shared_user_can_view_collection_entries(user, s) {
                    set.insert(s.to_owned());
                }
            }
        }
        set.into_iter().collect()
    };

    let pending_reviews_fut = async {
        if has_global_reviews || has_all_entry_collections {
            EditorialReview::query()
                .filter(EditorialReview::status.eq("in_review"))
                .count()
                .await
                .unwrap_or(0)
        } else if visible_collections.is_empty() {
            0
        } else {
            EditorialReview::query()
                .filter(EditorialReview::status.eq("in_review"))
                .filter(EditorialReview::collection.is_in(visible_collections.clone()))
                .count()
                .await
                .unwrap_or(0)
        }
    };

    let pending_alt_fut = async {
        if can_view_assets {
            AiProposal::query()
                .filter(AiProposal::kind.eq("alt_text"))
                .filter(AiProposal::status.eq("pending"))
                .count()
                .await
                .unwrap_or(0)
        } else {
            0
        }
    };

    let pending_seo_fut = async {
        if has_all_entry_collections {
            AiProposal::query()
                .filter(AiProposal::kind.eq("seo_metadata"))
                .filter(AiProposal::status.eq("pending"))
                .count()
                .await
                .unwrap_or(0)
        } else if visible_collections.is_empty() {
            0
        } else {
            AiProposal::query()
                .filter(AiProposal::kind.eq("seo_metadata"))
                .filter(AiProposal::status.eq("pending"))
                .filter(AiProposal::collection.is_in(visible_collections.clone()))
                .count()
                .await
                .unwrap_or(0)
        }
    };

    let (pending_reviews, pending_alt_proposals, pending_seo_proposals) =
        tokio::join!(pending_reviews_fut, pending_alt_fut, pending_seo_fut);

    pending_reviews
        .saturating_add(pending_alt_proposals)
        .saturating_add(pending_seo_proposals)
}

/// Returns `true` when `user` is permitted to see collection `handle` in the Control Panel
/// Studio Rail and Collections Index.
pub(crate) fn shared_user_can_view_collection(user: &SharedUser, handle: &str) -> bool {
    if user.is_super_admin {
        return true;
    }
    user.permissions.iter().any(|granted| {
        User::permission_matches(granted, "collections.manage", None)
            || User::permission_matches(granted, "blueprints.manage", None)
            || User::permission_matches(granted, "settings.manage", None)
            || User::permission_matches(granted, "entries.view", Some(handle))
            || User::permission_matches(granted, "entries.edit", Some(handle))
            || User::permission_matches(granted, "entries.publish", Some(handle))
            || User::permission_matches(granted, "entries.create", Some(handle))
    })
}

async fn build_shared_nav(active_site: &str, user: &SharedUser) -> SharedNav {
    let fallback_git = SharedGitSummary::from_live_git(None);

    let Ok(state) = laravel::resolve::<AppState>().await else {
        return SharedNav {
            collections: Vec::new(),
            taxonomies: Vec::new(),
            globals: Vec::new(),
            forms_count: 0,
            forms_unread_count: 0,
            navigations_count: 0,
            assets_count: 0,
            git: fallback_git,
        };
    };

    let graph = state.content_store.load();

    let visible_forms: Vec<String> = graph
        .forms
        .keys()
        .filter(|handle| shared_user_allows_any(user, FORMS_VIEW_PERMISSIONS, Some(handle)))
        .cloned()
        .collect();
    let forms_count = visible_forms.len();
    let unread_visible_forms: Vec<String> = graph
        .forms
        .keys()
        .filter(|handle| shared_user_allows_any(user, SUBMISSIONS_VIEW_PERMISSIONS, Some(handle)))
        .cloned()
        .collect();

    let can_view_git = shared_user_allows_any(user, GIT_VIEW_PERMISSIONS, None);
    let can_view_assets = shared_user_allows_any(
        user,
        &["assets.view", "assets.edit", "assets.upload", "assets.manage"],
        None,
    );
    let git_fut = async {
        if can_view_git {
            let resolved_transport = crate::services::git_automation::resolve_effective_transport_for_state(
                &state,
                &graph.config.git,
            )
            .await;
            if graph.config.git.enabled
                && resolved_transport == stoke_git::EffectiveGitTransport::GithubApi
            {
                let pending = crate::services::git_automation::count_pending_mutations().await;
                let base_git = SharedGitSummary {
                    enabled: true,
                    is_repo: false,
                    branch: graph.config.git.branch.clone(),
                    ahead: pending,
                    behind: 0,
                    syncing: false,
                    has_conflict: false,
                    sync_status: None,
                    pr_url: None,
                    synced_label: if pending > 0 {
                        format!("{pending} pending")
                    } else {
                        "GitHub API".to_owned()
                    },
                };
                let snap = load_latest_git_sync_snapshot().await;
                base_git.with_sync_snapshot(snap)
            } else {
                let live_git = state.git_summary_cached().await;
                let base_git = SharedGitSummary::from_live_git(Some(&live_git));
                if base_git.is_repo {
                    let snap = load_latest_git_sync_snapshot().await;
                    base_git.with_sync_snapshot(snap)
                } else {
                    base_git
                }
            }
        } else {
            fallback_git
        }
    };
    let forms_unread_fut = async {
        if unread_visible_forms.is_empty() {
            0
        } else {
            FormSubmissionService::unread_count_for_forms(&unread_visible_forms)
                .await
                .unwrap_or(0)
        }
    };
    let assets_count_fut = async {
        if can_view_assets {
            state.assets_count_cached().await
        } else {
            0
        }
    };

    let (git, forms_unread_count, assets_count) =
        tokio::join!(git_fut, forms_unread_fut, assets_count_fut);

    let mut collections: Vec<SharedNavCollection> = graph
        .collections
        .values()
        .filter(|col| shared_user_can_view_collection(user, &col.handle))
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

    let allows = |permission: &str, scope: Option<&str>| {
        user.is_super_admin
            || user
                .permissions
                .iter()
                .any(|granted| User::permission_matches(granted, permission, scope))
    };
    let mut taxonomies: Vec<SharedNavTaxonomy> = graph
        .taxonomies
        .values()
        .filter(|tax| can_view_taxonomy(&graph, Some(&tax.handle), allows))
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
        .filter(|g| {
            g.site == active_site
                && shared_user_allows_any(
                    user,
                    &["globals.view", "globals.edit", "globals.manage"],
                    Some(&g.handle),
                )
        })
        .map(|g| SharedNavGlobal {
            handle: g.handle.clone(),
            title: g.title.clone().unwrap_or_else(|| g.handle.clone()),
        })
        .collect();
    globals.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));

    let navigations_count = graph
        .navigations
        .keys()
        .filter(|(site, handle)| {
            site == active_site
                && shared_user_allows_any(
                    user,
                    &["navigations.view", "navigations.edit", "navigations.manage"],
                    Some(handle),
                )
        })
        .count();

    SharedNav {
        collections,
        taxonomies,
        globals,
        forms_count,
        forms_unread_count,
        navigations_count,
        assets_count,
        git,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laravel::config::broadcasting::Reverb;

    #[test]
    fn reverb_config_is_disabled_for_unauthenticated_guests() {
        let mut broadcasting = Broadcasting::default();
        broadcasting.add_connection(
            "reverb",
            Reverb::new("stoke-app-id", "stoke-public-key", "super-secret-value")
                .endpoint("http://127.0.0.1:8080"),
        );
        broadcasting.default = "reverb".into();

        let cfg = SharedReverbConfig::from_broadcasting(&broadcasting, "", false);
        assert!(!cfg.enabled);
        assert!(cfg.key.is_none());
        assert!(cfg.ws_host.is_none());

        let json = serde_json::to_string(&cfg).expect("serialize");
        assert!(!json.contains("super-secret-value"));
        assert!(!json.contains("stoke-app-id"));
        assert!(!json.contains("stoke-public-key"));
    }

    #[test]
    fn reverb_config_is_disabled_for_discard_and_log_drivers() {
        let mut broadcasting = Broadcasting::default();
        broadcasting.add_connection(
            "reverb",
            Reverb::new("stoke-app-id", "stoke-public-key", "super-secret-value"),
        );

        broadcasting.default = "discard".into();
        assert!(!SharedReverbConfig::from_broadcasting(&broadcasting, "", true).enabled);

        broadcasting.default = "log".into();
        assert!(!SharedReverbConfig::from_broadcasting(&broadcasting, "", true).enabled);
    }

    #[test]
    fn reverb_config_emits_public_fields_and_never_exposes_secret_or_app_id() {
        let mut broadcasting = Broadcasting::default();
        broadcasting.add_connection(
            "reverb",
            Reverb::new("stoke-private-app-id", "stoke-public-key", "reverb-top-secret-999")
                .endpoint("https://ws.fieldnotes.test:9443"),
        );
        broadcasting.default = "reverb".into();

        let cfg = SharedReverbConfig::from_broadcasting(&broadcasting, "/reverb/", true);
        assert!(cfg.enabled);
        assert_eq!(cfg.key.as_deref(), Some("stoke-public-key"));
        assert_eq!(cfg.ws_host.as_deref(), Some("ws.fieldnotes.test"));
        assert_eq!(cfg.ws_port, Some(9443));
        assert_eq!(cfg.wss_port, Some(9443));
        assert_eq!(cfg.ws_path, "/reverb");
        assert!(cfg.force_tls);
        assert_eq!(cfg.auth_endpoint, "/broadcasting/auth");

        let serialized = serde_json::to_string(&cfg).expect("serialize");
        assert!(!serialized.contains("reverb-top-secret-999"));
        assert!(!serialized.contains("stoke-private-app-id"));
        assert!(!serialized.contains("secret"));
        assert!(!serialized.contains("appId"));
    }

    #[test]
    fn reverb_config_handles_ipv6_and_rejects_incomplete_or_credentialed_endpoints() {
        let mut broadcasting = Broadcasting::default();
        broadcasting.add_connection(
            "reverb",
            Reverb::new("app-1", "pub-key", "sec-1").endpoint("http://[::1]:8080"),
        );
        broadcasting.default = "reverb".into();

        let ipv6 = SharedReverbConfig::from_broadcasting(&broadcasting, "", true);
        assert!(ipv6.enabled);
        assert_eq!(ipv6.ws_host.as_deref(), Some("[::1]"));
        assert_eq!(ipv6.ws_port, Some(8080));
        assert!(!ipv6.force_tls);

        broadcasting.add_connection(
            "reverb",
            Reverb::new("app-1", "pub-key", "").endpoint("http://localhost:8080"),
        );
        assert!(!SharedReverbConfig::from_broadcasting(&broadcasting, "", true).enabled);

        broadcasting.add_connection(
            "reverb",
            Reverb::new("app-1", "pub-key", "sec-1").endpoint("http://user:pass@localhost:8080"),
        );
        assert!(!SharedReverbConfig::from_broadcasting(&broadcasting, "", true).enabled);

        // Missing/invalid app_id or non-origin endpoint with path/query fails closed to disabled.
        broadcasting.add_connection(
            "reverb",
            Reverb::new("", "pub-key", "sec-1").endpoint("http://localhost:8080"),
        );
        assert!(!SharedReverbConfig::from_broadcasting(&broadcasting, "", true).enabled);

        broadcasting.add_connection(
            "reverb",
            Reverb::new("app-1", "pub-key", "sec-1").endpoint("http://localhost:8080/extra?a=1"),
        );
        assert!(!SharedReverbConfig::from_broadcasting(&broadcasting, "", true).enabled);
    }

    #[test]
    fn reverb_config_honors_public_url_override_and_fails_closed_on_invalid_override() {
        let mut broadcasting = Broadcasting::default();
        // Internal Docker Compose hostname (`reverb:8080`) over plain HTTP.
        broadcasting.add_connection(
            "reverb",
            Reverb::new("stoke-app", "stoke-pub-key", "stoke-secret")
                .endpoint("http://reverb:8080"),
        );
        broadcasting.default = "reverb".into();

        // Docker Compose local browser override (`ws://localhost:8080`).
        let docker_ws = SharedReverbConfig::from_broadcasting_with_public_url(
            &broadcasting,
            "",
            Some("ws://localhost:8080"),
            true,
        );
        assert!(docker_ws.enabled);
        assert_eq!(docker_ws.ws_host.as_deref(), Some("localhost"));
        assert_eq!(docker_ws.ws_port, Some(8080));
        assert_eq!(docker_ws.wss_port, Some(8080));
        assert!(!docker_ws.force_tls);

        // Reverse-proxied TLS override (`wss://cms.example.com` or `https://cms.example.com`).
        for raw in ["wss://cms.example.com", "https://cms.example.com/"] {
            let tls = SharedReverbConfig::from_broadcasting_with_public_url(
                &broadcasting,
                "/ws",
                Some(raw),
                true,
            );
            assert!(tls.enabled, "expected {raw} to succeed");
            assert_eq!(tls.ws_host.as_deref(), Some("cms.example.com"));
            assert_eq!(tls.ws_port, Some(443));
            assert_eq!(tls.wss_port, Some(443));
            assert_eq!(tls.ws_path, "/ws");
            assert!(tls.force_tls);
        }

        // Custom TLS port + IPv6 override.
        let ipv6 = SharedReverbConfig::from_broadcasting_with_public_url(
            &broadcasting,
            "",
            Some("wss://[::1]:8443"),
            true,
        );
        assert!(ipv6.enabled);
        assert_eq!(ipv6.ws_host.as_deref(), Some("[::1]"));
        assert_eq!(ipv6.ws_port, Some(8443));
        assert!(ipv6.force_tls);

        // Empty/whitespace public URL falls back cleanly to internal endpoint.
        let empty_override = SharedReverbConfig::from_broadcasting_with_public_url(
            &broadcasting,
            "",
            Some("   "),
            true,
        );
        assert!(empty_override.enabled);
        assert_eq!(empty_override.ws_host.as_deref(), Some("reverb"));
        assert_eq!(empty_override.ws_port, Some(8080));

        // Non-empty malformed/unsafe public URLs MUST fail closed instead of falling back.
        for bad in [
            "javascript:alert(1)",
            "ftp://cms.example.com",
            "wss://user:pass@cms.example.com",
            "wss://cms.example.com/app",
            "wss://cms.example.com?x=1",
            "wss://cms.example.com#frag",
            "wss://cms.example.com; script-src *",
            "not-a-url",
        ] {
            let res = SharedReverbConfig::from_broadcasting_with_public_url(
                &broadcasting,
                "",
                Some(bad),
                true,
            );
            assert!(!res.enabled, "malformed public_url {bad:?} must fail closed");
        }

        // Unauthenticated guests and non-reverb drivers remain disabled even with valid public_url.
        assert!(
            !SharedReverbConfig::from_broadcasting_with_public_url(
                &broadcasting,
                "",
                Some("wss://cms.example.com"),
                false,
            )
            .enabled
        );
        broadcasting.default = "discard".into();
        assert!(
            !SharedReverbConfig::from_broadcasting_with_public_url(
                &broadcasting,
                "",
                Some("wss://cms.example.com"),
                true,
            )
            .enabled
        );
    }

    #[test]
    fn shared_ai_config_fails_closed_for_guests_and_never_exposes_secrets() {
        use laravel::config::{Config, Env};
        use stoke_core::config::AiModelTier;

        let env = Env::from_iter([("OPENAI_API_KEY", "sk-live-secret-never-leak-to-cp")]);
        let mut stoke_cfg = StokeConfig::default();
        stoke_cfg.ai.enabled = true;
        stoke_cfg.ai.draft_only_policy = true;
        stoke_cfg.ai.model_tier = AiModelTier::Smartest;
        stoke_cfg.ai.provider = Some("openai".to_owned());
        stoke_cfg.ai.daily_token_budget = Some(500_000);
        stoke_cfg.ai.embeddings.enabled = true;
        stoke_cfg.ai.media.image_generation_enabled = true;

        let mut cfg = Config::default();
        crate::compat::ai::configure_laravel_ai_from_stoke(&mut cfg, &env, &stoke_cfg)
            .expect("configure ai");
        let report = AiStatusReport::from_configs(
            &stoke_cfg,
            cfg.section::<Ai>(),
            "2026-12-25".to_owned(),
            142_800,
            Some(3),
            true,
        );

        let guest = SharedAiConfig::from_status_report(&report, false);
        assert!(!guest.enabled);
        assert!(!guest.capabilities.text);
        assert!(!guest.semantic_search_enabled);
        assert_eq!(guest.daily_token_usage, 0);
        assert_eq!(guest.daily_token_budget, None);

        let authed = SharedAiConfig::from_status_report(&report, true);
        assert!(authed.enabled);
        assert!(authed.draft_only_policy);
        assert_eq!(authed.model_tier, "smartest");
        assert!(authed.capabilities.text);
        assert!(authed.capabilities.embeddings);
        assert!(authed.capabilities.images);
        assert!(authed.capabilities.alt_text);
        assert!(!authed.capabilities.audio);
        assert!(authed.semantic_search_enabled);
        assert_eq!(authed.daily_token_usage, 142_800);
        assert_eq!(authed.daily_token_budget, Some(500_000));

        let serialized = serde_json::to_string(&authed).expect("serialize");
        assert!(!serialized.contains("sk-live-secret-never-leak-to-cp"));
        assert!(!serialized.contains("apiKey"));
        assert!(!serialized.contains("api_key"));
    }

    #[test]
    fn shared_git_summary_never_claims_synced_or_branch_without_repo() {
        let missing = SharedGitSummary::from_live_git(None);
        assert!(!missing.is_repo);
        assert!(!missing.enabled);
        assert!(missing.branch.is_empty());
        assert_eq!(missing.ahead, 0);
        assert_eq!(missing.synced_label, "local files");

        let non_repo = stoke_git::GitSummary::not_a_repo("main");
        let projected_non_repo = SharedGitSummary::from_live_git(Some(&non_repo));
        assert!(!projected_non_repo.is_repo);
        assert!(!projected_non_repo.enabled);
        assert!(projected_non_repo.branch.is_empty());
        assert_eq!(projected_non_repo.ahead, 0);
        assert_eq!(projected_non_repo.synced_label, "local files");

        let repo = stoke_git::GitSummary {
            is_repo: true,
            branch: "main".to_owned(),
            detached: false,
            unborn: false,
            ahead: 2,
            behind: 0,
            has_upstream: true,
            changed_count: 0,
            last_commit_at: None,
            last_commit_author: None,
            synced_label: "2 ahead".to_owned(),
        };
        let projected_repo = SharedGitSummary::from_live_git(Some(&repo));
        assert!(projected_repo.is_repo);
        assert!(projected_repo.enabled);
        assert_eq!(projected_repo.branch, "main");
        assert_eq!(projected_repo.ahead, 2);
        assert_eq!(projected_repo.synced_label, "2 ahead");

        // Sync snapshot updates syncing/conflict/PR state for real repos only.
        let syncing = projected_repo.clone().with_sync_snapshot(LatestGitSyncSnapshot {
            status: Some("running".to_owned()),
            syncing: true,
            has_conflict: false,
            pr_url: None,
        });
        assert!(syncing.syncing);
        assert!(!syncing.has_conflict);
        assert_eq!(syncing.synced_label, "syncing…");

        let conflicted = projected_repo.clone().with_sync_snapshot(LatestGitSyncSnapshot {
            status: Some("conflict".to_owned()),
            syncing: false,
            has_conflict: true,
            pr_url: None,
        });
        assert!(!conflicted.syncing);
        assert!(conflicted.has_conflict);
        assert_eq!(conflicted.synced_label, "conflict");

        let non_repo_with_snap = projected_non_repo.with_sync_snapshot(LatestGitSyncSnapshot {
            status: Some("conflict".to_owned()),
            syncing: true,
            has_conflict: true,
            pr_url: Some("https://github.com/acme/site/pull/1".to_owned()),
        });
        assert!(!non_repo_with_snap.syncing);
        assert!(!non_repo_with_snap.has_conflict);
        assert!(non_repo_with_snap.pr_url.is_none());
        assert_eq!(non_repo_with_snap.synced_label, "local files");
    }
}
