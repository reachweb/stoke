//! Control Panel Hierarchical Navigation Tree Builder Handlers (`T4.9`).
//!
//! Endpoints:
//! - `GET /cp/navigations` — Lists navigations (JSON) or redirects to the primary navigation (`main`)
//!   or renders the empty-state `Navigations/Edit` page when no navigations exist yet
//! - `GET /cp/navigations/{handle}` — Renders `Navigations/Edit` (Inertia) or returns the full
//!   `NavigationEditPayload` JSON (`Accept: application/json`)
//! - `PUT /cp/navigations/{handle}` — Validates RBAC, `SafePath` handle, URL protocol allowlist,
//!   entry site-isolation, `max_depth`, and ETag; atomically writes YAML and reloads `ContentStore`

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use indexmap::IndexMap;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::{Inertia, props};
use laravel::routing::Params;
use laravel::session::Session;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stoke_core::models::{NavNode, NavTree};
use stoke_core::schema::FieldValue;
use stoke_core::store::{ContentGraph, StoreError};
use ulid::Ulid;
use url::Url;

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::http::handlers::cp::entries::{
    ElementSummaryDto, build_element_summary, forbidden_response, json_no_store, load_user_roles,
    not_found_response, parse_query_map, read_json_payload, record_cp_audit, resolve_site,
    roles_allow_any,
};
use crate::models::{Role, User};
use crate::state::AppState;

const DEFAULT_NAV_MAX_DEPTH: usize = 3;
const MAX_NAV_DEPTH: usize = 32;
const MAX_NAV_NODES: usize = 500;
const MAX_NAV_NODE_DATA_KEYS: usize = 32;
const MAX_URL_LEN: usize = 2_048;

// ============================================================================
// DTOs (matching `resources/js/types/blueprint.ts`)
// ============================================================================

/// Recursive navigation node DTO rendered by `Navigations/Edit.tsx` (`T4.9`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NavItemDto {
    pub id: String,
    pub title: String,
    pub entry_id: Option<String>,
    pub url: Option<String>,
    pub target: Option<String>,
    pub resolved_path: String,
    pub is_external: bool,
    pub visible: bool,
    pub data: Map<String, Value>,
    pub children: Vec<NavItemDto>,
}

/// Summary item for the navigation switcher dropdown & `GET /cp/navigations` JSON list.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NavSummaryDto {
    pub handle: String,
    pub title: String,
    pub item_count: usize,
    pub edit_url: String,
}

/// Header metadata for the active navigation tree.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NavigationMetaDto {
    pub handle: String,
    pub title: String,
    pub site: String,
    pub max_depth: usize,
    pub source_path: String,
    pub file_name: String,
    pub etag: String,
    pub item_count: usize,
    pub updated_label: Option<String>,
    pub save_url: String,
}

/// Complete payload for `Navigations/Edit.tsx` and `GET /cp/navigations/{handle}` JSON API.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NavigationEditPayloadDto {
    pub navigation: NavigationMetaDto,
    pub tree: Vec<NavItemDto>,
    pub hydrated_entries: HashMap<String, ElementSummaryDto>,
    pub navigations: Vec<NavSummaryDto>,
    pub can_edit: bool,
}

// ============================================================================
// Request Payloads
// ============================================================================

const fn default_visible() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateNavigationPayload {
    #[serde(default)]
    title: Option<String>,
    #[serde(default, alias = "max_depth")]
    max_depth: Option<usize>,
    #[serde(default)]
    site: Option<String>,
    #[serde(default, alias = "expected_etag")]
    expected_etag: Option<String>,
    #[serde(default)]
    tree: Vec<IncomingNavNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IncomingNavNode {
    #[serde(default)]
    id: Option<String>,
    title: String,
    #[serde(default, alias = "entry_id")]
    entry_id: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default = "default_visible")]
    visible: bool,
    #[serde(default)]
    data: Map<String, Value>,
    #[serde(default)]
    children: Vec<IncomingNavNode>,
}

// ============================================================================
// Helpers (RBAC, URL Validation, DTO Conversion)
// ============================================================================

fn is_valid_snake_handle(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn can_view_navigation(user: &User, roles: &[Role], handle: Option<&str>) -> bool {
    roles_allow_any(
        user,
        roles,
        &["navigations.view", "navigations.edit", "navigations.manage"],
        handle,
    )
}

fn can_edit_navigation(user: &User, roles: &[Role], handle: Option<&str>) -> bool {
    roles_allow_any(user, roles, &["navigations.edit", "navigations.manage"], handle)
}

fn can_manage_navigations(user: &User, roles: &[Role]) -> bool {
    roles_allow_any(user, roles, &["navigations.manage"], None)
}

fn display_title_for_handle(handle: &str) -> String {
    let words: Vec<String> = handle
        .split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect();
    if words.is_empty() {
        "Navigation".to_owned()
    } else if words.len() == 1 && words[0].eq_ignore_ascii_case("main") {
        "Main Navigation".to_owned()
    } else {
        words.join(" ")
    }
}

/// Strictly validates navigation URLs to block XSS (`javascript:`, `data:`, `vbscript:`),
/// protocol-relative open redirects (`//evil.com`), backslashes, and control characters.
#[must_use]
pub(crate) fn is_safe_nav_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
        return false;
    }
    if trimmed.bytes().any(|b| b <= 0x1F || b == 0x7F) {
        return false;
    }
    if trimmed.starts_with('/') {
        return !trimmed.starts_with("//") && !trimmed.contains('\\');
    }
    if trimmed.starts_with('#') {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("mailto:") || lower.starts_with("tel:") {
        let rest = trimmed.split_once(':').map_or("", |(_, r)| r).trim();
        return !rest.is_empty();
    }
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return Url::parse(trimmed)
            .ok()
            .is_some_and(|parsed| matches!(parsed.scheme(), "http" | "https") && parsed.has_host());
    }
    false
}

fn is_external_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
}

fn list_site_navigations(graph: &ContentGraph, site: &str, cp_prefix: &str) -> Vec<NavSummaryDto> {
    let mut items: Vec<NavSummaryDto> = graph
        .navigations
        .iter()
        .filter(|((nav_site, _), _)| nav_site == site)
        .map(|((_, handle), nav)| NavSummaryDto {
            handle: handle.clone(),
            title: nav
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| display_title_for_handle(handle)),
            item_count: nav.node_count(),
            edit_url: format!("{cp_prefix}/navigations/{handle}"),
        })
        .collect();

    items.sort_by(|a, b| {
        let a_main = a.handle == "main";
        let b_main = b.handle == "main";
        b_main
            .cmp(&a_main)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.handle.cmp(&b.handle))
    });
    items
}

#[allow(clippy::too_many_arguments)]
fn convert_nav_node_to_dto(
    node: &NavNode,
    path_prefix: &str,
    graph: &ContentGraph,
    site: &str,
    cp_prefix: &str,
    user: &User,
    roles: &[Role],
    hydrated_entries: &mut HashMap<String, ElementSummaryDto>,
) -> NavItemDto {
    let id = node
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("nav_{path_prefix}"), str::to_owned);

    let mut resolved_path = node
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| "/".to_owned(), str::to_owned);
    let mut is_external = node
        .url
        .as_deref()
        .is_some_and(is_external_url);

    if let Some(entry_id) = node.entry_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && let Some(entry) = graph.entries_by_id.get(entry_id)
        && entry.site == site
        && roles_allow_any(
            user,
            roles,
            &["entries.view", "entries.edit", "entries.publish", "entries.create"],
            Some(&entry.collection),
        )
    {
        resolved_path = entry
            .uri
            .clone()
            .unwrap_or_else(|| format!("/{}", entry.slug.trim_start_matches('/')));
        is_external = false;

        if !hydrated_entries.contains_key(entry_id) {
            hydrated_entries.insert(
                entry_id.to_owned(),
                build_element_summary(graph, entry, cp_prefix),
            );
        }
    }

    let visible = !matches!(node.data.get("hidden"), Some(FieldValue::Bool(true)));
    let mut data_map = Map::new();
    for (k, v) in &node.data {
        if k == "hidden" {
            continue;
        }
        if let Ok(jv) = v.to_json_value() {
            data_map.insert(k.clone(), jv);
        }
    }

    let children = node
        .children
        .iter()
        .enumerate()
        .map(|(idx, child)| {
            let child_path = format!("{path_prefix}_{idx}");
            convert_nav_node_to_dto(
                child,
                &child_path,
                graph,
                site,
                cp_prefix,
                user,
                roles,
                hydrated_entries,
            )
        })
        .collect();

    NavItemDto {
        id,
        title: node.title.clone(),
        entry_id: node.entry_id.clone(),
        url: node.url.clone(),
        target: node.target.clone(),
        resolved_path,
        is_external,
        visible,
        data: data_map,
        children,
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_and_convert_nav_nodes(
    incoming: &[IncomingNavNode],
    graph: &ContentGraph,
    site: &str,
    depth: usize,
    max_depth: usize,
    total_nodes: &mut usize,
    seen_ids: &mut HashSet<String>,
    errors: &mut Vec<FieldError>,
) -> Vec<NavNode> {
    if depth >= max_depth && !incoming.is_empty() {
        errors.push(FieldError::new(
            "tree",
            format!("Navigation exceeds configured maximum nesting depth of {max_depth}."),
        ));
        return Vec::new();
    }

    let mut out = Vec::with_capacity(incoming.len());
    for (idx, node) in incoming.iter().enumerate() {
        *total_nodes += 1;
        if *total_nodes > MAX_NAV_NODES {
            errors.push(FieldError::new(
                "tree",
                format!("Navigation cannot contain more than {MAX_NAV_NODES} items."),
            ));
            return out;
        }

        let title = node.title.trim().to_owned();
        if title.is_empty() {
            errors.push(FieldError::new(
                format!("tree.{idx}.title"),
                "Every navigation item must have a non-empty title.",
            ));
            continue;
        }

        let id = match node.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(explicit) => {
                if explicit.len() > 128 || explicit.bytes().any(|b| b <= 0x1F || b == 0x7F) {
                    errors.push(FieldError::new(
                        format!("tree.{idx}.id"),
                        "Navigation item ID contains invalid characters.",
                    ));
                    continue;
                }
                if !seen_ids.insert(explicit.to_owned()) {
                    errors.push(FieldError::new(
                        format!("tree.{idx}.id"),
                        format!("Duplicate navigation item ID '{explicit}'."),
                    ));
                    continue;
                }
                Some(explicit.to_owned())
            }
            None => {
                let generated = Ulid::generate().to_string();
                seen_ids.insert(generated.clone());
                Some(generated)
            }
        };

        let entry_id = node
            .entry_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(eid) = entry_id.as_deref() {
            match graph.entries_by_id.get(eid) {
                Some(entry) if entry.site == site => {}
                Some(_) => {
                    errors.push(FieldError::new(
                        format!("tree.{idx}.entryId"),
                        format!("Entry '{eid}' does not belong to site '{site}'."),
                    ));
                    continue;
                }
                None => {
                    errors.push(FieldError::new(
                        format!("tree.{idx}.entryId"),
                        format!("Referenced entry '{eid}' was not found."),
                    ));
                    continue;
                }
            }
        }

        let url = node
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(raw_url) = url.as_deref()
            && !is_safe_nav_url(raw_url)
        {
            errors.push(FieldError::new(
                format!("tree.{idx}.url"),
                format!(
                    "Navigation item '{title}' has an unsafe URL. Use a relative /path, #anchor, or https://, http://, mailto:, tel: link."
                ),
            ));
            continue;
        }

        let target = node
            .target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(ref t) = target
            && !matches!(t.as_str(), "_blank" | "_self")
        {
            errors.push(FieldError::new(
                format!("tree.{idx}.target"),
                format!("Invalid link target '{t}'. Allowed values are '_blank' or '_self'."),
            ));
            continue;
        }

        if node.data.len() > MAX_NAV_NODE_DATA_KEYS {
            errors.push(FieldError::new(
                format!("tree.{idx}.data"),
                format!("Navigation item cannot exceed {MAX_NAV_NODE_DATA_KEYS} custom metadata fields."),
            ));
            continue;
        }

        let mut data_map = IndexMap::new();
        for (k, v) in &node.data {
            if k == "hidden" {
                continue;
            }
            match FieldValue::from_json_value(v) {
                Ok(fv) => {
                    data_map.insert(k.clone(), fv);
                }
                Err(err) => {
                    errors.push(FieldError::new(
                        format!("tree.{idx}.data.{k}"),
                        err.to_string(),
                    ));
                }
            }
        }
        if !node.visible {
            data_map.insert("hidden".to_owned(), FieldValue::Bool(true));
        }

        let children = validate_and_convert_nav_nodes(
            &node.children,
            graph,
            site,
            depth + 1,
            max_depth,
            total_nodes,
            seen_ids,
            errors,
        );

        out.push(NavNode {
            id,
            title,
            entry_id,
            url,
            target,
            data: data_map,
            children,
        });
    }
    out
}

fn build_navigation_payload(
    nav: Option<&NavTree>,
    handle: &str,
    site: &str,
    graph: &ContentGraph,
    cp_prefix: &str,
    user: &User,
    roles: &[Role],
) -> NavigationEditPayloadDto {
    let mut hydrated_entries = HashMap::new();
    let tree_dtos: Vec<NavItemDto> = nav
        .map(|n| {
            n.tree
                .iter()
                .enumerate()
                .map(|(idx, item)| {
                    convert_nav_node_to_dto(
                        item,
                        &idx.to_string(),
                        graph,
                        site,
                        cp_prefix,
                        user,
                        roles,
                        &mut hydrated_entries,
                    )
                })
                .collect()
        })
        .unwrap_or_default();

    let title = nav
        .and_then(|n| n.title.clone())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| display_title_for_handle(handle));
    let max_depth = nav.and_then(|n| n.max_depth).unwrap_or(DEFAULT_NAV_MAX_DEPTH);
    let source_path = nav.map_or_else(
        || format!("content/trees/navigations/{handle}.yaml"),
        |n| n.source_path.to_string_lossy().replace('\\', "/"),
    );
    let file_name = format!("{handle}.yaml");
    let etag = nav.map_or_else(String::new, |n| n.content_hash.clone());
    let item_count = nav.map_or(0, NavTree::node_count);
    let navigations = list_site_navigations(graph, site, cp_prefix);

    NavigationEditPayloadDto {
        navigation: NavigationMetaDto {
            handle: handle.to_owned(),
            title,
            site: site.to_owned(),
            max_depth,
            source_path,
            file_name,
            etag,
            item_count,
            updated_label: None,
            save_url: format!("{cp_prefix}/navigations/{handle}"),
        },
        tree: tree_dtos,
        hydrated_entries,
        navigations,
        can_edit: can_edit_navigation(user, roles, Some(handle)),
    }
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// `GET /cp/navigations` — JSON list of navigations, or redirect to primary navigation (`main`) (`T4.9`).
pub async fn index(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let roles = load_user_roles(&user).await;
    if !can_view_navigation(&user, &roles, None) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "navigations.view",
            None,
            "Navigations",
            "view navigations",
            Some("navigations"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let params = parse_query_map(&request);
    let site = resolve_site(&state, &session, params.get("site").map(String::as_str));
    let navigations = list_site_navigations(&graph, &site, cp_prefix);

    if crate::http::handlers::cp::entries::wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "site": site,
                "navigations": navigations,
            }),
        ));
    }

    if let Some(first) = navigations.first() {
        return Ok(Redirect::to(first.edit_url.clone()).into_response());
    }

    // No navigations configured yet: render `Navigations/Edit` empty state for `main`.
    let payload = build_navigation_payload(None, "main", &site, &graph, cp_prefix, &user, &roles);
    Ok(render_cp(
        "Navigations/Edit",
        props! {
            navigation => payload.navigation,
            tree => payload.tree,
            hydratedEntries => payload.hydrated_entries,
            navigations => payload.navigations,
            canEdit => payload.can_edit,
        },
    )
    .into_response())
}

/// `GET /cp/navigations/{handle}` — Hierarchical Navigation Builder page or JSON payload (`T4.9`).
pub async fn edit(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    if !is_valid_snake_handle(&handle) {
        return Ok(not_found_response(
            &request,
            &format!("Navigation '{handle}' not found."),
        ));
    }

    let roles = load_user_roles(&user).await;
    if !can_view_navigation(&user, &roles, Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "navigations.view",
            Some(&handle),
            "Navigations",
            &format!("view navigation '{handle}'"),
            Some("navigations"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let params = parse_query_map(&request);
    let site = resolve_site(&state, &session, params.get("site").map(String::as_str));

    let Some(nav) = graph.navigations.get(&(site.clone(), handle.clone())) else {
        return Ok(not_found_response(
            &request,
            &format!("Navigation '{handle}' not found for site '{site}'."),
        ));
    };

    let payload =
        build_navigation_payload(Some(nav), &handle, &site, &graph, cp_prefix, &user, &roles);

    if crate::http::handlers::cp::entries::wants_json_api(&request) {
        return Ok(json_no_store(StatusCode::OK, payload));
    }

    Ok(render_cp(
        "Navigations/Edit",
        props! {
            navigation => payload.navigation,
            tree => payload.tree,
            hydratedEntries => payload.hydrated_entries,
            navigations => payload.navigations,
            canEdit => payload.can_edit,
        },
    )
    .into_response())
}

/// `PUT /cp/navigations/{handle}` — Validate and persist hierarchical navigation YAML (`T4.9`).
pub async fn update(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    if !is_valid_snake_handle(&handle) {
        return Err(to_invalid_input(
            &[FieldError::new(
                "handle",
                format!("Invalid navigation handle '{handle}'. Use lowercase letters, numbers, and underscores."),
            )],
            None,
        )
        .into());
    }

    let roles = load_user_roles(&user).await;
    if !can_edit_navigation(&user, &roles, Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "navigations.edit",
            Some(&handle),
            "Navigations",
            &format!("edit navigation '{handle}'"),
            Some("navigations"),
        )
        .await);
    }

    let payload: UpdateNavigationPayload = read_json_payload(&mut request).await?;
    let site = if let Some(req_site) = payload
        .site
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !state
            .content_store
            .config()
            .sites
            .iter()
            .any(|s| s.handle == req_site)
        {
            return Err(to_invalid_input(
                &[FieldError::new("site", format!("Unknown site '{req_site}'."))],
                None,
            )
            .into());
        }
        req_site.to_owned()
    } else {
        resolve_site(&state, &session, None)
    };

    let graph = state.content_store.load();
    let existing = graph.navigations.get(&(site.clone(), handle.clone()));

    // Fail closed against arbitrary new navigation file creation by non-managers:
    // creating a brand-new handle requires `navigations.manage` (except bootstrapping `"main"`
    // when the site currently has no navigations).
    if existing.is_none() {
        let site_has_navs = graph
            .navigations
            .keys()
            .any(|(nav_site, _)| nav_site == &site);
        let allow_bootstrap_main = handle == "main" && !site_has_navs;
        if !allow_bootstrap_main && !can_manage_navigations(&user, &roles) {
            return Ok(not_found_response(
                &request,
                &format!("Navigation '{handle}' not found for site '{site}'."),
            ));
        }
    }

    // Respect configured `max_depth` on existing navigations so clients cannot spoof a deeper cap.
    let (enforced_max_depth, persisted_max_depth) = match existing.and_then(|n| n.max_depth) {
        Some(configured) => {
            if let Some(requested) = payload.max_depth
                && (requested == 0 || requested > MAX_NAV_DEPTH)
            {
                return Err(to_invalid_input(
                    &[FieldError::new(
                        "maxDepth",
                        format!("Max depth must be between 1 and {MAX_NAV_DEPTH}."),
                    )],
                    None,
                )
                .into());
            }
            (configured, Some(configured))
        }
        None => match payload.max_depth {
            Some(requested) if (1..=MAX_NAV_DEPTH).contains(&requested) => {
                (requested, Some(requested))
            }
            Some(_) => {
                return Err(to_invalid_input(
                    &[FieldError::new(
                        "maxDepth",
                        format!("Max depth must be between 1 and {MAX_NAV_DEPTH}."),
                    )],
                    None,
                )
                .into());
            }
            None => (MAX_NAV_DEPTH, None),
        },
    };

    let mut total_nodes = 0usize;
    let mut seen_ids = HashSet::new();
    let mut errors = Vec::new();
    let converted_tree = validate_and_convert_nav_nodes(
        &payload.tree,
        &graph,
        &site,
        0,
        enforced_max_depth,
        &mut total_nodes,
        &mut seen_ids,
        &mut errors,
    );
    if !errors.is_empty() {
        return Err(to_invalid_input(&errors, None).into());
    }

    let title = payload
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| existing.and_then(|n| n.title.clone()))
        .or_else(|| Some(display_title_for_handle(&handle)));

    let before_hash = existing.map(|n| n.content_hash.clone());
    let candidate = NavTree {
        handle: handle.clone(),
        site: site.clone(),
        title: title.clone(),
        max_depth: persisted_max_depth,
        tree: converted_tree,
        source_path: PathBuf::new(),
        content_hash: String::new(),
    };

    let expected_etag = payload
        .expected_etag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let saved = match state
        .content_store
        .save_navigation(candidate, expected_etag)
        .await
    {
        Ok(nav) => nav,
        Err(StoreError::EtagMismatch { expected, actual }) => {
            if crate::http::handlers::cp::entries::wants_json_api(&request) {
                return Ok(json_no_store(
                    StatusCode::CONFLICT,
                    json!({
                        "error": "etag_mismatch",
                        "expected": expected,
                        "actual": actual,
                        "message": "This navigation was modified elsewhere. Reload to inspect the latest version.",
                    }),
                ));
            }
            return Err(to_invalid_input(
                &[FieldError::new(
                    "etag",
                    "This navigation was modified elsewhere. Reload before saving.",
                )],
                None,
            )
            .into());
        }
        Err(StoreError::InvalidInput { message }) => {
            return Err(to_invalid_input(&[FieldError::new("tree", message)], None).into());
        }
        Err(err) => return Err(std::io::Error::other(err.to_string()).into()),
    };

    let source_path = saved.source_path.to_string_lossy().replace('\\', "/");
    let display_title = title.unwrap_or_else(|| display_title_for_handle(&handle));
    record_cp_audit(
        &user,
        "cp.navigations.update",
        Some(source_path.clone()),
        Some(format!(
            "Saved navigation '{display_title}' ({total_nodes} items, site '{site}')"
        )),
        before_hash,
        Some(saved.content_hash.clone()),
    )
    .await;

    if crate::http::handlers::cp::entries::wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "etag": saved.content_hash,
                "sourcePath": source_path,
                "nodeCount": total_nodes,
                "message": format!("Saved \"{display_title}\"."),
            }),
        ));
    }

    inertia.flash("success", format!("Saved \"{display_title}\"."));
    Ok(Redirect::to(format!("{cp_prefix}/navigations/{handle}")).into_response())
}
