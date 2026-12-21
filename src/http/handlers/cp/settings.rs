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

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::axum::body::Body;
use laravel::axum::extract::FromRequest;
use laravel::axum::response::Response as AxumResponse;
use laravel::container::Inject;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::{Inertia, props};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_core::codec::frontmatter_serializer_options;
use stoke_core::config::{ConfigError, SiteConfig, StokeConfig};
use stoke_core::fs::{SafePath, atomic_write_string};
use stoke_core::search::SearchIndex;
use stoke_templates::{FilesystemAssetChecker, ProjectValidator};

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::http::handlers::cp::entries::{
    color_presets_from_config, json_no_store, read_json_payload, record_cp_audit, wants_json_api,
};
use crate::http::handlers::cp::shared::{extract_site_domain, initials_for_name};
use crate::http::precognition::{
    error_to_axum_response, precognitive_rejection_for_errors, response_to_axum,
};
use crate::models::{McpToken, Role, User};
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
    name: String,
    locale: String,
    url_prefix: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    is_default: bool,
    #[serde(default)]
    fallback_site: Option<String>,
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
    updated: StokeConfig,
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
        let mut updated = (*app_state.content_store.config()).clone();
        let original_cp_prefix = updated.brand.cp_prefix.clone();
        let mut errors = Vec::new();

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
            } else {
                updated.brand.name = trimmed.to_owned();
            }
        }

        if let Some(hex) = payload.accent_hex {
            updated.brand.accent_hex = hex.trim().to_owned();
        }

        if let Some(incoming_sites) = payload.sites {
            if incoming_sites.is_empty() || incoming_sites.len() > 50 {
                errors.push(FieldError::new(
                    "sites",
                    "Between 1 and 50 sites must be configured.",
                ));
            } else {
                let mut next_sites = Vec::with_capacity(incoming_sites.len());
                for s in incoming_sites {
                    let handle = s.handle.trim().to_ascii_lowercase();
                    let name = s.name.trim().to_owned();
                    let locale = s.locale.trim().to_owned();
                    let url_prefix = s.url_prefix.trim().to_owned();
                    next_sites.push(SiteConfig {
                        handle,
                        name,
                        locale,
                        url_prefix,
                        url: s
                            .url
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or_default()
                            .to_owned(),
                        default: s.is_default,
                        fallback_site: s
                            .fallback_site
                            .as_deref()
                            .map(str::trim)
                            .filter(|v| !v.is_empty())
                            .map(str::to_owned),
                    });
                }
                updated.sites = next_sites;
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
                updated,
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
            updated,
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

    let git = json!({
        "enabled": config.git.enabled,
        "branch": config.git.branch,
        "autoCommit": config.git.auto_commit,
        "commitTemplate": config.git.commit_template,
    });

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
        updated,
        original_cp_prefix,
        request,
    } = validated;

    let mut yaml =
        serde_saphyr::to_string_with_options(&updated, frontmatter_serializer_options())
            .map_err(|err| io::Error::other(format!("Failed to serialize config/stoke.yaml: {err}")))?;
    if !yaml.ends_with('\n') {
        yaml.push('\n');
    }

    let safe_path = SafePath::resolve(state.root(), "config/stoke.yaml")
        .map_err(|err| io::Error::other(format!("Unsafe config path: {err}")))?;
    let abs_path = safe_path.as_path().to_path_buf();
    let yaml_to_write = yaml.clone();

    tokio::task::spawn_blocking(move || atomic_write_string(&abs_path, &yaml_to_write))
        .await
        .map_err(|err| io::Error::other(format!("Config writer task failed: {err}")))?
        .map_err(|err| io::Error::other(format!("Failed to write config/stoke.yaml: {err}")))?;

    if let Err(err) = state.content_store.reload_full().await {
        return Err(io::Error::other(format!("Config saved but reload failed: {err}")).into());
    }

    let digest = blake3::hash(yaml.as_bytes()).to_hex().to_string();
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

    let cp_prefix = original_cp_prefix.trim_end_matches('/');
    let message = "Settings saved and reloaded.";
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
                "message": message,
            }),
        ));
    }

    inertia.flash("success", message);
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

/// `POST /cp/settings/reindex` — Rebuilds the SQLite FTS5 search index on demand.
pub async fn reindex_search(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
) -> laravel::Result<Response> {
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
