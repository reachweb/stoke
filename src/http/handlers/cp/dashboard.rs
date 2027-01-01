//! Control Panel Home Dashboard & guarded system placeholder routes (`T4.2`, `T4.3`).

use std::sync::Arc;

use chrono::{DateTime, Timelike, Utc};
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::inertia::{self, Page, props};
use laravel::session::Session;
use serde::Serialize;
use stoke_core::schema::EntryStatus;
use stoke_core::validation::DiagnosticCategory;
use stoke_templates::ProjectValidator;

use crate::compat::inertia::render_cp;
use crate::http::handlers::cp::ai_inbox::AI_INBOX_VIEW_PERMISSIONS;
use crate::http::handlers::cp::entries::{load_user_roles, roles_allow_any};
use crate::http::handlers::cp::git::GIT_VIEW_PERMISSIONS;
use crate::http::handlers::cp::shared::{ACTIVE_SITE_SESSION_KEY, initials_for_name};
use crate::models::{EditorialReview, User};
use crate::state::AppState;

/// Entry row displayed in `Continue writing` and `Recently published` on the Home overview.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardEntryItem {
    pub id: String,
    pub title: String,
    pub collection: String,
    pub collection_title: String,
    pub status: String,
    pub author_name: Option<String>,
    pub author_initials: Option<String>,
    pub updated_label: String,
    pub url: String,
}

/// Pending editorial or AI/MCP review item in `Waiting for you`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardReviewItem {
    pub id: i64,
    pub entry_id: String,
    pub title: String,
    pub collection_title: String,
    pub is_mcp: bool,
    pub mcp_label: Option<String>,
    pub actor_summary: String,
    pub updated_label: String,
    pub url: String,
}

/// Project validation health strip summary.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardHealthSummary {
    pub errors: usize,
    pub warnings: usize,
    pub broken_links: usize,
    pub branch: String,
    pub checked_label: String,
}

/// Quick-create button descriptor.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardQuickCreateItem {
    pub handle: String,
    pub label: String,
    pub icon: &'static str,
    pub url: String,
}

fn format_relative_time(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let delta = now.signed_duration_since(ts);
    let secs = delta.num_seconds();
    if secs < 60 {
        return "Just now".to_owned();
    }
    let mins = delta.num_minutes();
    if mins < 60 {
        return format!("{mins} min ago");
    }
    let hours = delta.num_hours();
    if hours < 24 {
        return format!("{hours} h ago");
    }
    let days = delta.num_days();
    if days == 1 {
        return "Yesterday".to_owned();
    }
    if days < 7 {
        return format!("{days} days ago");
    }
    ts.format("%b %d").to_string()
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

fn entry_title(entry: &stoke_core::models::Entry) -> String {
    entry
        .data
        .get("title")
        .and_then(|v| match v {
            stoke_core::schema::FieldValue::String(s) if !s.trim().is_empty() => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_else(|| entry.slug.clone())
}

/// `GET /cp` — Control Panel Home overview matching Paraframe `frame:tviegys4kj`.
pub async fn index(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
) -> laravel::Result<Page> {
    let now = Utc::now();
    let config = state.content_store.config();
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let active_site = session
        .get::<String>(ACTIVE_SITE_SESSION_KEY)
        .filter(|handle| config.sites.iter().any(|s| s.handle == *handle))
        .unwrap_or_else(|| {
            config
                .default_site()
                .map_or_else(|| "default".to_owned(), |s| s.handle.clone())
        });

    let graph = state.content_store.load();
    let roles = load_user_roles(&user).await;

    // Entry content visibility strictly requires `entries.*` permissions (matching `cp/entries.rs`,
    // `cp/search.rs`, and `cp/shared.rs` — never leaking draft/published entries to schema-only
    // roles such as `blueprints.manage`, `collections.manage`, or `settings.manage`).
    let can_view_collection = |handle: &str| {
        roles_allow_any(
            &user,
            &roles,
            &[
                "entries.view",
                "entries.edit",
                "entries.publish",
                "entries.create",
            ],
            Some(handle),
        )
    };
    let can_create_in_collection = |handle: &str| {
        roles_allow_any(&user, &roles, &["entries.create", "entries.edit"], Some(handle))
    };
    let can_view_ai_inbox = roles_allow_any(&user, &roles, AI_INBOX_VIEW_PERMISSIONS, None);
    let can_view_git = roles_allow_any(&user, &roles, GIT_VIEW_PERMISSIONS, None);
    let can_view_health = roles_allow_any(
        &user,
        &roles,
        &["settings.manage", "blueprints.manage", "collections.manage"],
        None,
    ) || can_view_git;

    // Quick-create actions for top 3 collections the user can actually create entries in.
    let mut collections: Vec<_> = graph
        .collections
        .values()
        .filter(|col| can_create_in_collection(&col.handle))
        .collect();
    collections.sort_by(|a, b| a.title.cmp(&b.title));
    let quick_create: Vec<DashboardQuickCreateItem> = collections
        .iter()
        .take(3)
        .map(|col| {
            let icon = match col.handle.as_str() {
                "articles" => "article",
                "pages" => "page",
                "changelog" => "changelog",
                _ => "default",
            };
            let label = if col.handle == "changelog" {
                "Changelog entry".to_owned()
            } else {
                col.title
                    .strip_suffix('s')
                    .unwrap_or(&col.title)
                    .to_owned()
            };
            DashboardQuickCreateItem {
                handle: col.handle.clone(),
                label,
                icon,
                url: format!("{cp_prefix}/collections/{}/create", col.handle),
            }
        })
        .collect();

    // Recent entries (Continue writing) and recently published entries for active site,
    // strictly filtered to collections the authenticated user is permitted to view.
    let mut site_entries: Vec<_> = graph
        .entries_by_id
        .values()
        .filter(|e| e.site == active_site && can_view_collection(&e.collection))
        .collect();
    site_entries.sort_by_key(|a| std::cmp::Reverse(a.updated_at));

    let continue_writing: Vec<DashboardEntryItem> = site_entries
        .iter()
        .take(4)
        .map(|entry| {
            let col_title = graph
                .collections
                .get(&entry.collection)
                .map_or_else(|| entry.collection.clone(), |c| c.title.clone());
            DashboardEntryItem {
                id: entry.id.clone(),
                title: entry_title(entry),
                collection: entry.collection.clone(),
                collection_title: col_title,
                status: status_slug(entry.status).to_owned(),
                author_name: entry.updated_by.clone(),
                author_initials: entry.updated_by.as_deref().map(initials_for_name),
                updated_label: format_relative_time(entry.updated_at, now),
                url: format!("{cp_prefix}/collections/{}/entries/{}", entry.collection, entry.id),
            }
        })
        .collect();

    let mut published_entries: Vec<_> = site_entries
        .iter()
        .copied()
        .filter(|e| e.status == EntryStatus::Published)
        .collect();
    published_entries.sort_by(|a, b| {
        b.published_at
            .unwrap_or(b.updated_at)
            .cmp(&a.published_at.unwrap_or(a.updated_at))
    });

    let recently_published: Vec<DashboardEntryItem> = published_entries
        .iter()
        .take(4)
        .map(|entry| {
            let col_title = graph
                .collections
                .get(&entry.collection)
                .map_or_else(|| entry.collection.clone(), |c| c.title.clone());
            let author = entry
                .updated_by
                .clone()
                .unwrap_or_else(|| user.name.clone());
            let ts = entry.published_at.unwrap_or(entry.updated_at);
            DashboardEntryItem {
                id: entry.id.clone(),
                title: entry_title(entry),
                collection: entry.collection.clone(),
                collection_title: col_title,
                status: "published".to_owned(),
                author_initials: Some(initials_for_name(&author)),
                author_name: Some(author),
                updated_label: ts.format("%b %d").to_string(),
                url: format!("{cp_prefix}/collections/{}/entries/{}", entry.collection, entry.id),
            }
        })
        .collect();

    // Waiting for review: push collection RBAC and AI Inbox gating into SQL BEFORE `.limit(24)`
    // so restricted-collection reviews cannot crowd out permitted collection reviews.
    let permitted_review_collections: Vec<String> = graph
        .collections
        .keys()
        .filter(|h| can_view_collection(h))
        .cloned()
        .collect();
    let reviews = if permitted_review_collections.is_empty() {
        Vec::new()
    } else {
        let mut query = EditorialReview::query()
            .filter(EditorialReview::status.eq("in_review"))
            .filter(EditorialReview::site.eq(&active_site))
            .filter(EditorialReview::collection.is_in(permitted_review_collections));
        if !can_view_ai_inbox {
            query = query.filter(EditorialReview::author_id.is_not_null());
        }
        query
            .order_by(EditorialReview::created_at.desc())
            .limit(24)
            .get()
            .await
            .unwrap_or_default()
    };

    let mut waiting_for_review: Vec<DashboardReviewItem> = Vec::new();
    for review in &reviews {
        if waiting_for_review.len() >= 6 {
            break;
        }
        if !can_view_collection(&review.collection) {
            continue;
        }
        let is_mcp = review.author_id.is_none();
        if is_mcp && !can_view_ai_inbox {
            continue;
        }
        let entry = graph.entries_by_id.get(&review.entry_id);
        let title = entry
            .map(|e| entry_title(e))
            .unwrap_or_else(|| review.entry_id.clone());
        let col_title = graph
            .collections
            .get(&review.collection)
            .map_or_else(|| review.collection.clone(), |c| c.title.clone());
        let actor_summary = if is_mcp {
            format!("{col_title} · drafted by an agent via MCP")
        } else {
            format!("{col_title} · submitted for review")
        };
        let created_chrono = crate::compat::workflow::jiff_to_chrono(review.created_at)
            .unwrap_or(now);
        waiting_for_review.push(DashboardReviewItem {
            id: review.id,
            entry_id: review.entry_id.clone(),
            title,
            collection_title: col_title,
            is_mcp,
            mcp_label: is_mcp.then(|| "MCP Draft".to_owned()),
            actor_summary,
            updated_label: format_relative_time(created_chrono, now),
            url: if is_mcp {
                format!("{cp_prefix}/ai-inbox")
            } else {
                format!("{cp_prefix}/collections/{}/entries/{}", review.collection, review.entry_id)
            },
        });
    }

    // Also include any flat-file entries in `InReview` status not already in SQL `editorial_reviews`.
    for (idx, entry) in site_entries
        .iter()
        .filter(|e| e.status == EntryStatus::InReview)
        .enumerate()
    {
        if waiting_for_review.len() >= 6 {
            break;
        }
        if waiting_for_review.iter().any(|r| r.entry_id == entry.id) {
            continue;
        }
        let col_title = graph
            .collections
            .get(&entry.collection)
            .map_or_else(|| entry.collection.clone(), |c| c.title.clone());
        let author = entry
            .updated_by
            .clone()
            .unwrap_or_else(|| "Editorial".to_owned());
        waiting_for_review.push(DashboardReviewItem {
            id: -(i64::try_from(idx + 1).unwrap_or(1)),
            entry_id: entry.id.clone(),
            title: entry_title(entry),
            collection_title: col_title.clone(),
            is_mcp: false,
            mcp_label: None,
            actor_summary: format!("{author} · {col_title}"),
            updated_label: format_relative_time(entry.updated_at, now),
            url: format!("{cp_prefix}/collections/{}/entries/{}", entry.collection, entry.id),
        });
    }

    // Defer project validation off the initial render and onto Tokio's blocking pool so
    // `GET /cp` responds immediately without starving async worker threads. Gate project-wide
    // validation and Git branch metadata behind settings/schema/git view permissions.
    let store_for_health = Arc::clone(&state.content_store);
    let templates_for_health = Arc::clone(&state.templates);
    let branch_for_health = if can_view_git {
        state.content_store.config().git.branch.clone()
    } else {
        String::new()
    };
    let health = inertia::defer(async move || -> DashboardHealthSummary {
        if !can_view_health {
            return DashboardHealthSummary {
                errors: 0,
                warnings: 0,
                broken_links: 0,
                branch: String::new(),
                checked_label: "restricted".to_owned(),
            };
        }
        match tokio::task::spawn_blocking(move || {
            ProjectValidator::validate_all(&store_for_health, &templates_for_health, None)
        })
        .await
        {
            Ok(report) => {
                let broken_links = report
                    .diagnostics
                    .iter()
                    .filter(|d| d.category == DiagnosticCategory::Link)
                    .count();
                DashboardHealthSummary {
                    errors: report.error_count,
                    warnings: report.warning_count,
                    broken_links,
                    branch: branch_for_health,
                    checked_label: "just now".to_owned(),
                }
            }
            Err(err) => {
                tracing::warn!(
                    target: "stoke::dashboard",
                    error = %err,
                    "deferred dashboard validation task failed"
                );
                DashboardHealthSummary {
                    errors: 0,
                    warnings: 0,
                    broken_links: 0,
                    branch: branch_for_health,
                    checked_label: "unavailable".to_owned(),
                }
            }
        }
    });

    let first_name = user
        .name
        .split_whitespace()
        .next()
        .unwrap_or(&user.name);
    let salutation = match now.hour() {
        0..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    };
    let greeting = format!("{salutation}, {first_name}");
    let date_label = now.format("%A, %B %d").to_string().to_uppercase();

    Ok(render_cp(
        "Dashboard",
        props! {
            greeting,
            dateLabel => date_label,
            quickCreate => quick_create,
            health => health,
            continueWriting => continue_writing,
            recentlyPublished => recently_published,
            waitingForReview => waiting_for_review,
            version => env!("CARGO_PKG_VERSION"),
            environment => laravel::config().app.env.to_string(),
        },
    ))
}
