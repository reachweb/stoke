//! Authenticated Control Panel Global Search Endpoint (`GET /cp/api/search?q=...`, `T4.4`, `R8.1` Wave 4).
//!
//! Powered by `SqliteFts5Search` (BM25 + Porter stemmer + prefix queries, <15ms warm latency)
//! with optional `mode=hybrid` (Reciprocal Rank Fusion over FTS5 + semantic vector embeddings,
//! gracefully falling back to FTS5 when semantic search is disabled), combined with in-memory
//! `ContentGraph` collection/blueprint matching, `MediaService` asset matching, and contextual
//! quick actions — strictly scoped to authenticated CP users and respecting RBAC permissions.

use std::time::Instant;

use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::header::{CACHE_CONTROL, HeaderValue, X_CONTENT_TYPE_OPTIONS};
use laravel::http::{IntoResponse, Json, Request, Response};
use laravel::session::Session;
use serde::Serialize;
use stoke_core::schema::{EntryStatus, FieldValue};
use stoke_core::search::{
    MAX_SEARCH_QUERY_CHARS, SearchError, SearchHit, SearchIndex, SemanticHit, hybrid_rrf_merge,
};
use stoke_media::preset_url;

use crate::compat::ai::check_ai_user_rate_limit;
use crate::http::handlers::cp::shared::ACTIVE_SITE_SESSION_KEY;
use crate::models::{Role, User};
use crate::services::semantic_search::DEFAULT_SEMANTIC_MIN_SIMILARITY;
use crate::state::AppState;

const MAX_ENTRY_HITS: usize = 8;
const MAX_COLLECTION_HITS: usize = 5;
const MAX_BLUEPRINT_HITS: usize = 5;
const MAX_ASSET_HITS: usize = 5;
const MAX_ACTION_HITS: usize = 6;

/// Entry search hit returned to `CommandPalette`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchEntryHit {
    pub id: String,
    pub title: String,
    pub slug: String,
    pub collection: String,
    pub collection_title: String,
    pub status: String,
    pub url: String,
    pub snippet: Option<String>,
}

/// Collection search hit returned to `CommandPalette`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchCollectionHit {
    pub handle: String,
    pub title: String,
    pub entry_count: usize,
    pub route_pattern: Option<String>,
    pub url: String,
}

/// Blueprint search hit returned to `CommandPalette`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchBlueprintHit {
    pub key: String,
    pub handle: String,
    pub namespace: String,
    pub title: String,
    pub url: String,
}

/// Asset search hit returned to `CommandPalette`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchAssetHit {
    pub path: String,
    pub filename: String,
    pub dimensions: Option<String>,
    pub size_label: Option<String>,
    pub mime: Option<String>,
    pub thumb_url: Option<String>,
    pub url: String,
}

/// Quick action hit returned to `CommandPalette`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchActionHit {
    pub id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub icon: String,
    pub shortcut: Option<String>,
    pub url: String,
}

/// Grouped JSON payload returned by `GET /cp/api/search?q=...`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CpSearchResponse {
    pub query: String,
    pub mode: String,
    pub took_ms: f64,
    pub entries: Vec<SearchEntryHit>,
    pub collections: Vec<SearchCollectionHit>,
    pub blueprints: Vec<SearchBlueprintHit>,
    pub assets: Vec<SearchAssetHit>,
    pub actions: Vec<SearchActionHit>,
}

fn status_slug(status: EntryStatus) -> &'static str {
    match status {
        EntryStatus::Draft => "draft",
        EntryStatus::InReview => "in_review",
        EntryStatus::Scheduled => "scheduled",
        EntryStatus::Published => "published",
        EntryStatus::Archived => "archived",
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

fn is_previewable_image(mime: Option<&str>, filename: &str) -> bool {
    if let Some(m) = mime {
        return matches!(
            m,
            "image/jpeg" | "image/png" | "image/webp" | "image/avif" | "image/gif"
        );
    }
    let lower = filename.to_ascii_lowercase();
    lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".png")
        || lower.ends_with(".webp")
        || lower.ends_with(".avif")
        || lower.ends_with(".gif")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CpSearchMode {
    Keyword,
    Semantic,
    Hybrid,
}

fn extract_search_params(request: &Request) -> (String, CpSearchMode, f64) {
    let raw = request.uri().query().unwrap_or("");
    let mut query = String::new();
    let mut mode = CpSearchMode::Keyword;
    let mut min_similarity = DEFAULT_SEMANTIC_MIN_SIMILARITY;

    for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
        match k.as_ref() {
            "q" => {
                let trimmed = v.trim();
                query = trimmed.chars().take(MAX_SEARCH_QUERY_CHARS).collect();
            }
            "mode" => {
                mode = match v.trim().to_ascii_lowercase().as_str() {
                    "hybrid" => CpSearchMode::Hybrid,
                    "semantic" => CpSearchMode::Semantic,
                    _ => CpSearchMode::Keyword,
                };
            }
            "min_similarity" => {
                if let Ok(parsed) = v.trim().parse::<f64>()
                    && parsed.is_finite()
                {
                    min_similarity = parsed.clamp(-1.0, 1.0);
                }
            }
            _ => {}
        }
    }

    (query, mode, min_similarity)
}

fn user_has_permission(
    user: &User,
    roles: &[Role],
    permission: &str,
    scope: Option<&str>,
) -> bool {
    if user.is_super_admin {
        return true;
    }
    roles.iter().any(|role| {
        role.permissions_iter()
            .any(|granted| User::permission_matches(granted, permission, scope))
    })
}

fn can_view_collection(user: &User, roles: &[Role], collection: &str) -> bool {
    user_has_permission(user, roles, "entries.view", Some(collection))
        || user_has_permission(user, roles, "entries.edit", Some(collection))
        || user_has_permission(user, roles, "entries.publish", Some(collection))
        || user_has_permission(user, roles, "entries.create", Some(collection))
}

fn can_create_collection(user: &User, roles: &[Role], collection: &str) -> bool {
    user_has_permission(user, roles, "entries.create", Some(collection))
        || user_has_permission(user, roles, "entries.edit", Some(collection))
}

#[allow(clippy::too_many_arguments)]
async fn execute_cp_entry_search(
    state: &AppState,
    graph: &stoke_core::store::ContentGraph,
    user: &User,
    user_roles: &[Role],
    active_site: &str,
    query: &str,
    requested_mode: CpSearchMode,
    min_similarity: f64,
) -> laravel::Result<(&'static str, Vec<SearchHit>)> {
    let allowed_collections: Option<Vec<&str>> = if user.is_super_admin {
        None
    } else {
        let mut allowed: Vec<&str> = graph
            .collections
            .keys()
            .map(String::as_str)
            .filter(|col| can_view_collection(user, user_roles, col))
            .collect();
        allowed.sort_unstable();
        if allowed.is_empty() {
            return Ok(("keyword", Vec::new()));
        }
        Some(allowed)
    };

    let fetch_limit = if user.is_super_admin {
        MAX_ENTRY_HITS * 2
    } else {
        (MAX_ENTRY_HITS * 8).min(200)
    };

    let run_fts = || async {
        let fts = state
            .search_index()
            .await
            .map_err(|err| std::io::Error::other(format!("search index unavailable: {err}")))?;
        let raw_hits = fts
            .search_scoped(
                query,
                allowed_collections.as_deref(),
                Some(active_site),
                fetch_limit,
            )
            .await
            .map_err(|err| std::io::Error::other(format!("FTS5 search query failed: {err}")))?;
        let authorized: Vec<SearchHit> = raw_hits
            .into_iter()
            .filter(|hit| {
                graph.entries_by_id.get(&hit.entry_id).is_some_and(|entry| {
                    entry.site == active_site
                        && can_view_collection(user, user_roles, &entry.collection)
                })
            })
            .collect();
        Ok::<_, laravel::Error>(authorized)
    };

    let run_semantic = || async {
        let semantic = state.semantic_search();
        if !semantic.is_enabled() {
            return None;
        }
        let live_rpm = graph.config.ai.rate_limit_rpm;
        if let Err(err) = check_ai_user_rate_limit(user.id, "search", live_rpm).await {
            tracing::debug!(
                target: "stoke::search::cp",
                user_id = user.id,
                error = %err,
                "CP semantic search rate-limited or unavailable; falling back to FTS5"
            );
            return None;
        }
        let sites = [active_site];
        match semantic
            .search_similar_scoped(
                query,
                allowed_collections.as_deref(),
                Some(&sites),
                false,
                min_similarity,
                fetch_limit,
            )
            .await
        {
            Ok(raw_sem) => Some(
                raw_sem
                    .into_iter()
                    .filter(|hit| {
                        graph.entries_by_id.get(&hit.entry_id).is_some_and(|entry| {
                            entry.site == active_site
                                && can_view_collection(user, user_roles, &entry.collection)
                        })
                    })
                    .collect::<Vec<SemanticHit>>(),
            ),
            Err(SearchError::NotConfigured(_)) => None,
            Err(err) => {
                tracing::warn!(
                    target: "stoke::search::cp",
                    error = %err,
                    "semantic search failed during CP query; falling back to FTS5"
                );
                None
            }
        }
    };

    match requested_mode {
        CpSearchMode::Keyword => {
            let hits = run_fts().await?.into_iter().take(MAX_ENTRY_HITS).collect();
            Ok(("keyword", hits))
        }
        CpSearchMode::Hybrid => {
            let authorized_fts = run_fts().await?;
            if let Some(authorized_sem) = run_semantic().await {
                let merged = hybrid_rrf_merge(&authorized_fts, &authorized_sem, MAX_ENTRY_HITS);
                Ok(("hybrid", merged))
            } else {
                let hits = authorized_fts.into_iter().take(MAX_ENTRY_HITS).collect();
                Ok(("keyword", hits))
            }
        }
        CpSearchMode::Semantic => {
            if let Some(authorized_sem) = run_semantic().await {
                let hits = authorized_sem
                    .into_iter()
                    .take(MAX_ENTRY_HITS)
                    .map(|hit| SearchHit {
                        entry_id: hit.entry_id,
                        collection: hit.collection,
                        site: hit.site,
                        title: hit.title,
                        slug: hit.slug,
                        snippet: hit.snippet,
                        score: hit.score,
                    })
                    .collect();
                Ok(("semantic", hits))
            } else {
                let hits = run_fts().await?.into_iter().take(MAX_ENTRY_HITS).collect();
                Ok(("keyword", hits))
            }
        }
    }
}

/// `GET /cp/api/search?q=...&mode=keyword|hybrid|semantic` — authenticated grouped instant
/// search backed by `SqliteFts5Search` with optional hybrid/semantic vector search.
pub async fn search(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let started = Instant::now();
    let (query, requested_mode, min_similarity) = extract_search_params(&request);
    let query_lower = query.to_ascii_lowercase();
    let graph = state.content_store.load();
    let cp_prefix = graph.config.brand.cp_prefix.trim_end_matches('/');
    let active_site = session
        .get::<String>(ACTIVE_SITE_SESSION_KEY)
        .filter(|handle| graph.config.sites.iter().any(|s| s.handle == *handle))
        .unwrap_or_else(|| {
            graph
                .config
                .default_site()
                .map_or_else(|| "default".to_owned(), |s| s.handle.clone())
        });

    // Load the user's RBAC roles once up front to avoid per-hit DB queries.
    let user_roles: Vec<Role> = if user.is_super_admin {
        Vec::new()
    } else if let Some(loaded) = user.roles.try_loaded() {
        loaded.to_vec()
    } else {
        user.roles().get().await.unwrap_or_default()
    };

    // 1. Entries via SQLite FTS5 BM25 + optional semantic/hybrid RRF (strictly collection-RBAC scoped).
    let mut entries = Vec::new();
    let mut effective_mode = "keyword";
    if !query.is_empty() {
        let (mode_used, ranked_hits) = execute_cp_entry_search(
            &state,
            &graph,
            &user,
            &user_roles,
            &active_site,
            &query,
            requested_mode,
            min_similarity,
        )
        .await?;
        effective_mode = mode_used;

        for hit in ranked_hits {
            if entries.len() >= MAX_ENTRY_HITS {
                break;
            }
            if let Some(entry) = graph.entries_by_id.get(&hit.entry_id) {
                if !can_view_collection(&user, &user_roles, &entry.collection) {
                    continue;
                }
                let col_title = graph
                    .collections
                    .get(&entry.collection)
                    .map_or_else(|| entry.collection.clone(), |c| c.title.clone());
                let title = entry
                    .data
                    .get("title")
                    .and_then(|v| match v {
                        FieldValue::String(s) if !s.trim().is_empty() => Some(s.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| hit.title.clone());
                entries.push(SearchEntryHit {
                    id: entry.id.clone(),
                    title,
                    slug: entry.slug.clone(),
                    collection: entry.collection.clone(),
                    collection_title: col_title,
                    status: status_slug(entry.status).to_owned(),
                    url: format!("{cp_prefix}/collections/{}/entries/{}", entry.collection, entry.id),
                    snippet: (!hit.snippet.is_empty()).then_some(hit.snippet),
                });
            }
        }
    }

    // 2. Collections matching query substring (filtered by collection view permission).
    let mut collections = Vec::new();
    if !query_lower.is_empty() {
        let mut matched: Vec<_> = graph
            .collections
            .values()
            .filter(|col| {
                can_view_collection(&user, &user_roles, &col.handle)
                    && (col.title.to_ascii_lowercase().contains(&query_lower)
                        || col.handle.to_ascii_lowercase().contains(&query_lower)
                        || col
                            .route
                            .as_deref()
                            .is_some_and(|r| r.to_ascii_lowercase().contains(&query_lower)))
            })
            .collect();
        matched.sort_by(|a, b| a.title.cmp(&b.title));

        for col in matched.into_iter().take(MAX_COLLECTION_HITS) {
            let entry_count = graph
                .entries_by_collection
                .get(&col.handle)
                .map(|ids| {
                    ids.iter()
                        .filter(|id| {
                            graph
                                .entries_by_id
                                .get(*id)
                                .is_some_and(|e| e.site == active_site)
                        })
                        .count()
                })
                .unwrap_or(0);
            collections.push(SearchCollectionHit {
                handle: col.handle.clone(),
                title: col.title.clone(),
                entry_count,
                route_pattern: col.route.clone(),
                url: format!("{cp_prefix}/collections/{}", col.handle),
            });
        }
    }

    // 3. Blueprints (gated by RBAC permission check).
    let can_blueprints = user_has_permission(&user, &user_roles, "blueprints.manage", None)
        || user_has_permission(&user, &user_roles, "blueprints.view", None);
    let mut blueprints = Vec::new();
    if !query_lower.is_empty() && can_blueprints {
        let mut matched: Vec<_> = graph
            .blueprints
            .iter()
            .filter(|(key, bp)| {
                bp.title.to_ascii_lowercase().contains(&query_lower)
                    || bp.handle.to_ascii_lowercase().contains(&query_lower)
                    || key.to_ascii_lowercase().contains(&query_lower)
            })
            .collect();
        matched.sort_by_key(|(ka, _)| *ka);

        for (key, bp) in matched.into_iter().take(MAX_BLUEPRINT_HITS) {
            blueprints.push(SearchBlueprintHit {
                key: key.clone(),
                handle: bp.handle.clone(),
                namespace: bp.namespace.clone(),
                title: bp.title.clone(),
                url: format!("{cp_prefix}/blueprints/{}/{}", bp.namespace, bp.handle),
            });
        }
    }

    // 4. Assets matching filename, relative path, or alt text (RBAC-aware, never leaking OS paths).
    let can_assets = user_has_permission(&user, &user_roles, "assets.view", None)
        || user_has_permission(&user, &user_roles, "assets.edit", None)
        || user_has_permission(&user, &user_roles, "assets.upload", None)
        || user_has_permission(&user, &user_roles, "assets.manage", None);
    let public_img_available = state.media_transform_state.is_public_disk();
    let mut assets = Vec::new();
    if !query_lower.is_empty()
        && can_assets
        && let Ok((all_assets, _)) = state.cached_asset_catalog().await
    {
        for item in all_assets.iter() {
            if assets.len() >= MAX_ASSET_HITS {
                break;
            }
            let filename = item
                .path
                .rsplit('/')
                .next()
                .unwrap_or(&item.path)
                .to_owned();
            let alt_matches = item
                .meta
                .as_ref()
                .and_then(|m| m.alt.as_ref())
                .is_some_and(|alt| alt.contains_ascii_case_insensitive(&query_lower));

            if filename.to_ascii_lowercase().contains(&query_lower)
                || item.path.to_ascii_lowercase().contains(&query_lower)
                || alt_matches
            {
                let dimensions = item.meta.as_ref().and_then(|m| match (m.width, m.height) {
                    (Some(w), Some(h)) => Some(format!("{w}×{h}")),
                    _ => None,
                });
                let size_label = item
                    .meta
                    .as_ref()
                    .filter(|m| m.bytes > 0)
                    .map(|m| format_bytes(m.bytes));
                let mime = item.meta.as_ref().map(|m| m.mime.clone());
                let thumb_url = is_previewable_image(mime.as_deref(), &filename).then(|| {
                    if public_img_available {
                        preset_url("thumb", &item.path)
                    } else {
                        let encoded = crate::http::handlers::cp::assets::encode_url_path(&item.path);
                        format!("{cp_prefix}/assets/file/{encoded}")
                    }
                });

                assets.push(SearchAssetHit {
                    url: format!(
                        "{cp_prefix}/assets?select={}",
                        url::form_urlencoded::byte_serialize(item.path.as_bytes())
                            .collect::<String>()
                    ),
                    path: item.path.clone(),
                    filename,
                    dimensions,
                    size_label,
                    mime,
                    thumb_url,
                });
            }
        }
    }

    // 5. Contextual Quick Actions (RBAC-aware).
    let mut actions = Vec::new();
    let can_settings = user_has_permission(&user, &user_roles, "settings.manage", None);
    let mut all_actions: Vec<SearchActionHit> = Vec::new();

    if can_assets && (!assets.is_empty() || "edit focal point".contains(&query_lower)) {
        all_actions.push(SearchActionHit {
            id: "edit-focal-point".to_owned(),
            title: "Edit focal point…".to_owned(),
            subtitle: Some("Open Assets focal point editor".to_owned()),
            icon: "crosshair".to_owned(),
            shortcut: None,
            url: format!("{cp_prefix}/assets"),
        });
    }

    let mut sorted_cols: Vec<_> = graph
        .collections
        .values()
        .filter(|col| can_create_collection(&user, &user_roles, &col.handle))
        .collect();
    sorted_cols.sort_by(|a, b| a.title.cmp(&b.title));
    for (idx, col) in sorted_cols.into_iter().enumerate() {
        let singular = col.title.strip_suffix('s').unwrap_or(&col.title);
        all_actions.push(SearchActionHit {
            id: format!("create-{}", col.handle),
            title: format!("Create {singular}"),
            subtitle: Some(format!("New entry in {}", col.title)),
            icon: "plus".to_owned(),
            shortcut: (idx == 0).then(|| "⌘N".to_owned()),
            url: format!("{cp_prefix}/collections/{}/create", col.handle),
        });
    }

    let can_ai_inbox = crate::http::handlers::cp::entries::roles_allow_any(
        &user,
        &user_roles,
        crate::http::handlers::cp::ai_inbox::AI_INBOX_VIEW_PERMISSIONS,
        None,
    );
    if can_ai_inbox {
        all_actions.push(SearchActionHit {
            id: "open-ai-inbox".to_owned(),
            title: "Open AI / MCP Inbox".to_owned(),
            subtitle: Some("Review agent-authored drafts and tool calls".to_owned()),
            icon: "sparkles".to_owned(),
            shortcut: Some("G I".to_owned()),
            url: format!("{cp_prefix}/ai-inbox"),
        });
    }

    if can_blueprints {
        all_actions.push(SearchActionHit {
            id: "open-blueprints".to_owned(),
            title: "Open Blueprints".to_owned(),
            subtitle: Some("Manage YAML schemas and fieldsets".to_owned()),
            icon: "layers".to_owned(),
            shortcut: None,
            url: format!("{cp_prefix}/blueprints"),
        });
    }
    if can_settings {
        all_actions.push(SearchActionHit {
            id: "open-settings".to_owned(),
            title: "Open Settings".to_owned(),
            subtitle: Some("Site, brand, and validation settings".to_owned()),
            icon: "compass".to_owned(),
            shortcut: None,
            url: format!("{cp_prefix}/settings"),
        });
    }

    for action in all_actions {
        if actions.len() >= MAX_ACTION_HITS {
            break;
        }
        let matches_query = query_lower.is_empty()
            || action.title.to_ascii_lowercase().contains(&query_lower)
            || action
                .subtitle
                .as_deref()
                .is_some_and(|sub| sub.to_ascii_lowercase().contains(&query_lower))
            || action.id.starts_with("create-") && actions.len() < 2;
        if matches_query {
            actions.push(action);
        }
    }

    let took_ms = started.elapsed().as_secs_f64() * 1000.0;
    let payload = CpSearchResponse {
        query,
        mode: effective_mode.to_owned(),
        took_ms,
        entries,
        collections,
        blueprints,
        assets,
        actions,
    };

    let mut response = Json(payload).into_response();
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response.headers_mut().insert(
        X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}
