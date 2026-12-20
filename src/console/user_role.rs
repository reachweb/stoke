//! `stoke user:role [--user <EMAIL_OR_ID>] [--role <HANDLE>...] [--super|--no-super]` CLI command
//! (`R7.1` Wave 4).
//!
//! Assigns RBAC roles and/or super-admin privileges to a Control Panel user, using interactive
//! `console.search(...)` when `--user` is omitted and `console.multiselect(...)` when roles are
//! not specified on the command line.

use laravel::console::{Choice, Console, clap};
use laravel::db;
use laravel::model::{create, update};
use laravel::stream::TryStreamExt;
use serde_json::json;

use crate::models::{AuditLog, Role, User};

const MAX_SEARCH_RESULTS: usize = 25;

/// CLI command updating RBAC roles and super-admin privileges for a Control Panel user.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "user:role",
    alias = "stoke:user:role",
    about = "Update RBAC roles or super-admin status for a Control Panel user"
)]
pub struct UserRoleCommand {
    /// User email address or numeric ID. Omit to search interactively via `console.search`.
    #[arg(long)]
    pub user: Option<String>,

    /// RBAC role handle(s) to assign (replaces existing roles; may be repeated).
    #[arg(long = "role")]
    pub roles: Vec<String>,

    /// Remove all RBAC roles from the selected user.
    #[arg(long)]
    pub clear_roles: bool,

    /// Grant super-admin privileges.
    #[arg(long = "super", alias = "super-admin", conflicts_with = "no_super")]
    pub super_admin: bool,

    /// Revoke super-admin privileges.
    #[arg(long = "no-super", conflicts_with = "super_admin")]
    pub no_super: bool,

    /// Emit structured JSON output to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl UserRoleCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let user = match resolve_target_user(self.user.as_deref(), console).await? {
            Some(user) => user,
            None => return Ok(1),
        };

        let existing_roles = load_user_roles(user.id).await?;
        let existing_handles: Vec<String> = existing_roles.iter().map(|r| r.handle.clone()).collect();

        let update_super = if self.super_admin {
            Some(true)
        } else if self.no_super {
            Some(false)
        } else {
            None
        };

        let should_update_roles =
            self.clear_roles || !self.roles.is_empty() || update_super.is_none();

        let target_handles: Option<Vec<String>> = if !should_update_roles {
            None
        } else if self.clear_roles {
            Some(Vec::new())
        } else if !self.roles.is_empty() {
            Some(self.roles)
        } else {
            let available_roles = Role::query().order_by(Role::handle.asc()).get().await?;
            if available_roles.is_empty() {
                console.error("No RBAC roles exist in the database.");
                return Ok(1);
            }
            let choices: Vec<Choice<String>> = available_roles
                .iter()
                .map(|role| {
                    Choice::new(
                        role.handle.clone(),
                        format!("{} ({})", role.title, role.handle),
                    )
                })
                .collect();
            let picked = console
                .multiselect("Select RBAC roles", choices)
                .searchable()
                .default(existing_handles.clone())
                .await?;
            Some(picked)
        };

        let resolved_roles = if let Some(handles) = &target_handles {
            let mut resolved = Vec::with_capacity(handles.len());
            for handle in handles {
                let trimmed = handle.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Some(role) = Role::query()
                    .filter(Role::handle.eq(trimmed))
                    .first()
                    .await?
                else {
                    console.error(format!("Unknown RBAC role handle '{trimmed}'."));
                    return Ok(1);
                };
                if !resolved.iter().any(|r: &Role| r.id == role.id) {
                    resolved.push(role);
                }
            }
            Some(resolved)
        } else {
            None
        };

        let user_id = user.id;
        let mut user_for_tx = user.clone();
        let role_ids_for_tx: Option<Vec<i64>> = resolved_roles
            .as_ref()
            .map(|list| list.iter().map(|r| r.id).collect());

        let updated_user = db::transaction(async move |_tx| {
            if let Some(is_super) = update_super {
                update!(user_for_tx {
                    is_super_admin: is_super,
                })
                .await?;
            }

            if let Some(role_ids) = role_ids_for_tx {
                db::query!("DELETE FROM user_roles WHERE user_id = {user_id}")
                    .delete()
                    .await?;
                for rid in role_ids {
                    db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({user_id}, {rid})")
                        .insert()
                        .await?;
                }
            }

            Ok::<_, laravel::Error>(user_for_tx)
        })
        .await?;

        let final_handles: Vec<String> = match resolved_roles {
            Some(list) => list.into_iter().map(|r| r.handle).collect(),
            None => existing_handles,
        };

        let _ = create!(AuditLog {
            actor_type: "cli",
            actor_id: Some(updated_user.id.to_string()),
            transport: Some("cli".to_owned()),
            action: "cli.user.role.update",
            target_path: Some(format!("users/{}", updated_user.id)),
            diff_summary: Some(format!(
                "Updated user '{}' <{}> (is_super_admin={}, roles=[{}])",
                updated_user.name,
                updated_user.email,
                updated_user.is_super_admin,
                final_handles.join(", ")
            )),
            before_hash: None,
            after_hash: None,
            outcome: "ok",
            duration_ms: None,
        })
        .await;

        if self.json {
            let payload = serde_json::to_string_pretty(&json!({
                "id": updated_user.id,
                "name": updated_user.name,
                "email": updated_user.email,
                "is_super_admin": updated_user.is_super_admin,
                "roles": final_handles,
            }))
            .map_err(|err| std::io::Error::other(format!("failed to serialize user JSON: {err}")))?;
            console.line(payload);
        } else {
            console.info(format!(
                "Updated user '{}' <{}> (id={}, super_admin={}, roles=[{}]).",
                updated_user.name,
                updated_user.email,
                updated_user.id,
                updated_user.is_super_admin,
                final_handles.join(", "),
            ));
        }

        Ok(0)
    }
}

async fn resolve_target_user(
    raw_selector: Option<&str>,
    console: &mut Console,
) -> laravel::Result<Option<User>> {
    if let Some(raw) = raw_selector.map(str::trim).filter(|s| !s.is_empty()) {
        let user = if let Ok(id) = raw.parse::<i64>() {
            User::find(id).await?
        } else {
            let email = raw.to_ascii_lowercase();
            User::query().filter(User::email.eq(&email)).first().await?
        };
        if user.is_none() {
            console.error(format!("No user found matching '{raw}'."));
        }
        return Ok(user);
    }

    if !User::query().exists().await? {
        console.error("No users exist in the database. Create one first with `stoke user:create`.");
        return Ok(None);
    }

    let selected_id = console
        .search("Select a user", |query: String| async move {
            let matches = search_user_matches(&query).await?;
            Ok(matches
                .into_iter()
                .map(|(id, label)| Choice::new(id, label))
                .collect::<Vec<_>>())
        })
        .placeholder("Search by name or email...")
        .await?;

    let user = User::find(selected_id).await?;
    if user.is_none() {
        console.error(format!("User id={selected_id} no longer exists."));
    }
    Ok(user)
}

pub(crate) async fn search_user_matches(query: &str) -> laravel::Result<Vec<(i64, String)>> {
    let needle = query.trim().to_lowercase();
    let mut matches = Vec::new();
    let mut stream = User::query().chunk_by_id(200);

    while let Some(batch) = stream.try_next().await? {
        for user in batch {
            let matched = needle.is_empty()
                || user.name.to_lowercase().contains(&needle)
                || user.email.to_lowercase().contains(&needle)
                || user.id.to_string() == needle;
            if matched {
                matches.push((
                    user.id,
                    format!("{} <{}> (id={})", user.name, user.email, user.id),
                ));
                if matches.len() >= MAX_SEARCH_RESULTS {
                    return Ok(matches);
                }
            }
        }
    }

    Ok(matches)
}

async fn load_user_roles(user_id: i64) -> laravel::Result<Vec<Role>> {
    let Some(user) = User::query()
        .filter(User::id.eq(user_id))
        .with(User::roles)
        .first()
        .await?
    else {
        return Ok(Vec::new());
    };
    Ok(user.roles.to_vec())
}
