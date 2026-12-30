//! Fail-closed Laravel Reverb private & presence broadcast channel authorization (`T5.1`).
//!
//! Mounted at `POST /broadcasting/auth` via `routing.channels(routes::channels::routes)` inside the
//! `web` middleware group (enforcing session auth, `PreventRequestForgery` CSRF, and
//! `Cache-Control: no-store, private`).
//!
//! Channel authorization matrix (`R5.1` §1.2):
//! - `private-cp.preview.{token}`: requires `Authenticated<User>`, active non-expired
//!   [`PreviewOverlay`](crate::state::PreviewOverlay) explicitly owned by `user.id`, plus live
//!   collection RBAC re-check when bound to a collection.
//! - `private-cp.collection.{handle}`: requires `Authenticated<User>`, an existing collection
//!   `handle`, and at least one of `entries.{view,edit,create,publish}` scoped to `handle`.
//! - `private-cp.ai.inbox`: requires `Authenticated<User>` with super-admin status or an explicit
//!   AI/MCP/review/settings/global-publish permission (`ai.{view,manage}`, `mcp.{view,manage}`,
//!   `reviews.{view,approve,manage}`, `settings.manage`, or unscoped `entries.publish`).
//! - `private-cp.ai.task.{task_id}`: requires `Authenticated<User>` who owns the durable
//!   [`AiEditorialTaskWorkflow`](crate::workflows::AiEditorialTaskWorkflow) run (`owner_user_id == user.id`),
//!   or is a super-admin / holds `ai.manage` or `settings.manage`.
//! - `presence-cp.entry.{collection}.{id}`: requires `Authenticated<User>`, an existing entry `id`
//!   belonging to `collection`, and collection read/edit access; returns a sanitized
//!   [`PresenceMemberInfo`] containing only `{ id, name, email, initials }`.

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::broadcast::{Channels, Member};
use laravel::container::Inject;
use laravel::routing::Params;
use laravel::session::Session;
use serde::Serialize;

use crate::http::handlers::cp::git::GIT_VIEW_PERMISSIONS;
use crate::http::handlers::cp::shared::initials_for_name;
use crate::models::{Role, User};
use crate::state::{AppState, is_valid_preview_channel_token};
use crate::workflows::load_authorized_task_run;

/// Maximum combined byte length of `{collection}` + `{id}` for `presence-cp.entry.{collection}.{id}`
/// so wire channel names never exceed Reverb's `164`-char `MAX_CHANNEL_NAME` ceiling.
const MAX_PRESENCE_PAIR_LEN: usize = 140;

/// Collection permissions granting read/authoring visibility to collection and entry channels.
const COLLECTION_ACCESS_PERMISSIONS: &[&str] = &[
    "entries.view",
    "entries.edit",
    "entries.create",
    "entries.publish",
];

/// Global/editorial permissions authorizing subscription to `private-cp.ai.inbox`.
const AI_INBOX_PERMISSIONS: &[&str] = &[
    "ai.view",
    "ai.manage",
    "mcp.view",
    "mcp.manage",
    "reviews.view",
    "reviews.approve",
    "reviews.manage",
    "settings.manage",
    "entries.publish",
];

/// Permissions authorizing subscription to `private-cp.forms`.
const FORMS_ACCESS_PERMISSIONS: &[&str] = &[
    "forms.view",
    "forms.manage",
    "submissions.view",
    "submissions.manage",
    "submissions.export",
    "submissions.delete",
];

/// Permissions authorizing subscription to `private-cp.forms.{handle}` live submission updates.
const FORM_SUBMISSIONS_CHANNEL_PERMISSIONS: &[&str] = &[
    "submissions.view",
    "submissions.manage",
    "submissions.export",
    "submissions.delete",
];

/// Sanitized user payload exposed to co-editors on presence channels (`cp.entry.{collection}.{id}`).
///
/// Explicitly omits `password`, `remember_token`, `is_super_admin`, roles, and permissions so
/// presence rosters leak zero credentials or privilege metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceMemberInfo {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub initials: String,
}

/// Registers all Stoke Control Panel private and presence Reverb channels.
pub fn routes(channel: &mut Channels) {
    channel.private("cp.preview.{token}", authorize_preview);
    channel.private("cp.collection.{handle}", authorize_collection);
    channel.private("cp.ai.inbox", authorize_ai_inbox);
    channel.private("cp.ai.task.{task_id}", authorize_ai_task);
    channel.private("cp.git", authorize_git);
    channel.private("cp.forms", authorize_forms_global);
    channel.private("cp.forms.{handle}", authorize_form_handle);
    channel.presence("cp.entry.{collection}.{id}", authorize_entry_presence);
}

async fn load_user_roles(user: &User) -> laravel::Result<Vec<Role>> {
    if let Some(loaded) = user.roles.try_loaded() {
        return Ok(loaded.to_vec());
    }
    user.roles().get().await
}

fn roles_allow_any(user: &User, roles: &[Role], permissions: &[&str], scope: Option<&str>) -> bool {
    if user.is_super_admin {
        return true;
    }
    roles.iter().any(|role| {
        role.permissions_iter().any(|granted| {
            permissions
                .iter()
                .any(|requested| User::permission_matches(granted, requested, scope))
        })
    })
}

async fn user_can_access_collection(user: &User, handle: &str) -> laravel::Result<bool> {
    if user.is_super_admin {
        return Ok(true);
    }
    let roles = load_user_roles(user).await?;
    Ok(roles_allow_any(
        user,
        &roles,
        COLLECTION_ACCESS_PERMISSIONS,
        Some(handle),
    ))
}

async fn user_has_any_entry_access(user: &User, collections: &[String]) -> laravel::Result<bool> {
    if user.is_super_admin {
        return Ok(true);
    }
    let roles = load_user_roles(user).await?;
    if roles_allow_any(user, &roles, COLLECTION_ACCESS_PERMISSIONS, None) {
        return Ok(true);
    }
    Ok(collections
        .iter()
        .any(|handle| roles_allow_any(user, &roles, COLLECTION_ACCESS_PERMISSIONS, Some(handle))))
}

/// Authorizes `private-cp.preview.{token}` strictly for the authenticated user (and session,
/// when session-bound) who minted the active, non-expired preview token, plus live collection
/// RBAC re-verification.
async fn authorize_preview(
    Params(token): Params<String>,
    Authenticated(user): Authenticated<User>,
    session: Session,
    state: Inject<AppState>,
) -> laravel::Result<bool> {
    if !is_valid_preview_channel_token(&token) {
        return Ok(false);
    }

    let session_id = session.id();
    let Some(overlay) = state.preview_store.authorize_owner(
        &token,
        user.id,
        Some(session_id.as_str()),
        Utc::now(),
    ) else {
        return Ok(false);
    };

    // Fail closed if an overlay declares a collection that contradicts its embedded entry.
    if let (Some(col), Some(entry)) = (overlay.collection.as_deref(), overlay.entry.as_ref())
        && col != entry.collection
    {
        return Ok(false);
    }

    let graph = state.content_store.load();
    let scoped_collection = overlay
        .collection
        .as_deref()
        .or_else(|| overlay.entry.as_ref().map(|entry| entry.collection.as_str()));

    if let Some(collection) = scoped_collection {
        if !graph.collections.contains_key(collection) {
            return Ok(false);
        }
        return user_can_access_collection(&user, collection).await;
    }

    let collection_handles: Vec<String> = graph.collections.keys().cloned().collect();
    user_has_any_entry_access(&user, &collection_handles).await
}

/// Authorizes `private-cp.collection.{handle}` for authenticated users permitted to view or edit
/// entries in an existing collection `handle`.
async fn authorize_collection(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
) -> laravel::Result<bool> {
    if handle.is_empty() || handle.len() > 128 {
        return Ok(false);
    }
    let exists = state.content_store.load().collections.contains_key(&handle);
    if !exists {
        return Ok(false);
    }
    user_can_access_collection(&user, &handle).await
}

/// Authorizes `private-cp.ai.inbox` for super-admins and editors/operators with explicit AI/MCP,
/// review, settings, or unscoped publish permissions.
async fn authorize_ai_inbox(Authenticated(user): Authenticated<User>) -> laravel::Result<bool> {
    if user.is_super_admin {
        return Ok(true);
    }
    let roles = load_user_roles(&user).await?;
    Ok(roles_allow_any(&user, &roles, AI_INBOX_PERMISSIONS, None))
}

/// Authorizes `private-cp.ai.task.{task_id}` strictly to the owning Control Panel user of the
/// durable [`AiEditorialTaskWorkflow`](crate::workflows::AiEditorialTaskWorkflow) run or an
/// AI/super administrator (`is_super_admin`, `ai.manage`, `settings.manage`).
async fn authorize_ai_task(
    Params(task_id): Params<String>,
    Authenticated(user): Authenticated<User>,
) -> laravel::Result<bool> {
    Ok(load_authorized_task_run(&task_id, &user).await?.is_some())
}

/// Authorizes `private-cp.git` strictly for authenticated Control Panel users who hold at least
/// one Git view/commit/push/manage or settings permission (fail-closed).
async fn authorize_git(Authenticated(user): Authenticated<User>) -> laravel::Result<bool> {
    if user.is_super_admin {
        return Ok(true);
    }
    let roles = load_user_roles(&user).await?;
    Ok(roles_allow_any(&user, &roles, GIT_VIEW_PERMISSIONS, None))
}

/// Authorizes `private-cp.forms` for authenticated Control Panel users permitted to view/manage
/// at least one form or submission inbox (fail-closed).
async fn authorize_forms_global(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
) -> laravel::Result<bool> {
    if user.is_super_admin {
        return Ok(true);
    }
    let roles = load_user_roles(&user).await?;
    if roles_allow_any(&user, &roles, FORMS_ACCESS_PERMISSIONS, None) {
        return Ok(true);
    }
    let form_handles: Vec<String> = state.content_store.load().forms.keys().cloned().collect();
    Ok(form_handles
        .iter()
        .any(|handle| roles_allow_any(&user, &roles, FORMS_ACCESS_PERMISSIONS, Some(handle))))
}

/// Authorizes `private-cp.forms.{handle}` strictly when form `handle` exists and the user holds
/// forms or submissions permissions scoped to `handle` (fail-closed).
async fn authorize_form_handle(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
) -> laravel::Result<bool> {
    if handle.is_empty() || handle.len() > 128 {
        return Ok(false);
    }
    if !state.content_store.load().forms.contains_key(&handle) {
        return Ok(false);
    }
    if user.is_super_admin {
        return Ok(true);
    }
    let roles = load_user_roles(&user).await?;
    Ok(roles_allow_any(
        &user,
        &roles,
        FORM_SUBMISSIONS_CHANNEL_PERMISSIONS,
        Some(&handle),
    ))
}

/// Authorizes `presence-cp.entry.{collection}.{id}` for authenticated users permitted to access an
/// existing entry inside `collection`, returning a safe non-sensitive [`Member`] summary.
async fn authorize_entry_presence(
    Params((collection, id)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
) -> laravel::Result<Option<Member>> {
    if collection.is_empty()
        || id.is_empty()
        || collection.len().saturating_add(id.len()) > MAX_PRESENCE_PAIR_LEN
    {
        return Ok(None);
    }

    let entry_exists_in_collection = {
        let graph = state.content_store.load();
        graph.collections.contains_key(&collection)
            && graph
                .entries_by_id
                .get(&id)
                .is_some_and(|entry| entry.collection == collection)
    };
    if !entry_exists_in_collection {
        return Ok(None);
    }

    if !user_can_access_collection(&user, &collection).await? {
        return Ok(None);
    }

    let member = Member::new(
        user.id.to_string(),
        PresenceMemberInfo {
            id: user.id,
            name: user.name.clone(),
            email: user.email.clone(),
            initials: initials_for_name(&user.name),
        },
    )?;

    Ok(Some(member))
}
