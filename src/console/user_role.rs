//! `stoke user:role [--user <EMAIL_OR_ID>] [--role <HANDLE>...] [--super|--no-super]` CLI command
//! (`R7.1` Wave 4).
//!
//! Assigns RBAC roles and/or super-admin privileges to a Control Panel user, using interactive
//! `console.search(...)` when `--user` is omitted and `console.multiselect(...)` when roles are
//! not specified on the command line.

use laravel::console::{Choice, Console, PromptError, clap};
use laravel::db;
use laravel::model::{create, update};
use serde_json::json;

use crate::models::{AuditLog, Role, User};

const MAX_SEARCH_RESULTS: u64 = 25;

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
    #[arg(long = "role", conflicts_with = "clear_roles")]
    pub roles: Vec<String>,

    /// Remove all RBAC roles from the selected user.
    #[arg(long, conflicts_with = "roles")]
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
        for handle in &self.roles {
            if handle.trim().is_empty() {
                console.error(
                    "Role handle '--role' must not be empty or whitespace. Use '--clear-roles' to remove all roles.",
                );
                return Ok(1);
            }
        }

        let user = match resolve_target_user(self.user.as_deref(), console).await? {
            Some(user) => user,
            None => return Ok(1),
        };

        let existing_roles = load_user_roles(user.id).await?;
        let existing_handles: Vec<String> =
            existing_roles.iter().map(|r| r.handle.clone()).collect();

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
            let is_interactive = console.is_interactive();
            let mut prompt = console
                .multiselect("Select RBAC roles", choices)
                .searchable();
            // Only supply defaults on a live interactive terminal so non-interactive invocations
            // without mutation flags fail closed with `PromptError::NonInteractive` rather than
            // silently rewriting existing roles and logging a spurious audit event.
            if is_interactive {
                prompt = prompt.default(existing_handles.clone());
            }
            let picked = match prompt.await {
                Ok(picked) => picked,
                Err(PromptError::NonInteractive(_)) => {
                    console.error(
                        "No role or super-admin changes specified in non-interactive mode. Pass --role, --clear-roles, --super, or --no-super.",
                    );
                    return Ok(1);
                }
                Err(err) => return Err(err.into()),
            };
            Some(picked)
        };

        let resolved_roles = if let Some(handles) = &target_handles {
            let mut resolved = Vec::with_capacity(handles.len());
            for handle in handles {
                let trimmed = handle.trim();
                if trimmed.is_empty() {
                    console.error(
                        "Role handle '--role' must not be empty or whitespace. Use '--clear-roles' to remove all roles.",
                    );
                    return Ok(1);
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
        let mut user_for_tx = user;
        let role_ids_for_tx: Option<Vec<i64>> = resolved_roles
            .as_ref()
            .map(|list| list.iter().map(|r| r.id).collect());

        let tx_outcome = db::transaction(async move |tx| {
            if update_super == Some(false) {
                if tx.driver() == db::Driver::Postgres {
                    tx.query("LOCK TABLE users IN EXCLUSIVE MODE")
                        .statement()
                        .await?;
                }
                let Some(fresh_user) = User::find(user_id).await? else {
                    return Ok(UserRoleTxOutcome::UserMissing);
                };
                user_for_tx = fresh_user;
                if user_for_tx.is_super_admin {
                    let other_super_exists = User::query()
                        .filter(User::is_super_admin.eq(true) & User::id.ne(user_id))
                        .exists()
                        .await?;
                    if !other_super_exists {
                        return Ok(UserRoleTxOutcome::LastSuperAdmin);
                    }
                }
            }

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
                    db::query!(
                        "INSERT INTO user_roles (user_id, role_id) VALUES ({user_id}, {rid})"
                    )
                    .insert()
                    .await?;
                }
            }

            Ok::<_, laravel::Error>(UserRoleTxOutcome::Updated(Box::new(user_for_tx)))
        })
        .await?;

        let updated_user = match tx_outcome {
            UserRoleTxOutcome::Updated(updated) => *updated,
            UserRoleTxOutcome::LastSuperAdmin => {
                console.error(
                    "Cannot revoke super-admin privileges from the last remaining super-admin user.",
                );
                return Ok(1);
            }
            UserRoleTxOutcome::UserMissing => {
                console.error(format!("User id={user_id} no longer exists."));
                return Ok(1);
            }
        };

        let final_handles: Vec<String> = match resolved_roles {
            Some(list) => list.into_iter().map(|r| r.handle).collect(),
            None => existing_handles,
        };

        let _ = create!(AuditLog {
            actor_type: "cli",
            actor_id: None,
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
            .map_err(|err| {
                std::io::Error::other(format!("failed to serialize user JSON: {err}"))
            })?;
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

enum UserRoleTxOutcome {
    Updated(Box<User>),
    LastSuperAdmin,
    UserMissing,
}

async fn resolve_target_user(
    raw_selector: Option<&str>,
    console: &mut Console,
) -> laravel::Result<Option<User>> {
    if let Some(raw) = raw_selector {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            console.error("'--user' must not be empty or whitespace.");
            return Ok(None);
        }
        let user = if let Ok(id) = trimmed.parse::<i64>() {
            User::find(id).await?
        } else {
            let email = trimmed.to_ascii_lowercase();
            User::query().filter(User::email.eq(&email)).first().await?
        };
        if user.is_none() {
            console.error(format!("No user found matching '{trimmed}'."));
        }
        return Ok(user);
    }

    if !User::query().exists().await? {
        console.error("No users exist in the database. Create one first with `stoke user:create`.");
        return Ok(None);
    }

    let selected_id = match console
        .search("Select a user", |query: String| async move {
            let matches = search_user_matches(&query).await?;
            Ok(matches
                .into_iter()
                .map(|(id, label)| Choice::new(id, label))
                .collect::<Vec<_>>())
        })
        .placeholder("Search by name or email...")
        .await
    {
        Ok(id) => id,
        Err(PromptError::NonInteractive(_)) => {
            console.error("Missing '--user' in non-interactive mode. Pass '--user <email-or-id>'.");
            return Ok(None);
        }
        Err(err) => return Err(err.into()),
    };

    let user = User::find(selected_id).await?;
    if user.is_none() {
        console.error(format!("User id={selected_id} no longer exists."));
    }
    Ok(user)
}

pub(crate) async fn search_user_matches(query: &str) -> laravel::Result<Vec<(i64, String)>> {
    let needle = query.trim();
    let mut q = User::query().order_by(User::id.asc());

    if !needle.is_empty() {
        let mut cond = User::name.contains(needle) | User::email.contains(needle);
        if let Ok(id) = needle.parse::<i64>() {
            cond |= User::id.eq(id);
        }
        q = q.filter(cond);
    }

    let users = q.limit(MAX_SEARCH_RESULTS).get().await?;
    Ok(users
        .into_iter()
        .map(|user| {
            (
                user.id,
                format!("{} <{}> (id={})", user.name, user.email, user.id),
            )
        })
        .collect())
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

#[cfg(test)]
mod tests {
    use laravel::testing::prelude::*;
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn user_role_guards_last_super_admin_rejects_empty_roles_and_non_interactive_noop() {
        let dir = TempDir::new().expect("temp dir");
        let app = crate::app::configure_with_root(dir.path())
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_ENV", "testing"),
                (
                    "APP_KEY",
                    "base64:dGVzdC1zdG9rZS11c2VyLXJvbGUta2V5LTMyYnl0ZXM=",
                ),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .create();
        app.command("migrate --force").await.assert_successful();

        let (super1_id, pct_user_id) = app
            .scope(async || {
                let editor_role = create!(Role {
                    handle: "editor",
                    title: "Editor",
                    permissions: json!(["entries.view", "entries.edit"]),
                })
                .await
                .expect("create role");

                let super1 = create!(User {
                    name: "Solo Super",
                    email: "solo@fieldnotes.dev",
                    password: "StrongSoloPassword2026!",
                    is_super_admin: true,
                })
                .await
                .expect("create solo super");
                let uid = super1.id;
                let rid = editor_role.id;
                db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
                    .insert()
                    .await
                    .expect("assign editor role");

                let pct_user = create!(User {
                    name: "100%_Match User",
                    email: "percent_test@fieldnotes.dev",
                    password: "StrongPctPassword2026!",
                    is_super_admin: false,
                })
                .await
                .expect("create pct user");

                (super1.id, pct_user.id)
            })
            .await;

        // 1. Demoting the last super-admin MUST fail closed with exit 1 and keep super-admin intact.
        let demote_last = app
            .command("user:role --user solo@fieldnotes.dev --no-super")
            .await;
        demote_last.assert_exit_code(1);
        assert!(
            demote_last
                .error_output()
                .contains("last remaining super-admin"),
            "expected last-super-admin error, got: {:?}",
            demote_last.error_output()
        );

        // 2. Empty/whitespace `--role ""` MUST fail with exit 1 instead of wiping existing roles.
        let empty_role = app
            .command("user:role --user solo@fieldnotes.dev --role \"   \"")
            .await;
        empty_role.assert_exit_code(1);
        assert!(
            empty_role.error_output().contains("--role"),
            "expected --role error, got: {:?}",
            empty_role.error_output()
        );

        // 3. `--clear-roles` conflicts with `--role` at clap parse level.
        let conflict = <UserRoleCommand as clap::Parser>::try_parse_from([
            "user:role",
            "--user",
            "solo@fieldnotes.dev",
            "--role",
            "editor",
            "--clear-roles",
        ]);
        assert!(
            conflict.is_err(),
            "--role and --clear-roles must conflict in clap"
        );

        // 4. Non-interactive invocation with no mutation flags MUST fail with exit 1 and log zero audits.
        let noop = app.command("user:role --user solo@fieldnotes.dev").await;
        noop.assert_exit_code(1);
        assert!(
            noop.error_output().contains("non-interactive"),
            "expected non-interactive error, got: {:?}",
            noop.error_output()
        );

        // Verify solo super-admin still has `is_super_admin = true`, still holds `editor` role,
        // and zero `cli.user.role.update` audit rows were created by rejected runs.
        app.scope(async || {
            let reloaded = User::find(super1_id).await.unwrap().unwrap();
            assert!(reloaded.is_super_admin);
            let roles = load_user_roles(super1_id).await.unwrap();
            assert_eq!(roles.len(), 1);
            assert_eq!(roles[0].handle, "editor");
            assert_eq!(
                AuditLog::query()
                    .filter(AuditLog::action.eq("cli.user.role.update"))
                    .count()
                    .await
                    .unwrap(),
                0
            );

            // 5. SQL `search_user_matches` escapes `%`/`_` literally and matches by numeric ID.
            let pct_hits = search_user_matches("100%_Match").await.unwrap();
            assert_eq!(pct_hits.len(), 1);
            assert_eq!(pct_hits[0].0, pct_user_id);

            let id_hits = search_user_matches(&super1_id.to_string()).await.unwrap();
            assert!(id_hits.iter().any(|(id, _)| *id == super1_id));

            // 6. Once a second super-admin exists, demoting `solo@fieldnotes.dev` succeeds!
            create!(User {
                name: "Backup Super",
                email: "backup@fieldnotes.dev",
                password: "StrongBackupPassword2026!",
                is_super_admin: true,
            })
            .await
            .expect("create backup super");
        })
        .await;

        let demote_ok = app
            .command("user:role --user solo@fieldnotes.dev --no-super --json")
            .await;
        demote_ok.assert_successful();
        app.scope(async || {
            let reloaded = User::find(super1_id).await.unwrap().unwrap();
            assert!(!reloaded.is_super_admin);
        })
        .await;
    }
}
