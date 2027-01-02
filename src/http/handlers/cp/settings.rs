//! Control Panel Brand Settings, Project Validation & FTS5 Reindex Handlers (`T4.11`).
//!
//! Endpoints (all RBAC-protected by `settings.manage`):
//! - `GET  /cp/settings` — Brand configuration, multi-site overview, image presets, users/roles,
//!   and maintenance summary (Inertia `Settings/Index` + JSON, `frame:sct0gptdt2`)
//! - `PUT  /cp/settings` — Validates & atomically writes `config/stoke.yaml` (`brand.name`,
//!   `brand.accent_hex`, `sites`), keeping `brand.cp_prefix` strictly read-only, then immediately
//!   calls `ContentStore::reload_full()`
//! - `POST /cp/settings/validate` — Runs `ProjectValidator::validate_all` on demand
//! - `POST /cp/settings/reindex` — Rebuilds the SQLite FTS5 search index on demand

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::axum::body::Body;
use laravel::axum::extract::FromRequest;
use laravel::axum::response::Response as AxumResponse;
use laravel::cache;
use laravel::config::ai::{Ai, ProviderConfig};
use laravel::container::Inject;
use laravel::db::{self, Driver};
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::{Inertia, props};
use laravel::time::ToSpan;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use stoke_core::config::{
    AiModelTier, ConfigError, GitAuthMethod, GitConflictStrategy, GitPushMode, GitTransport,
    SiteConfig, StokeConfig,
};
use stoke_core::search::{SearchError, SearchIndex, SemanticSearchIndex};
use stoke_core::store::StoreError;
use stoke_git::{EffectiveGitTransport, GitSummary};
use stoke_templates::{FilesystemAssetChecker, ProjectValidator};

use crate::ai::ensure_daily_budget_available;
use crate::compat::ai::{
    AiCapability, build_ai_config_for_workspace, build_ai_status_report, ensure_ai_capability,
    resolve_live_ai_config,
};
use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::compat::workflow::jiff_to_chrono;
use crate::http::errors::cp_json_error;
use crate::http::handlers::cp::ai_shared::enforce_ai_rate_limit;
use crate::http::handlers::cp::entries::{
    color_presets_from_config, format_relative_time, json_no_store, read_json_payload,
    record_cp_audit, wants_json_api,
};
use crate::http::handlers::cp::git::{project_push_config, project_summary};
use crate::http::handlers::cp::shared::{extract_site_domain, initials_for_name};
use crate::http::precognition::{
    error_to_axum_response, precognitive_rejection_for_errors, response_to_axum,
};
use crate::models::{AuditLog, EntryEmbedding, McpToken, Role, User};
use crate::services::git_automation::{GitAutomationService, check_git_worker_health};
use crate::services::semantic_search::LaravelSemanticSearch;
use crate::state::AppState;

// ============================================================================
// Wire DTOs
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsBrandDto {
    pub name: String,
    pub accent_hex: String,
    pub cp_prefix: String,
    pub accent_presets: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSiteDto {
    pub handle: String,
    pub name: String,
    pub locale: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub og_locale: Option<String>,
    pub url_prefix: String,
    pub url: Option<String>,
    pub domain: String,
    pub is_default: bool,
    pub fallback_site: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPresetDto {
    pub name: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fit: String,
    pub quality: u8,
    pub format: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsUserRowDto {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub initials: String,
    pub is_super_admin: bool,
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsRoleRowDto {
    pub id: i64,
    pub handle: String,
    pub title: String,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationDiagnosticDto {
    pub severity: String,
    pub category: String,
    pub file: String,
    pub field_path: Option<String>,
    pub rule: String,
    pub message: String,
    pub fix_hint: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSiteInput {
    handle: String,
    #[serde(default, alias = "original_handle")]
    original_handle: Option<String>,
    name: String,
    locale: String,
    #[serde(
        default,
        alias = "og_locale",
        deserialize_with = "deserialize_nullable_string"
    )]
    og_locale: Option<Option<String>>,
    url_prefix: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    is_default: bool,
    #[serde(default)]
    fallback_site: Option<String>,
}

#[derive(Debug, Clone)]
struct IncomingSiteUpdate {
    handle: String,
    original_handle: Option<String>,
    name: String,
    locale: String,
    /// `None` means the client omitted `ogLocale` (preserve existing); `Some(v)` sets or clears it.
    og_locale: Option<Option<String>>,
    url_prefix: String,
    /// `None` means the client omitted `url` (untouched); `Some(s)` is the trimmed submitted URL.
    url: Option<String>,
    is_default: bool,
    fallback_site: Option<String>,
}

/// Matches incoming site rows to existing effective/raw site indices by explicit `original_handle`,
/// then by `handle`, and finally by position for same-length in-place handle renames.
fn match_incoming_sites_to_existing(
    incoming: &[IncomingSiteUpdate],
    effective_sites: &[SiteConfig],
) -> Vec<Option<usize>> {
    let mut matched: Vec<Option<usize>> = vec![None; incoming.len()];
    let mut used: HashSet<usize> = HashSet::with_capacity(effective_sites.len());

    // Pass 1: explicit `originalHandle` match (preserves identity across renames + add/remove/reorder).
    for (idx, inc) in incoming.iter().enumerate() {
        if let Some(ref orig) = inc.original_handle
            && let Some(e_idx) = effective_sites
                .iter()
                .enumerate()
                .position(|(i, s)| !used.contains(&i) && s.handle.eq_ignore_ascii_case(orig))
        {
            matched[idx] = Some(e_idx);
            used.insert(e_idx);
        }
    }

    // Pass 2: exact `handle` match (covers unchanged handles, reordering, adding, and removing).
    for (idx, inc) in incoming.iter().enumerate() {
        if matched[idx].is_some() {
            continue;
        }
        if let Some(e_idx) = effective_sites
            .iter()
            .enumerate()
            .position(|(i, s)| !used.contains(&i) && s.handle.eq_ignore_ascii_case(&inc.handle))
        {
            matched[idx] = Some(e_idx);
            used.insert(e_idx);
        }
    }

    // Pass 3: positional fallback for same-length in-place handle renames without `originalHandle`.
    if incoming.len() == effective_sites.len() {
        for (idx, slot) in matched.iter_mut().enumerate() {
            if slot.is_none() && !used.contains(&idx) {
                *slot = Some(idx);
                used.insert(idx);
            }
        }
    }

    matched
}

/// Merges incoming site updates over the raw (unexpanded) on-disk `sites`, preserving any literal
/// `${...}` placeholders on fields the caller did not change relative to `effective_sites`.
fn merge_sites_preserving_raw(
    incoming: &[IncomingSiteUpdate],
    effective_sites: &[SiteConfig],
    raw_sites: &[SiteConfig],
) -> Vec<SiteConfig> {
    let matches = match_incoming_sites_to_existing(incoming, effective_sites);
    incoming
        .iter()
        .zip(matches)
        .map(|(inc, matched_idx)| {
            if let Some(e_idx) = matched_idx
                && let Some(eff) = effective_sites.get(e_idx)
                && let Some(raw) = raw_sites.get(e_idx)
            {
                let url = match inc.url.as_deref() {
                    None => raw.url.clone(),
                    Some(submitted) if submitted == eff.url.trim() => raw.url.clone(),
                    Some(submitted) => submitted.to_owned(),
                };
                SiteConfig {
                    handle: if inc.handle == eff.handle {
                        raw.handle.clone()
                    } else {
                        inc.handle.clone()
                    },
                    name: if inc.name == eff.name {
                        raw.name.clone()
                    } else {
                        inc.name.clone()
                    },
                    locale: if inc.locale == eff.locale {
                        raw.locale.clone()
                    } else {
                        inc.locale.clone()
                    },
                    og_locale: match &inc.og_locale {
                        None => raw.og_locale.clone(),
                        Some(submitted) if submitted == &eff.og_locale => raw.og_locale.clone(),
                        Some(submitted) => submitted.clone(),
                    },
                    url_prefix: if inc.url_prefix == eff.url_prefix {
                        raw.url_prefix.clone()
                    } else {
                        inc.url_prefix.clone()
                    },
                    url,
                    default: inc.is_default,
                    fallback_site: if inc.fallback_site == eff.fallback_site {
                        raw.fallback_site.clone()
                    } else {
                        inc.fallback_site.clone()
                    },
                }
            } else {
                SiteConfig {
                    handle: inc.handle.clone(),
                    name: inc.name.clone(),
                    locale: inc.locale.clone(),
                    og_locale: inc.og_locale.clone().flatten(),
                    url_prefix: inc.url_prefix.clone(),
                    url: inc.url.clone().unwrap_or_default(),
                    default: inc.is_default,
                    fallback_site: inc.fallback_site.clone(),
                }
            }
        })
        .collect()
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UpdateSettingsPayload {
    #[serde(default, alias = "brand_name")]
    brand_name: Option<String>,
    #[serde(default, alias = "accent_hex")]
    accent_hex: Option<String>,
    #[serde(default)]
    sites: Option<Vec<UpdateSiteInput>>,
}

/// Precognition-aware validated payload for `PUT /cp/settings`.
pub struct ValidatedSettingsUpdate {
    brand_name: Option<String>,
    accent_hex: Option<String>,
    sites: Option<Vec<IncomingSiteUpdate>>,
    effective_baseline: Arc<StokeConfig>,
    original_cp_prefix: String,
    request: Request,
}

impl<S: Send + Sync> FromRequest<S> for ValidatedSettingsUpdate {
    type Rejection = AxumResponse;

    async fn from_request(
        http_req: laravel::axum::http::Request<Body>,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let mut request = Request::from_request(http_req, state)
            .await
            .map_err(error_to_axum_response)?;
        let app_state = laravel::resolve::<AppState>()
            .await
            .map_err(error_to_axum_response)?;

        let payload: UpdateSettingsPayload = read_json_payload(&mut request)
            .await
            .map_err(error_to_axum_response)?;
        let effective = app_state.content_store.config();
        let mut updated = (*effective).clone();
        let original_cp_prefix = updated.brand.cp_prefix.clone();
        let mut errors = Vec::new();

        let mut brand_name_patch: Option<String> = None;
        let mut accent_hex_patch: Option<String> = None;
        let mut sites_patch: Option<Vec<IncomingSiteUpdate>> = None;

        if let Some(name) = payload.brand_name {
            let trimmed = name.trim();
            if trimmed.is_empty()
                || trimmed.chars().count() > 120
                || trimmed.chars().any(char::is_control)
            {
                errors.push(FieldError::new(
                    "brandName",
                    "Brand name must be 1–120 printable characters.",
                ));
            } else if trimmed != effective.brand.name {
                updated.brand.name = trimmed.to_owned();
                brand_name_patch = Some(trimmed.to_owned());
            }
        }

        if let Some(hex) = payload.accent_hex {
            let trimmed = hex.trim().to_owned();
            if !trimmed.eq_ignore_ascii_case(&effective.brand.accent_hex) {
                updated.brand.accent_hex = trimmed.clone();
                accent_hex_patch = Some(trimmed);
            }
        }

        if let Some(incoming_sites) = payload.sites {
            if incoming_sites.is_empty() || incoming_sites.len() > 50 {
                errors.push(FieldError::new(
                    "sites",
                    "Between 1 and 50 sites must be configured.",
                ));
            } else {
                let normalized: Vec<IncomingSiteUpdate> = incoming_sites
                    .into_iter()
                    .map(|s| IncomingSiteUpdate {
                        handle: s.handle.trim().to_ascii_lowercase(),
                        original_handle: s
                            .original_handle
                            .as_deref()
                            .map(str::trim)
                            .filter(|v| !v.is_empty())
                            .map(str::to_ascii_lowercase),
                        name: s.name.trim().to_owned(),
                        locale: s.locale.trim().to_owned(),
                        og_locale: s.og_locale.map(|opt| {
                            opt.as_deref()
                                .map(str::trim)
                                .filter(|v| !v.is_empty())
                                .map(str::to_owned)
                        }),
                        url_prefix: s.url_prefix.trim().to_owned(),
                        url: s.url.as_deref().map(str::trim).map(str::to_owned),
                        is_default: s.is_default,
                        fallback_site: s
                            .fallback_site
                            .as_deref()
                            .map(str::trim)
                            .filter(|v| !v.is_empty())
                            .map(str::to_owned),
                    })
                    .collect();

                let matches = match_incoming_sites_to_existing(&normalized, &effective.sites);
                let effective_next_sites: Vec<SiteConfig> = normalized
                    .iter()
                    .zip(matches)
                    .map(|(inc, matched_idx)| {
                        let resolved_url = inc.url.clone().unwrap_or_else(|| {
                            matched_idx
                                .and_then(|i| effective.sites.get(i))
                                .map(|s| s.url.clone())
                                .unwrap_or_default()
                        });
                        let resolved_og_locale = match &inc.og_locale {
                            Some(v) => v.clone(),
                            None => matched_idx
                                .and_then(|i| effective.sites.get(i))
                                .and_then(|s| s.og_locale.clone()),
                        };
                        SiteConfig {
                            handle: inc.handle.clone(),
                            name: inc.name.clone(),
                            locale: inc.locale.clone(),
                            og_locale: resolved_og_locale,
                            url_prefix: inc.url_prefix.clone(),
                            url: resolved_url,
                            default: inc.is_default,
                            fallback_site: inc.fallback_site.clone(),
                        }
                    })
                    .collect();

                if effective_next_sites != effective.sites {
                    updated.sites = effective_next_sites;
                    sites_patch = Some(normalized);
                }
            }
        }

        // Security & routing invariant: `brand.cp_prefix` is boot-time only and cannot be altered via CP UI.
        updated.brand.cp_prefix = original_cp_prefix.clone();

        for err in updated.validate_all() {
            let mapped = map_config_error(&err);
            if !errors.iter().any(|e| e.field_path == mapped.field_path) {
                errors.push(mapped);
            }
        }

        if request.is_precognitive() {
            if let Some(rejection) = precognitive_rejection_for_errors(&request, errors) {
                return Err(rejection);
            }
            return Ok(Self {
                brand_name: brand_name_patch,
                accent_hex: accent_hex_patch,
                sites: sites_patch,
                effective_baseline: effective,
                original_cp_prefix,
                request,
            });
        }

        if !errors.is_empty() {
            let resp = handle_settings_validation_error(&request, errors)
                .map_err(error_to_axum_response)?;
            return Err(response_to_axum(resp));
        }

        Ok(Self {
            brand_name: brand_name_patch,
            accent_hex: accent_hex_patch,
            sites: sites_patch,
            effective_baseline: effective,
            original_cp_prefix,
            request,
        })
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", (bytes + 512) / 1024)
    } else {
        #[allow(clippy::cast_precision_loss)]
        let mb = bytes as f64 / (1024.0 * 1024.0);
        format!("{mb:.1} MB")
    }
}

fn map_config_error(err: &ConfigError) -> FieldError {
    match err {
        ConfigError::InvalidHexColor { field, .. } => {
            let key = if *field == "brand.accent_hex" {
                "accentHex"
            } else {
                *field
            };
            FieldError::new(key, err.to_string())
        }
        ConfigError::InvalidField { field, message } => {
            let key = match *field {
                "brand.name" => "brandName",
                "brand.accent_hex" => "accentHex",
                "git.transport" => "transport",
                "git.repository" => "repository",
                "git.branch" => "branch",
                "git.remote" => "remote",
                "git.auth.method" => "authMethod",
                "git.commit_template" => "commitTemplate",
                "git.batch_commit_template" => "batchCommitTemplate",
                "git.queue.dispatch_delay_seconds" => "dispatchDelaySeconds",
                "git.pr_branch" => "prBranch",
                "git.pr_branch_prefix" => "prBranchPrefix",
                "git.auth.github_app_id" => "githubAppId",
                "git.auth.github_installation_id" => "githubInstallationId",
                "git.auth.github_api_base_url" => "githubApiBaseUrl",
                "git.auth.username" => "username",
                "git.auth.bot_name" => "botName",
                "git.auth.bot_email" => "botEmail",
                "git.auth.ssh_known_hosts_path" => "sshKnownHostsPath",
                f if f.starts_with("sites") => "sites",
                other => other,
            };
            FieldError::new(key, message.clone())
        }
        ConfigError::InvalidPathPrefix { field, .. } if field.starts_with("sites") => {
            FieldError::new("sites", err.to_string())
        }
        ConfigError::NoSitesConfigured
        | ConfigError::DuplicateSiteHandle { .. }
        | ConfigError::InvalidDefaultSiteCount { .. }
        | ConfigError::InvalidFallbackSite { .. } => FieldError::new("sites", err.to_string()),
        ConfigError::Io { .. } => {
            FieldError::new("settings", "Unable to access site configuration file.")
        }
        _ => FieldError::new("settings", err.to_string()),
    }
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// `GET /cp/settings` — Brand settings, Sites, Image Presets, Users & Roles, Maintenance (`frame:sct0gptdt2`).
pub async fn index(
    Authenticated(_user): Authenticated<User>,
    state: Inject<AppState>,
    automation: Inject<GitAutomationService>,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let brand = SettingsBrandDto {
        name: config.brand.name.clone(),
        accent_hex: config.brand.accent_hex.clone(),
        cp_prefix: config.brand.cp_prefix.clone(),
        accent_presets: color_presets_from_config(&state),
    };

    let sites: Vec<SettingsSiteDto> = config
        .sites
        .iter()
        .map(|s| SettingsSiteDto {
            handle: s.handle.clone(),
            name: s.name.clone(),
            locale: s.locale.clone(),
            og_locale: s.og_locale.clone(),
            url_prefix: s.url_prefix.clone(),
            url: (!s.url.trim().is_empty()).then(|| s.url.clone()),
            domain: extract_site_domain(s),
            is_default: s.default,
            fallback_site: s.fallback_site.clone(),
        })
        .collect();

    let mut presets: Vec<SettingsPresetDto> = config
        .media
        .presets
        .iter()
        .map(|(name, p)| SettingsPresetDto {
            name: name.clone(),
            width: p.width,
            height: p.height,
            fit: format!("{:?}", p.fit).to_ascii_lowercase(),
            quality: p.quality,
            format: p.format.clone().unwrap_or_else(|| "webp".to_owned()),
        })
        .collect();
    presets.sort_by(|a, b| a.name.cmp(&b.name));

    let media = json!({
        "maxUploadBytes": config.media.max_upload_bytes,
        "maxUploadLabel": format_bytes(config.media.max_upload_bytes),
        "maxWidth": config.media.max_width,
        "maxHeight": config.media.max_height,
        "allowedMimeTypes": config.media.allowed_mime_types,
        "presets": presets,
    });

    let secret_presence = automation.resolve_secrets(&state.root_dir).presence();
    let resolved_transport =
        crate::services::git_automation::resolve_effective_transport_for_state(&state, &config.git)
            .await;
    let git = project_push_config(&config.git, resolved_transport, secret_presence);
    let git_settings_url = format!("{cp_prefix}/settings/git");

    let now_ts = laravel::now().timestamp();
    let active_token_count: u64 = McpToken::query()
        .filter(McpToken::revoked_at.is_null())
        .filter(McpToken::expires_at.is_null() | McpToken::expires_at.gt(now_ts))
        .count()
        .await
        .unwrap_or(0);

    let mcp = json!({
        "enabled": config.mcp.enabled,
        "httpPath": config.mcp.http_path,
        "draftOnlyPolicy": config.mcp.draft_only_policy,
        "rateLimitPerMinute": config.mcp.rate_limit_rpm,
        "activeTokenCount": active_token_count,
    });

    // Operational Users & Roles summary with eager-loaded roles (zero N+1 queries; gracefully
    // empty if DB unavailable in minimal tests).
    let raw_users = User::query()
        .with(User::roles)
        .order_by(User::id.asc())
        .get()
        .await
        .unwrap_or_default();
    let mut users = Vec::with_capacity(raw_users.len());
    for u in raw_users {
        let role_titles: Vec<String> = u
            .roles
            .try_loaded()
            .map(|loaded| loaded.iter().map(|r| r.title.clone()).collect())
            .unwrap_or_default();
        users.push(SettingsUserRowDto {
            id: u.id,
            initials: initials_for_name(&u.name),
            name: u.name,
            email: u.email,
            is_super_admin: u.is_super_admin,
            roles: role_titles,
        });
    }

    let raw_roles = Role::query().get().await.unwrap_or_default();
    let roles: Vec<SettingsRoleRowDto> = raw_roles
        .into_iter()
        .map(|r| SettingsRoleRowDto {
            id: r.id,
            handle: r.handle.clone(),
            title: r.title.clone(),
            permissions: r.permissions_iter().map(str::to_owned).collect(),
        })
        .collect();

    let assets_count = state.assets_count_cached().await;

    let maintenance = json!({
        "entriesCount": graph.entries_by_id.len(),
        "termsCount": graph.terms_by_id.len(),
        "blueprintsCount": graph.blueprints.len() + graph.fieldsets.len() + graph.blocks.len(),
        "globalsCount": graph.globals.len(),
        "assetsCount": assets_count,
        "configPath": "config/stoke.yaml",
        "validateUrl": format!("{cp_prefix}/settings/validate"),
        "reindexUrl": format!("{cp_prefix}/settings/reindex"),
    });

    let save_url = format!("{cp_prefix}/settings");

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "brand": brand,
                "sites": sites,
                "media": media,
                "git": git,
                "gitSettingsUrl": git_settings_url,
                "mcp": mcp,
                "users": users,
                "roles": roles,
                "maintenance": maintenance,
                "saveUrl": save_url,
            }),
        ));
    }

    Ok(render_cp(
        "Settings/Index",
        props! {
            brand,
            sites,
            media,
            git,
            gitSettingsUrl => git_settings_url,
            mcp,
            users,
            roles,
            maintenance,
            saveUrl => save_url,
        },
    )
    .into_response())
}

/// `PUT /cp/settings` — Atomically update `config/stoke.yaml` (keeping `cp_prefix` read-only)
/// and immediately reload `ContentStore`.
pub async fn update(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    validated: ValidatedSettingsUpdate,
) -> laravel::Result<Response> {
    let ValidatedSettingsUpdate {
        brand_name,
        accent_hex,
        sites,
        effective_baseline,
        original_cp_prefix,
        request,
    } = validated;

    let requested_brand_name = brand_name.clone();
    let requested_accent_hex = accent_hex.clone();

    let (updated, digest, _generation) = match state
        .content_store
        .update_config(|cfg| {
            if let Some(name) = brand_name {
                cfg.brand.name = name;
            }
            if let Some(hex) = accent_hex {
                cfg.brand.accent_hex = hex;
            }
            if let Some(incoming_sites) = sites {
                cfg.sites = merge_sites_preserving_raw(
                    &incoming_sites,
                    &effective_baseline.sites,
                    &cfg.sites,
                );
            }
            Ok(())
        })
        .await
    {
        Ok(res) => res,
        Err(StoreError::Config(err)) => {
            return handle_settings_validation_error(&request, vec![map_config_error(&err)]);
        }
        Err(err) => {
            return Err(
                io::Error::other(format!("Failed to update config/stoke.yaml: {err}")).into(),
            );
        }
    };

    let mut env_overrides: Vec<&'static str> = Vec::new();
    if let Some(ref req_name) = requested_brand_name
        && updated.brand.name != *req_name
    {
        env_overrides.push("STOKE_BRAND_NAME");
    }
    if let Some(ref req_hex) = requested_accent_hex
        && !updated.brand.accent_hex.eq_ignore_ascii_case(req_hex)
    {
        env_overrides.push("STOKE_BRAND_ACCENT_HEX");
    }

    record_cp_audit(
        &user,
        "cp.settings.update",
        Some("config/stoke.yaml".to_owned()),
        Some(format!(
            "Updated brand settings ('{}', {})",
            updated.brand.name, updated.brand.accent_hex
        )),
        None,
        Some(digest),
    )
    .await;

    state
        .auto_commit_if_enabled(
            &["config/stoke.yaml".to_owned()],
            "config",
            "update",
            "settings",
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    let cp_prefix = original_cp_prefix.trim_end_matches('/');
    let message = if env_overrides.is_empty() {
        "Settings saved and reloaded.".to_owned()
    } else {
        format!(
            "Saved to config/stoke.yaml, but environment override(s) remain active: {}.",
            env_overrides.join(", ")
        )
    };
    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "brand": {
                    "name": updated.brand.name,
                    "accentHex": updated.brand.accent_hex,
                    "cpPrefix": updated.brand.cp_prefix,
                },
                "envOverrides": env_overrides,
                "message": message,
            }),
        ));
    }

    inertia.flash("success", &message);
    Ok(Redirect::to(format!("{cp_prefix}/settings")).into_response())
}

/// In-memory [`stoke_templates::AssetChecker`] built from a prefetched remote disk listing
/// (e.g. S3) so `ProjectValidator::validate_all` never falls back to checking an empty local
/// `storage/app/public/assets` directory on remote object-store deployments.
struct PrefetchedAssetChecker {
    existing_paths: std::collections::HashSet<String>,
}

impl stoke_templates::AssetChecker for PrefetchedAssetChecker {
    fn asset_exists(&self, rel_path: &str) -> bool {
        let trimmed = rel_path.trim();
        if trimmed.starts_with("//") {
            return false;
        }
        let clean = trimmed.strip_prefix('/').unwrap_or(trimmed);
        stoke_media::normalize_asset_rel_path(clean)
            .ok()
            .is_some_and(|normalized| self.existing_paths.contains(&normalized))
    }
}

/// `POST /cp/settings/validate` — Runs `ProjectValidator::validate_all` on demand.
pub async fn validate_project(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
) -> laravel::Result<Response> {
    let started = Instant::now();
    let store = Arc::clone(&state.content_store);
    let templates = Arc::clone(&state.templates);
    let local_asset_root = state.media_service.disk().local_path("");

    let prefetched_remote_paths: Option<std::collections::HashSet<String>> = if local_asset_root.is_some()
    {
        None
    } else {
        let keys = state
            .media_service
            .disk()
            .list_files("", true)
            .await
            .map_err(|err| io::Error::other(format!("Failed to list remote media assets: {err}")))?;
        let existing_paths = keys
            .into_iter()
            .filter(|k| !k.is_empty() && !k.ends_with('/') && !stoke_media::is_sidecar_path(k))
            .filter_map(|k| {
                let clean = k.trim().trim_start_matches('/');
                stoke_media::normalize_asset_rel_path(clean).ok()
            })
            .collect();
        Some(existing_paths)
    };

    let report = tokio::task::spawn_blocking(move || {
        if let Some(asset_root) = local_asset_root {
            let checker = FilesystemAssetChecker::new(asset_root);
            ProjectValidator::validate_all(&store, &templates, Some(&checker))
        } else {
            let checker = PrefetchedAssetChecker {
                existing_paths: prefetched_remote_paths.unwrap_or_default(),
            };
            ProjectValidator::validate_all(&store, &templates, Some(&checker))
        }
    })
    .await
    .map_err(|err| io::Error::other(format!("Project validation task failed: {err}")))?;

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
    let diagnostics: Vec<ValidationDiagnosticDto> = report
        .diagnostics
        .into_iter()
        .map(|d| ValidationDiagnosticDto {
            severity: format!("{:?}", d.severity).to_ascii_lowercase(),
            category: format!("{:?}", d.category).to_ascii_lowercase(),
            file: d.file,
            field_path: d.field_path,
            rule: d.rule,
            message: d.message,
            fix_hint: d.fix_hint,
        })
        .collect();

    record_cp_audit(
        &user,
        "cp.settings.validate",
        None,
        Some(format!(
            "Project validation: {} error(s), {} warning(s)",
            report.error_count, report.warning_count
        )),
        None,
        None,
    )
    .await;

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "valid": report.valid,
            "errorCount": report.error_count,
            "warningCount": report.warning_count,
            "durationMs": duration_ms,
            "checkedAt": Utc::now().to_rfc3339(),
            "diagnostics": diagnostics,
        }),
    ))
}

/// Secret-free read-only capability provider row rendered in `Settings/Ai` (`frame:11lvduaw8u`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsAiProviderRowDto {
    pub capability: String,
    pub label: String,
    pub provider_chain: String,
    pub configured: bool,
    pub policy_enabled: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UpdateAiSettingsPayload {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default, alias = "draft_only_policy")]
    draft_only_policy: Option<bool>,
    #[serde(default, alias = "model_tier")]
    model_tier: Option<String>,
    #[serde(default, alias = "embeddings_enabled")]
    embeddings_enabled: Option<bool>,
}

/// Precognition-aware validated payload for `PUT /cp/settings/ai` (strictly non-secret policy
/// fields only — never accepts API keys or raw credentials).
pub struct ValidatedAiSettingsUpdate {
    enabled: Option<bool>,
    draft_only_policy: Option<bool>,
    model_tier: Option<AiModelTier>,
    embeddings_enabled: Option<bool>,
    original_cp_prefix: String,
    request: Request,
}

impl<S: Send + Sync> FromRequest<S> for ValidatedAiSettingsUpdate {
    type Rejection = AxumResponse;

    async fn from_request(
        http_req: laravel::axum::http::Request<Body>,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let mut request = Request::from_request(http_req, state)
            .await
            .map_err(error_to_axum_response)?;
        let app_state = laravel::resolve::<AppState>()
            .await
            .map_err(error_to_axum_response)?;

        let payload: UpdateAiSettingsPayload = read_json_payload(&mut request)
            .await
            .map_err(error_to_axum_response)?;

        let effective = app_state.content_store.config();
        let mut updated = (*effective).clone();
        let original_cp_prefix = updated.brand.cp_prefix.clone();
        let mut errors = Vec::new();
        let mut enabled_patch: Option<bool> = None;
        let mut draft_only_patch: Option<bool> = None;
        let mut parsed_tier: Option<AiModelTier> = None;
        let mut embeddings_patch: Option<bool> = None;

        if let Some(enabled) = payload.enabled
            && enabled != effective.ai.enabled
        {
            updated.ai.enabled = enabled;
            enabled_patch = Some(enabled);
        }
        if let Some(draft_only) = payload.draft_only_policy
            && draft_only != effective.ai.draft_only_policy
        {
            updated.ai.draft_only_policy = draft_only;
            draft_only_patch = Some(draft_only);
        }
        if let Some(ref raw_tier) = payload.model_tier {
            match raw_tier.trim().to_ascii_lowercase().as_str() {
                "cheapest" => {
                    if effective.ai.model_tier != AiModelTier::Cheapest {
                        updated.ai.model_tier = AiModelTier::Cheapest;
                        parsed_tier = Some(AiModelTier::Cheapest);
                    }
                }
                "balanced" => {
                    if effective.ai.model_tier != AiModelTier::Balanced {
                        updated.ai.model_tier = AiModelTier::Balanced;
                        parsed_tier = Some(AiModelTier::Balanced);
                    }
                }
                "smartest" => {
                    if effective.ai.model_tier != AiModelTier::Smartest {
                        updated.ai.model_tier = AiModelTier::Smartest;
                        parsed_tier = Some(AiModelTier::Smartest);
                    }
                }
                other => {
                    errors.push(FieldError::new(
                        "modelTier",
                        format!(
                            "Invalid model tier '{other}'. Expected 'cheapest', 'balanced', or 'smartest'."
                        ),
                    ));
                }
            }
        }
        if let Some(embeddings_enabled) = payload.embeddings_enabled
            && embeddings_enabled != effective.ai.embeddings.enabled
        {
            updated.ai.embeddings.enabled = embeddings_enabled;
            embeddings_patch = Some(embeddings_enabled);
        }

        updated.brand.cp_prefix = original_cp_prefix.clone();

        for err in updated.validate_all() {
            let mapped = map_config_error(&err);
            if !errors.iter().any(|e| e.field_path == mapped.field_path) {
                errors.push(mapped);
            }
        }

        if request.is_precognitive() {
            if let Some(rejection) = precognitive_rejection_for_errors(&request, errors) {
                return Err(rejection);
            }
            return Ok(Self {
                enabled: enabled_patch,
                draft_only_policy: draft_only_patch,
                model_tier: parsed_tier,
                embeddings_enabled: embeddings_patch,
                original_cp_prefix,
                request,
            });
        }

        if !errors.is_empty() {
            let resp = handle_settings_validation_error(&request, errors)
                .map_err(error_to_axum_response)?;
            return Err(response_to_axum(resp));
        }

        Ok(Self {
            enabled: enabled_patch,
            draft_only_policy: draft_only_patch,
            model_tier: parsed_tier,
            embeddings_enabled: embeddings_patch,
            original_cp_prefix,
            request,
        })
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ReindexRequestPayload {
    #[serde(default)]
    semantic: bool,
}

fn capability_display_label(cap: AiCapability) -> &'static str {
    match cap {
        AiCapability::Text => "Text",
        AiCapability::Embeddings => "Embeddings",
        AiCapability::Classification => "Classification",
        AiCapability::Images => "Images",
        AiCapability::Audio => "Audio",
        AiCapability::Transcription => "Transcription",
    }
}

fn format_provider_chain(provider_name: &str, ai_cfg: &Ai) -> String {
    if let Some(ProviderConfig::Failover(failover)) = ai_cfg.provider(provider_name)
        && !failover.providers.is_empty()
    {
        return failover.providers.join(" → ");
    }
    provider_name.to_owned()
}

async fn load_semantic_search_metrics(total_entries: usize) -> (String, u64, Option<String>) {
    let mut backend_label = "SQLite cosine".to_owned();
    let manager = db::manager();
    let default_name = manager.default_connection_name();
    let Ok(conn) = manager.connection(&default_name) else {
        return (backend_label, 0, None);
    };

    if conn.driver() == Driver::Postgres {
        backend_label = if crate::services::semantic_search::postgres_uses_pgvector(&conn).await {
            "pgvector HNSW".to_owned()
        } else {
            "PostgreSQL cosine".to_owned()
        };
    }

    let has_table = conn
        .schema()
        .has_table("entry_embeddings")
        .await
        .unwrap_or(false);
    if !has_table {
        return (backend_label, 0, None);
    }

    let indexed_entries = EntryEmbedding::query()
        .count()
        .await
        .unwrap_or(0)
        .min(u64::try_from(total_entries).unwrap_or(u64::MAX));
    let latest_updated_at = db::table("entry_embeddings")
        .order_by(db::col("updated_at").desc())
        .value::<laravel::time::Timestamp>("updated_at")
        .await
        .ok()
        .flatten();
    let last_synced_label = latest_updated_at.and_then(|ts| {
        jiff_to_chrono(ts)
            .ok()
            .map(|dt| format!("synced {}", format_relative_time(dt, Utc::now())))
    });
    (backend_label, indexed_entries, last_synced_label)
}

/// `GET /cp/settings/ai` — AI providers, policy, budget, and semantic search settings
/// (`frame:11lvduaw8u`, `frame:ykplltfkyr`). Strictly secret-free (never exposes API keys).
pub async fn ai_index(
    Authenticated(_user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let app_cfg = laravel::config();
    let base_ai = app_cfg.section::<Ai>();
    let effective_ai =
        build_ai_config_for_workspace(base_ai, &config).unwrap_or_else(|_| base_ai.clone());
    let report = build_ai_status_report(&config, &effective_ai).await;

    let providers: Vec<SettingsAiProviderRowDto> = report
        .capabilities
        .iter()
        .map(|cap_status| SettingsAiProviderRowDto {
            capability: cap_status.capability.as_str().to_owned(),
            label: capability_display_label(cap_status.capability).to_owned(),
            provider_chain: format_provider_chain(&cap_status.provider, &effective_ai),
            configured: cap_status.provider_configured,
            policy_enabled: cap_status.policy_enabled,
        })
        .collect();

    let total_entries = graph.entries_by_id.len();
    let (backend_label, indexed_entries, last_synced_label) =
        load_semantic_search_metrics(total_entries).await;

    let last_saved_row = AuditLog::query()
        .filter(
            AuditLog::action.eq("cp.settings.ai.update") | AuditLog::action.eq("cp.settings.update"),
        )
        .order_by(AuditLog::id.desc())
        .first()
        .await
        .ok()
        .flatten();
    let last_saved = if let Some(row) = last_saved_row {
        let dt = jiff_to_chrono(row.created_at).unwrap_or_else(|_| Utc::now());
        let actor = match row.actor_id.as_deref() {
            Some(raw) => {
                let trimmed = raw.trim();
                let numeric = trimmed.strip_prefix("user:").unwrap_or(trimmed);
                if !numeric.is_empty()
                    && numeric.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(uid) = numeric.parse::<i64>()
                    && uid > 0
                    && let Ok(Some(found)) = User::find(uid).await
                {
                    found.name
                } else {
                    raw.to_owned()
                }
            }
            None => "Admin".to_owned(),
        };
        Some(json!({
            "dateLabel": dt.format("%b %-d").to_string(),
            "relativeLabel": format_relative_time(dt, Utc::now()),
            "actor": actor,
            "commitHash": row.after_hash.as_deref().map(|h| h.chars().take(7).collect::<String>()),
        }))
    } else {
        None
    };

    let ai_settings = json!({
        "enabled": config.ai.enabled,
        "draftOnlyPolicy": config.ai.draft_only_policy,
        "modelTier": config.ai.model_tier.as_str(),
        "dailyTokenUsage": report.token_budget.used_tokens,
        "dailyTokenBudget": report.token_budget.daily_limit,
        "providers": providers,
    });

    let semantic_search = json!({
        "enabled": config.ai.embeddings.enabled,
        "backendLabel": backend_label,
        "indexedEntries": indexed_entries,
        "totalEntries": total_entries,
        "lastSyncedLabel": last_synced_label,
    });

    let config_path = "config/stoke.yaml".to_owned();
    let save_url = format!("{cp_prefix}/settings/ai");
    let reindex_embeddings_url = format!("{cp_prefix}/settings/reindex");
    let settings_url = format!("{cp_prefix}/settings");
    let tokens_url = format!("{cp_prefix}/settings/tokens");

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "aiSettings": ai_settings,
                "semanticSearch": semantic_search,
                "lastSaved": last_saved,
                "configPath": config_path,
                "saveUrl": save_url,
                "reindexEmbeddingsUrl": reindex_embeddings_url,
                "settingsUrl": settings_url,
                "tokensUrl": tokens_url,
            }),
        ));
    }

    Ok(render_cp(
        "Settings/Ai",
        props! {
            aiSettings => ai_settings,
            semanticSearch => semantic_search,
            lastSaved => last_saved,
            configPath => config_path,
            saveUrl => save_url,
            reindexEmbeddingsUrl => reindex_embeddings_url,
            settingsUrl => settings_url,
            tokensUrl => tokens_url,
        },
    )
    .into_response())
}

/// `PUT /cp/settings/ai` — Atomically persists non-secret AI policy & semantic search switches
/// into `config/stoke.yaml` and reloads `ContentStore` live.
pub async fn ai_update(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    validated: ValidatedAiSettingsUpdate,
) -> laravel::Result<Response> {
    let ValidatedAiSettingsUpdate {
        enabled,
        draft_only_policy,
        model_tier,
        embeddings_enabled,
        original_cp_prefix,
        request,
    } = validated;

    let (effective, digest, _generation) = match state
        .content_store
        .update_config(|cfg| {
            if let Some(v) = enabled {
                cfg.ai.enabled = v;
            }
            if let Some(v) = draft_only_policy {
                cfg.ai.draft_only_policy = v;
            }
            if let Some(tier) = model_tier {
                cfg.ai.model_tier = tier;
            }
            if let Some(v) = embeddings_enabled {
                cfg.ai.embeddings.enabled = v;
            }
            Ok(())
        })
        .await
    {
        Ok(res) => res,
        Err(StoreError::Config(err)) => {
            return handle_settings_validation_error(&request, vec![map_config_error(&err)]);
        }
        Err(err) => {
            return Err(
                io::Error::other(format!("Failed to update config/stoke.yaml: {err}")).into(),
            );
        }
    };

    // Detect if active `STOKE_AI_*` environment overrides reverted any requested switch.
    let mut env_overrides: Vec<&'static str> = Vec::new();
    if let Some(req_val) = enabled
        && effective.ai.enabled != req_val
    {
        env_overrides.push("STOKE_AI_ENABLED");
    }
    if let Some(req_val) = draft_only_policy
        && effective.ai.draft_only_policy != req_val
    {
        env_overrides.push("STOKE_AI_DRAFT_ONLY");
    }
    if let Some(req_tier) = model_tier
        && effective.ai.model_tier != req_tier
    {
        env_overrides.push("STOKE_AI_MODEL_TIER");
    }
    if let Some(req_val) = embeddings_enabled
        && effective.ai.embeddings.enabled != req_val
    {
        env_overrides.push("STOKE_AI_EMBEDDINGS_ENABLED");
    }

    record_cp_audit(
        &user,
        "cp.settings.ai.update",
        Some("config/stoke.yaml".to_owned()),
        Some(format!(
            "Updated AI settings (enabled={}, draft_only={}, tier={}, embeddings={})",
            effective.ai.enabled,
            effective.ai.draft_only_policy,
            effective.ai.model_tier.as_str(),
            effective.ai.embeddings.enabled,
        )),
        None,
        Some(digest),
    )
    .await;

    state
        .auto_commit_if_enabled(
            &["config/stoke.yaml".to_owned()],
            "config",
            "update",
            "ai-settings",
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    let cp_prefix = original_cp_prefix.trim_end_matches('/');
    let message = if env_overrides.is_empty() {
        "AI settings saved and reloaded.".to_owned()
    } else {
        format!(
            "Saved to config/stoke.yaml, but environment override(s) remain active: {}.",
            env_overrides.join(", ")
        )
    };
    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "ai": {
                    "enabled": effective.ai.enabled,
                    "draftOnlyPolicy": effective.ai.draft_only_policy,
                    "modelTier": effective.ai.model_tier.as_str(),
                    "embeddingsEnabled": effective.ai.embeddings.enabled,
                },
                "envOverrides": env_overrides,
                "message": message,
            }),
        ));
    }

    inertia.flash("success", &message);
    Ok(Redirect::to(format!("{cp_prefix}/settings/ai")).into_response())
}

// ============================================================================
// Git Remote & Automation Settings (`T9.5`, Paraframe `frame:9ul5skf7tl`)
// ============================================================================

/// Deserializes an explicit JSON field that may be a string or `null` into `Some(Option<String>)`,
/// while keeping omitted fields as `None` via `#[serde(default)]`.
fn deserialize_nullable_string<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    Ok(Some(opt))
}

/// Strictly non-secret Git configuration update payload (`PUT /cp/settings/git`).
///
/// Uses `deny_unknown_fields` so any request attempting to submit credentials (`token`,
/// `githubAppPrivateKey`, `sshPrivateKey`, `secret`, etc.) is rejected fail-closed with `422`
/// and never written to `config/stoke.yaml`.
#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateGitSettingsPayload {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default, deserialize_with = "deserialize_nullable_string")]
    repository: Option<Option<String>>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    remote: Option<String>,
    #[serde(default, alias = "auto_commit")]
    auto_commit: Option<bool>,
    #[serde(default, alias = "auto_push")]
    auto_push: Option<bool>,
    #[serde(default, alias = "track_media")]
    track_media: Option<bool>,
    #[serde(default, alias = "commit_template")]
    commit_template: Option<String>,
    #[serde(default, alias = "batch_commit_template")]
    batch_commit_template: Option<String>,
    #[serde(default, alias = "queue_enabled")]
    queue_enabled: Option<bool>,
    #[serde(default, alias = "dispatch_delay_seconds")]
    dispatch_delay_seconds: Option<i64>,
    #[serde(default, alias = "in_process_fallback")]
    in_process_fallback: Option<bool>,
    #[serde(default, alias = "push_mode")]
    push_mode: Option<String>,
    #[serde(default, alias = "pr_branch")]
    pr_branch: Option<String>,
    #[serde(default, alias = "pr_branch_prefix")]
    pr_branch_prefix: Option<String>,
    #[serde(default, alias = "pr_draft")]
    pr_draft: Option<bool>,
    #[serde(default, alias = "conflict_strategy")]
    conflict_strategy: Option<String>,
    #[serde(default, alias = "commit_ci_skip")]
    commit_ci_skip: Option<bool>,
    #[serde(default, alias = "auth_method")]
    auth_method: Option<String>,
    #[serde(
        default,
        alias = "github_app_id",
        deserialize_with = "deserialize_nullable_string"
    )]
    github_app_id: Option<Option<String>>,
    #[serde(
        default,
        alias = "github_installation_id",
        deserialize_with = "deserialize_nullable_string"
    )]
    github_installation_id: Option<Option<String>>,
    #[serde(default)]
    username: Option<String>,
    #[serde(
        default,
        alias = "bot_name",
        deserialize_with = "deserialize_nullable_string"
    )]
    bot_name: Option<Option<String>>,
    #[serde(
        default,
        alias = "bot_email",
        deserialize_with = "deserialize_nullable_string"
    )]
    bot_email: Option<Option<String>>,
}

/// Normalized, validated non-secret Git settings patch for `PUT /cp/settings/git`.
struct GitSettingsPatch {
    enabled: Option<bool>,
    transport: Option<GitTransport>,
    repository: Option<Option<String>>,
    branch: Option<String>,
    remote: Option<String>,
    auto_commit: Option<bool>,
    auto_push: Option<bool>,
    track_media: Option<bool>,
    commit_template: Option<String>,
    batch_commit_template: Option<String>,
    queue_enabled: Option<bool>,
    dispatch_delay_seconds: Option<u64>,
    in_process_fallback: Option<bool>,
    push_mode: Option<GitPushMode>,
    pr_branch: Option<String>,
    pr_branch_prefix: Option<String>,
    pr_draft: Option<bool>,
    conflict_strategy: Option<GitConflictStrategy>,
    commit_ci_skip: Option<bool>,
    auth_method: Option<GitAuthMethod>,
    github_app_id: Option<Option<String>>,
    github_installation_id: Option<Option<String>>,
    username: Option<String>,
    bot_name: Option<Option<String>>,
    bot_email: Option<Option<String>>,
}

impl GitSettingsPatch {
    fn apply(&self, git: &mut stoke_core::config::GitConfig) {
        if let Some(v) = self.enabled {
            git.enabled = v;
        }
        if let Some(v) = self.transport {
            git.transport = v;
        }
        if let Some(ref v) = self.repository {
            git.repository = v.clone();
        }
        if let Some(ref v) = self.branch {
            git.branch = v.clone();
        }
        if let Some(ref v) = self.remote {
            git.remote = v.clone();
        }
        if let Some(v) = self.auto_commit {
            git.auto_commit = v;
        }
        if let Some(v) = self.auto_push {
            git.auto_push = v;
        }
        if let Some(v) = self.track_media {
            git.track_media = v;
        }
        if let Some(ref v) = self.commit_template {
            git.commit_template = v.clone();
        }
        if let Some(ref v) = self.batch_commit_template {
            git.batch_commit_template = v.clone();
        }
        if let Some(v) = self.queue_enabled {
            git.queue.enabled = v;
        }
        if let Some(v) = self.dispatch_delay_seconds {
            git.queue.dispatch_delay_seconds = v;
        }
        if let Some(v) = self.in_process_fallback {
            git.queue.in_process_fallback = v;
        }
        if let Some(v) = self.push_mode {
            git.push_mode = v;
        }
        if let Some(ref v) = self.pr_branch {
            git.pr_branch = v.clone();
        }
        if let Some(ref v) = self.pr_branch_prefix {
            git.pr_branch_prefix = v.clone();
        }
        if let Some(v) = self.pr_draft {
            git.pr_draft = v;
        }
        if let Some(v) = self.conflict_strategy {
            git.conflict_strategy = v;
        }
        if let Some(v) = self.commit_ci_skip {
            git.commit_ci_skip = v;
        }
        if let Some(v) = self.auth_method {
            git.auth.method = v;
        }
        if let Some(ref v) = self.github_app_id {
            git.auth.github_app_id = v.clone();
        }
        if let Some(ref v) = self.github_installation_id {
            git.auth.github_installation_id = v.clone();
        }
        if let Some(ref v) = self.username {
            git.auth.username = v.clone();
        }
        if let Some(ref v) = self.bot_name {
            git.auth.bot_name = v.clone();
        }
        if let Some(ref v) = self.bot_email {
            git.auth.bot_email = v.clone();
        }
    }
}

fn normalize_nullable_string(raw: Option<Option<String>>) -> Option<Option<String>> {
    raw.map(|inner| {
        inner
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    })
}

/// Precognition-aware validated payload for `PUT /cp/settings/git`.
pub struct ValidatedGitSettingsUpdate {
    patch: GitSettingsPatch,
    original_cp_prefix: String,
    request: Request,
}

impl<S: Send + Sync> FromRequest<S> for ValidatedGitSettingsUpdate {
    type Rejection = AxumResponse;

    async fn from_request(
        http_req: laravel::axum::http::Request<Body>,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let mut request = Request::from_request(http_req, state)
            .await
            .map_err(error_to_axum_response)?;
        let app_state = laravel::resolve::<AppState>()
            .await
            .map_err(error_to_axum_response)?;

        let payload: UpdateGitSettingsPayload = read_json_payload(&mut request)
            .await
            .map_err(error_to_axum_response)?;

        let effective = app_state.content_store.config();
        let mut updated = (*effective).clone();
        let original_cp_prefix = updated.brand.cp_prefix.clone();
        let mut errors = Vec::new();

        let transport = match payload.transport.as_deref() {
            None => None,
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "auto" => Some(GitTransport::Auto),
                "local_cli" => Some(GitTransport::LocalCli),
                "github_api" => Some(GitTransport::GithubApi),
                other => {
                    errors.push(FieldError::new(
                        "transport",
                        format!(
                            "Invalid Git transport '{other}'. Expected 'auto', 'local_cli', or 'github_api'."
                        ),
                    ));
                    None
                }
            },
        };

        let dispatch_delay_seconds = match payload.dispatch_delay_seconds {
            None => None,
            Some(raw) => match u64::try_from(raw) {
                Ok(secs) if secs <= stoke_core::config::MAX_GIT_DISPATCH_DELAY_SECONDS => {
                    Some(secs)
                }
                _ => {
                    errors.push(FieldError::new(
                        "dispatchDelaySeconds",
                        format!(
                            "Queue dispatch delay must be between 0 and {} seconds.",
                            stoke_core::config::MAX_GIT_DISPATCH_DELAY_SECONDS
                        ),
                    ));
                    None
                }
            },
        };

        let push_mode = match payload.push_mode.as_deref() {
            None => None,
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "direct" => Some(GitPushMode::Direct),
                "pull_request" => Some(GitPushMode::PullRequest),
                other => {
                    errors.push(FieldError::new(
                        "pushMode",
                        format!(
                            "Invalid push mode '{other}'. Expected 'direct' or 'pull_request'."
                        ),
                    ));
                    None
                }
            },
        };

        let conflict_strategy = match payload.conflict_strategy.as_deref() {
            None => None,
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "fail_fast" => Some(GitConflictStrategy::FailFast),
                "rebase_or_fail" => Some(GitConflictStrategy::RebaseOrFail),
                "rebase_then_pr" => Some(GitConflictStrategy::RebaseThenPr),
                other => {
                    errors.push(FieldError::new(
                        "conflictStrategy",
                        format!(
                            "Invalid conflict strategy '{other}'. Expected 'fail_fast', 'rebase_or_fail', or 'rebase_then_pr'."
                        ),
                    ));
                    None
                }
            },
        };

        let auth_method = match payload.auth_method.as_deref() {
            None => None,
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "none" => Some(GitAuthMethod::None),
                "github_app" => Some(GitAuthMethod::GithubApp),
                "pat" => Some(GitAuthMethod::Pat),
                "ssh_deploy_key" => Some(GitAuthMethod::SshDeployKey),
                other => {
                    errors.push(FieldError::new(
                        "authMethod",
                        format!(
                            "Invalid auth method '{other}'. Expected 'none', 'github_app', 'pat', or 'ssh_deploy_key'."
                        ),
                    ));
                    None
                }
            },
        };

        // Compare every incoming field against the live effective `git` config so untouched
        // fields are never written over `${...}` placeholders or active `STOKE_GIT_*` overrides
        // in `config/stoke.yaml` (matching `ValidatedSettingsUpdate` & `ValidatedAiSettingsUpdate`).
        let base = &effective.git;
        let norm_repository = normalize_nullable_string(payload.repository);
        let norm_branch = payload.branch.map(|s| s.trim().to_owned());
        let norm_remote = payload.remote.map(|s| s.trim().to_owned());
        let norm_commit_tpl = payload.commit_template.map(|s| s.trim().to_owned());
        let norm_batch_tpl = payload.batch_commit_template.map(|s| s.trim().to_owned());
        let norm_pr_branch = payload.pr_branch.map(|s| s.trim().to_owned());
        let norm_pr_prefix = payload.pr_branch_prefix.map(|s| s.trim().to_owned());
        let norm_app_id = normalize_nullable_string(payload.github_app_id);
        let norm_inst_id = normalize_nullable_string(payload.github_installation_id);
        let norm_username = payload.username.map(|s| s.trim().to_owned());
        let norm_bot_name = normalize_nullable_string(payload.bot_name);
        let norm_bot_email = normalize_nullable_string(payload.bot_email);

        let patch = GitSettingsPatch {
            enabled: payload.enabled.filter(|&v| v != base.enabled),
            transport: transport.filter(|&v| v != base.transport),
            repository: norm_repository.filter(|v| v != &base.repository),
            branch: norm_branch.filter(|v| v != &base.branch),
            remote: norm_remote.filter(|v| v != &base.remote),
            auto_commit: payload.auto_commit.filter(|&v| v != base.auto_commit),
            auto_push: payload.auto_push.filter(|&v| v != base.auto_push),
            track_media: payload.track_media.filter(|&v| v != base.track_media),
            commit_template: norm_commit_tpl.filter(|v| v != &base.commit_template),
            batch_commit_template: norm_batch_tpl.filter(|v| v != &base.batch_commit_template),
            queue_enabled: payload.queue_enabled.filter(|&v| v != base.queue.enabled),
            dispatch_delay_seconds: dispatch_delay_seconds
                .filter(|&v| v != base.queue.dispatch_delay_seconds),
            in_process_fallback: payload
                .in_process_fallback
                .filter(|&v| v != base.queue.in_process_fallback),
            push_mode: push_mode.filter(|&v| v != base.push_mode),
            pr_branch: norm_pr_branch.filter(|v| v != &base.pr_branch),
            pr_branch_prefix: norm_pr_prefix.filter(|v| v != &base.pr_branch_prefix),
            pr_draft: payload.pr_draft.filter(|&v| v != base.pr_draft),
            conflict_strategy: conflict_strategy.filter(|&v| v != base.conflict_strategy),
            commit_ci_skip: payload.commit_ci_skip.filter(|&v| v != base.commit_ci_skip),
            auth_method: auth_method.filter(|&v| v != base.auth.method),
            github_app_id: norm_app_id.filter(|v| v != &base.auth.github_app_id),
            github_installation_id: norm_inst_id
                .filter(|v| v != &base.auth.github_installation_id),
            username: norm_username.filter(|v| v != &base.auth.username),
            bot_name: norm_bot_name.filter(|v| v != &base.auth.bot_name),
            bot_email: norm_bot_email.filter(|v| v != &base.auth.bot_email),
        };

        patch.apply(&mut updated.git);
        updated.brand.cp_prefix = original_cp_prefix.clone();

        for err in updated.validate_all() {
            let mapped = map_config_error(&err);
            if !errors.iter().any(|e| e.field_path == mapped.field_path) {
                errors.push(mapped);
            }
        }

        if request.is_precognitive() {
            if let Some(rejection) = precognitive_rejection_for_errors(&request, errors) {
                return Err(rejection);
            }
            return Ok(Self {
                patch,
                original_cp_prefix,
                request,
            });
        }

        if !errors.is_empty() {
            let resp = handle_settings_validation_error(&request, errors)
                .map_err(error_to_axum_response)?;
            return Err(response_to_axum(resp));
        }

        Ok(Self {
            patch,
            original_cp_prefix,
            request,
        })
    }
}

/// `GET /cp/settings/git` — Git remote, background queue, Pull Request & authentication settings
/// (`T9.5`, Paraframe `frame:9ul5skf7tl`). Strictly secret-free (never exposes `.env` keys/tokens).
pub async fn git_index(
    Authenticated(_user): Authenticated<User>,
    state: Inject<AppState>,
    automation: Inject<GitAutomationService>,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');

    let secret_presence = automation.resolve_secrets(&state.root_dir).presence();
    let resolved_transport =
        crate::services::git_automation::resolve_effective_transport_for_state(&state, &config.git)
            .await;
    let git_settings = project_push_config(&config.git, resolved_transport, secret_presence);
    let raw_summary = if resolved_transport == EffectiveGitTransport::GithubApi {
        GitSummary {
            is_repo: false,
            branch: config.git.branch.clone(),
            detached: false,
            unborn: false,
            ahead: 0,
            behind: 0,
            has_upstream: true,
            changed_count: 0,
            last_commit_at: None,
            last_commit_author: None,
            synced_label: "GitHub API".to_owned(),
        }
    } else {
        state.git_service.summary(&config.git.branch).await
    };
    let summary = project_summary(&raw_summary, &config.git, resolved_transport);

    let remote = if raw_summary.is_repo && resolved_transport != EffectiveGitTransport::GithubApi {
        state
            .git_service
            .inspect_remote(&config.git.remote)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let remotes = if raw_summary.is_repo && resolved_transport != EffectiveGitTransport::GithubApi {
        state.git_service.list_remotes().await.unwrap_or_default()
    } else {
        Vec::new()
    };
    let worker_health = check_git_worker_health().await;

    let last_saved_row = AuditLog::query()
        .filter(
            AuditLog::action.eq("cp.settings.git.update") | AuditLog::action.eq("cp.settings.update"),
        )
        .order_by(AuditLog::id.desc())
        .first()
        .await
        .ok()
        .flatten();
    let last_saved = if let Some(row) = last_saved_row {
        let dt = jiff_to_chrono(row.created_at).unwrap_or_else(|_| Utc::now());
        let actor = match row.actor_id.as_deref() {
            Some(raw) => {
                let trimmed = raw.trim();
                let numeric = trimmed.strip_prefix("user:").unwrap_or(trimmed);
                if !numeric.is_empty()
                    && numeric.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(uid) = numeric.parse::<i64>()
                    && uid > 0
                    && let Ok(Some(found)) = User::find(uid).await
                {
                    found.name
                } else {
                    raw.to_owned()
                }
            }
            None => "Admin".to_owned(),
        };
        Some(json!({
            "dateLabel": dt.format("%b %-d").to_string(),
            "relativeLabel": format_relative_time(dt, Utc::now()),
            "actor": actor,
            "commitHash": row.after_hash.as_deref().map(|h| h.chars().take(7).collect::<String>()),
        }))
    } else {
        None
    };

    let config_path = "config/stoke.yaml".to_owned();
    let save_url = format!("{cp_prefix}/settings/git");
    let test_connection_url = format!("{cp_prefix}/git/test-connection");
    let git_url = format!("{cp_prefix}/git");
    let settings_url = format!("{cp_prefix}/settings");
    let ai_settings_url = format!("{cp_prefix}/settings/ai");
    let tokens_url = format!("{cp_prefix}/settings/tokens");

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "gitSettings": git_settings,
                "remote": remote,
                "remotes": remotes,
                "summary": summary,
                "workerHealth": worker_health,
                "lastSaved": last_saved,
                "configPath": config_path,
                "saveUrl": save_url,
                "testConnectionUrl": test_connection_url,
                "gitUrl": git_url,
                "settingsUrl": settings_url,
                "aiSettingsUrl": ai_settings_url,
                "tokensUrl": tokens_url,
            }),
        ));
    }

    let mut resp = render_cp(
        "Settings/Git",
        props! {
            gitSettings => git_settings,
            remote,
            remotes,
            summary,
            workerHealth => worker_health,
            lastSaved => last_saved,
            configPath => config_path,
            saveUrl => save_url,
            testConnectionUrl => test_connection_url,
            gitUrl => git_url,
            settingsUrl => settings_url,
            aiSettingsUrl => ai_settings_url,
            tokensUrl => tokens_url,
        },
    )
    .into_response();
    resp.headers_mut().insert(
        laravel::http::header::CACHE_CONTROL,
        laravel::http::header::HeaderValue::from_static("private, no-store, max-age=0"),
    );
    resp.headers_mut().insert(
        laravel::http::header::PRAGMA,
        laravel::http::header::HeaderValue::from_static("no-cache"),
    );
    Ok(resp)
}

/// `PUT /cp/settings/git` — Atomically persists non-secret `git.*` configuration fields into
/// `config/stoke.yaml` and reloads `ContentStore` live. Gated on `GIT_MANAGE_PERMISSIONS`.
pub async fn git_update(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    automation: Inject<GitAutomationService>,
    inertia: Inertia,
    validated: ValidatedGitSettingsUpdate,
) -> laravel::Result<Response> {
    let ValidatedGitSettingsUpdate {
        patch,
        original_cp_prefix,
        request,
    } = validated;

    let (effective, digest, _generation) = match state
        .content_store
        .update_config(|cfg| {
            patch.apply(&mut cfg.git);
            Ok(())
        })
        .await
    {
        Ok(res) => res,
        Err(StoreError::Config(err)) => {
            return handle_settings_validation_error(&request, vec![map_config_error(&err)]);
        }
        Err(err) => {
            return Err(
                io::Error::other(format!("Failed to update config/stoke.yaml: {err}")).into(),
            );
        }
    };

    // Clear cached GitHub App installation tokens and Git summary cache so changed remote/branch/
    // app settings take effect immediately.
    automation.token_cache().clear().await;
    state.invalidate_git_summary_cache();

    let mut env_overrides: Vec<&'static str> = Vec::new();
    if let Some(req_val) = patch.enabled
        && effective.git.enabled != req_val
    {
        env_overrides.push("STOKE_GIT_ENABLED");
    }
    if let Some(req_val) = patch.transport
        && effective.git.transport != req_val
    {
        env_overrides.push("STOKE_GIT_TRANSPORT");
    }
    if let Some(ref req_val) = patch.repository
        && &effective.git.repository != req_val
    {
        env_overrides.push("STOKE_GIT_REPOSITORY");
    }
    if let Some(ref req_val) = patch.branch
        && &effective.git.branch != req_val
    {
        env_overrides.push("STOKE_GIT_BRANCH");
    }
    if let Some(ref req_val) = patch.remote
        && &effective.git.remote != req_val
    {
        env_overrides.push("STOKE_GIT_REMOTE");
    }
    if let Some(req_val) = patch.auto_commit
        && effective.git.auto_commit != req_val
    {
        env_overrides.push("STOKE_GIT_AUTO_COMMIT");
    }
    if let Some(req_val) = patch.auto_push
        && effective.git.auto_push != req_val
    {
        env_overrides.push("STOKE_GIT_AUTO_PUSH");
    }
    if let Some(req_val) = patch.track_media
        && effective.git.track_media != req_val
    {
        env_overrides.push("STOKE_GIT_TRACK_MEDIA");
    }
    if let Some(req_val) = patch.queue_enabled
        && effective.git.queue.enabled != req_val
    {
        env_overrides.push("STOKE_GIT_QUEUE_ENABLED");
    }
    if let Some(req_val) = patch.dispatch_delay_seconds
        && effective.git.queue.dispatch_delay_seconds != req_val
    {
        env_overrides.push("STOKE_GIT_DISPATCH_DELAY_SECONDS");
    }
    if let Some(req_val) = patch.in_process_fallback
        && effective.git.queue.in_process_fallback != req_val
    {
        env_overrides.push("STOKE_GIT_IN_PROCESS_FALLBACK");
    }
    if let Some(req_val) = patch.push_mode
        && effective.git.push_mode != req_val
    {
        env_overrides.push("STOKE_GIT_PUSH_MODE");
    }
    if let Some(ref req_val) = patch.pr_branch
        && &effective.git.pr_branch != req_val
    {
        env_overrides.push("STOKE_GIT_PR_BRANCH");
    }
    if let Some(ref req_val) = patch.pr_branch_prefix
        && &effective.git.pr_branch_prefix != req_val
    {
        env_overrides.push("STOKE_GIT_PR_BRANCH_PREFIX");
    }
    if let Some(req_val) = patch.pr_draft
        && effective.git.pr_draft != req_val
    {
        env_overrides.push("STOKE_GIT_PR_DRAFT");
    }
    if let Some(req_val) = patch.conflict_strategy
        && effective.git.conflict_strategy != req_val
    {
        env_overrides.push("STOKE_GIT_CONFLICT_STRATEGY");
    }
    if let Some(req_val) = patch.commit_ci_skip
        && effective.git.commit_ci_skip != req_val
    {
        env_overrides.push("STOKE_GIT_COMMIT_CI_SKIP");
    }
    if let Some(req_val) = patch.auth_method
        && effective.git.auth.method != req_val
    {
        env_overrides.push("STOKE_GIT_AUTH_METHOD");
    }
    if let Some(ref req_val) = patch.github_app_id
        && &effective.git.auth.github_app_id != req_val
    {
        env_overrides.push("STOKE_GIT_GITHUB_APP_ID");
    }
    if let Some(ref req_val) = patch.github_installation_id
        && &effective.git.auth.github_installation_id != req_val
    {
        env_overrides.push("STOKE_GIT_GITHUB_INSTALLATION_ID");
    }
    if let Some(ref req_val) = patch.username
        && &effective.git.auth.username != req_val
    {
        env_overrides.push("STOKE_GIT_USERNAME");
    }
    if let Some(ref req_val) = patch.bot_name
        && &effective.git.auth.bot_name != req_val
    {
        env_overrides.push("STOKE_GIT_BOT_NAME");
    }
    if let Some(ref req_val) = patch.bot_email
        && &effective.git.auth.bot_email != req_val
    {
        env_overrides.push("STOKE_GIT_BOT_EMAIL");
    }

    record_cp_audit(
        &user,
        "cp.settings.git.update",
        Some("config/stoke.yaml".to_owned()),
        Some(format!(
            "Updated Git settings (enabled={}, remote={}, branch={}, auto_push={}, push_mode={}, conflict_strategy={}, auth={})",
            effective.git.enabled,
            effective.git.remote,
            effective.git.branch,
            effective.git.auto_push,
            effective.git.push_mode.as_str(),
            effective.git.conflict_strategy.as_str(),
            effective.git.auth.method.as_str(),
        )),
        None,
        Some(digest),
    )
    .await;

    state
        .auto_commit_if_enabled(
            &["config/stoke.yaml".to_owned()],
            "config",
            "update",
            "git-settings",
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    let secret_presence = automation.resolve_secrets(&state.root_dir).presence();
    let resolved_transport =
        crate::services::git_automation::resolve_effective_transport_for_state(
            &state,
            &effective.git,
        )
        .await;
    let git_settings = project_push_config(&effective.git, resolved_transport, secret_presence);

    let cp_prefix = original_cp_prefix.trim_end_matches('/');
    let message = if env_overrides.is_empty() {
        "Git settings saved and reloaded.".to_owned()
    } else {
        format!(
            "Saved to config/stoke.yaml, but environment override(s) remain active: {}.",
            env_overrides.join(", ")
        )
    };

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "gitSettings": git_settings,
                "envOverrides": env_overrides,
                "message": message,
            }),
        ));
    }

    inertia.flash("success", &message);
    Ok(Redirect::to(format!("{cp_prefix}/settings/git")).into_response())
}

/// `POST /cp/settings/reindex` — Rebuilds the SQLite FTS5 search index (default) or semantic
/// vector embeddings index when `{ "semantic": true }` is supplied.
pub async fn reindex_search(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    request.load_input().await?;
    let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
    let payload: ReindexRequestPayload = if bytes.is_empty() {
        ReindexRequestPayload::default()
    } else {
        match serde_json::from_slice(bytes) {
            Ok(parsed) => parsed,
            Err(_) => {
                return Ok(cp_json_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_json",
                    "Invalid JSON payload for reindex request.",
                ));
            }
        }
    };

    if payload.semantic {
        let live_cfg = state.content_store.config();
        let app_cfg = laravel::config();
        let effective_ai = match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_cfg) {
            Ok(ai) => ai,
            Err(err) => return Ok(err.into_cp_response()),
        };
        if let Err(err) = ensure_ai_capability(&live_cfg, &effective_ai, AiCapability::Embeddings) {
            return Ok(err.into_cp_response());
        }
        if let Err(err) = ensure_daily_budget_available(&live_cfg.ai).await {
            return Ok(err.into_cp_response());
        }

        let rpm = live_cfg.ai.rate_limit_rpm.clamp(1, 6);
        if let Err(resp) = enforce_ai_rate_limit(user.id, "settings.reindex_embeddings", rpm).await
        {
            return Ok(resp);
        }

        let lock = cache::lock("stoke:ai:semantic:reindex", 10.minutes())?;
        let state_arc = state.clone();
        let outcome = lock
            .get(|| async move {
                let started = Instant::now();
                let Some(semantic_idx) =
                    LaravelSemanticSearch::from_state_in_current_context(&state_arc)
                else {
                    return Ok::<_, laravel::Error>(Err((
                        StatusCode::SERVICE_UNAVAILABLE,
                        "ai_not_configured",
                        "Semantic search context is unavailable.".to_owned(),
                    )));
                };
                let graph = state_arc.content_store.load();
                let report = match semantic_idx.rebuild_all(&graph).await {
                    Ok(report) => report,
                    Err(SearchError::NotConfigured(msg)) => {
                        return Ok(Err((
                            StatusCode::SERVICE_UNAVAILABLE,
                            "ai_not_configured",
                            msg,
                        )));
                    }
                    Err(err) => {
                        let lower = err.to_string().to_ascii_lowercase();
                        if lower.contains("daily workspace ai token budget exhausted")
                            || lower.contains("budget exhausted")
                        {
                            return Ok(Err((
                                StatusCode::TOO_MANY_REQUESTS,
                                "ai_budget_exhausted",
                                "The workspace daily AI token budget has been exhausted.".to_owned(),
                            )));
                        }
                        tracing::error!(error = %err, "semantic embeddings reindex failed");
                        return Ok(Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "semantic_reindex_failed",
                            "Failed to rebuild semantic embeddings.".to_owned(),
                        )));
                    }
                };
                let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                let total_entries = graph.entries_by_id.len();
                Ok(Ok((report, duration_ms, total_entries)))
            })
            .await?;

        let Some(inner) = outcome else {
            return Ok(cp_json_error(
                StatusCode::CONFLICT,
                "reindex_in_progress",
                "A semantic embeddings reindex is already running.",
            ));
        };

        let (report, duration_ms, total_entries) = match inner {
            Ok(data) => data,
            Err((status, code, msg)) => return Ok(cp_json_error(status, code, msg)),
        };

        let (backend_label, indexed_entries, last_synced_label) =
            load_semantic_search_metrics(total_entries).await;

        record_cp_audit(
            &user,
            "cp.settings.reindex_embeddings",
            None,
            Some(format!(
                "Reindexed semantic embeddings (indexed={}, skipped={}, removed={}, {}ms)",
                report.indexed, report.skipped, report.removed, duration_ms
            )),
            None,
            None,
        )
        .await;

        let message = format!(
            "Reindexed embeddings ({} updated, {} unchanged in {duration_ms} ms).",
            report.indexed, report.skipped
        );

        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "semantic": true,
                "indexed": report.indexed,
                "skipped": report.skipped,
                "removed": report.removed,
                "indexedEntries": indexed_entries,
                "totalEntries": total_entries,
                "backendLabel": backend_label,
                "lastSyncedLabel": last_synced_label.unwrap_or_else(|| "synced just now".to_owned()),
                "durationMs": duration_ms,
                "rebuiltAt": Utc::now().to_rfc3339(),
                "message": message,
            }),
        ));
    }

    let started = Instant::now();
    let index = state
        .search_index()
        .await
        .map_err(|err| io::Error::other(format!("Failed to initialize FTS5 index: {err}")))?;
    let graph = state.content_store.load();
    index
        .rebuild_all(&graph)
        .await
        .map_err(|err| io::Error::other(format!("Failed to rebuild FTS5 index: {err}")))?;

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
    let indexed_documents = graph.entries_by_id.len() + graph.terms_by_id.len();

    record_cp_audit(
        &user,
        "cp.settings.reindex",
        None,
        Some(format!(
            "Rebuilt SQLite FTS5 index ({indexed_documents} documents in {duration_ms}ms)"
        )),
        None,
        None,
    )
    .await;

    let message = format!(
        "Rebuilt FTS5 index ({indexed_documents} {} in {duration_ms} ms).",
        if indexed_documents == 1 {
            "document"
        } else {
            "documents"
        }
    );

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "indexedDocuments": indexed_documents,
            "durationMs": duration_ms,
            "rebuiltAt": Utc::now().to_rfc3339(),
            "message": message,
        }),
    ))
}

fn handle_settings_validation_error(
    request: &Request,
    errors: Vec<FieldError>,
) -> laravel::Result<Response> {
    if wants_json_api(request) {
        let mut map: HashMap<String, Value> = HashMap::new();
        for e in &errors {
            map.insert(e.field_path.clone(), Value::String(e.message.clone()));
        }
        let message = errors
            .first()
            .map_or_else(|| "Validation failed.".to_owned(), |e| e.message.clone());
        return Ok(json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "error": "validation_failed",
                "message": message,
                "errors": map,
            }),
        ));
    }
    Err(to_invalid_input(&errors, None).into())
}
