//! `stoke user:create [--super] [--role <HANDLE>]` CLI command (`T4.3`, `R7.1` Wave 4).
//!
//! Creates a Control Panel user account in the operational SQL database (with Bcrypt password
//! hashing via `laravel::model::create!`), prompting securely via masked `console.password(...)`
//! when `--password` is omitted (avoiding shell-history exposure) and supporting interactive RBAC
//! role selection via `console.multiselect(...)`.

use laravel::console::{Choice, Console, clap};
use laravel::db;
use laravel::model::create;
use serde_json::json;

use crate::models::{AuditLog, Role, User};

/// Minimum allowed password length for Stoke Control Panel accounts.
pub const MIN_PASSWORD_LEN: usize = 12;

/// CLI command creating a Stoke Control Panel user (`stoke user:create --super`).
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "user:create",
    alias = "stoke:user:create",
    about = "Create a Stoke Control Panel user account"
)]
pub struct UserCreateCommand {
    /// Display name (e.g. `"Theo Brennan"`).
    #[arg(long)]
    pub name: String,

    /// Unique email address used to sign in (normalized to lowercase).
    #[arg(long)]
    pub email: String,

    /// Account password (minimum 12 characters). Omit to enter securely via a masked prompt.
    #[arg(long)]
    pub password: Option<String>,

    /// Grant full super-admin privileges across all collections, blueprints, and settings.
    #[arg(long = "super", alias = "super-admin")]
    pub super_admin: bool,

    /// Optional RBAC role handles to attach (may be repeated).
    #[arg(long = "role")]
    pub roles: Vec<String>,

    /// Prompt interactively to choose RBAC roles even when running in scripted test harnesses.
    #[arg(long)]
    pub select_roles: bool,

    /// Emit structured JSON output to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl UserCreateCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let name = self.name.trim();
        if name.is_empty() {
            console.error("User '--name' must not be empty.");
            return Ok(1);
        }

        let email = self.email.trim().to_ascii_lowercase();
        if !is_valid_email(&email) {
            console.error(format!("Invalid email address '{email}'."));
            return Ok(1);
        }

        if User::query().filter(User::email.eq(&email)).exists().await? {
            console.error(format!("A user with email '{email}' already exists."));
            return Ok(1);
        }

        let password = match self.password {
            Some(pw) => {
                if pw.chars().count() < MIN_PASSWORD_LEN {
                    console.error(format!(
                        "Password must be at least {MIN_PASSWORD_LEN} characters long."
                    ));
                    return Ok(1);
                }
                pw
            }
            None => {
                console
                    .password("Password")
                    .required(true)
                    .validate(|value: &String| {
                        if value.chars().count() < MIN_PASSWORD_LEN {
                            Err(format!(
                                "Password must be at least {MIN_PASSWORD_LEN} characters long."
                            ))
                        } else {
                            Ok(())
                        }
                    })
                    .await?
            }
        };

        let mut requested_roles = self.roles;
        if !self.super_admin
            && requested_roles.is_empty()
            && (self.select_roles || console.is_interactive())
        {
            let available_roles = Role::query().order_by(Role::handle.asc()).get().await?;
            if !available_roles.is_empty() {
                let choices: Vec<Choice<String>> = available_roles
                    .iter()
                    .map(|role| {
                        Choice::new(
                            role.handle.clone(),
                            format!("{} ({})", role.title, role.handle),
                        )
                    })
                    .collect();
                requested_roles = console
                    .multiselect("Assign RBAC roles", choices)
                    .searchable()
                    .default(Vec::<String>::new())
                    .await?;
            }
        }

        // Validate all requested role handles up front before inserting the user.
        let mut resolved_roles: Vec<Role> = Vec::with_capacity(requested_roles.len());
        for handle in &requested_roles {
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
            if !resolved_roles.iter().any(|r| r.id == role.id) {
                resolved_roles.push(role);
            }
        }

        let name_owned = name.to_owned();
        let email_for_tx = email.clone();
        let password_for_tx = password.clone();
        let is_super = self.super_admin;
        let role_ids_for_tx: Vec<i64> = resolved_roles.iter().map(|r| r.id).collect();

        let created = db::transaction(async move |_tx| {
            let user = create!(User {
                name: name_owned,
                email: &email_for_tx,
                password: password_for_tx.as_str(),
                is_super_admin: is_super,
            })
            .await?;

            for rid in role_ids_for_tx {
                let uid = user.id;
                db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
                    .insert()
                    .await?;
            }

            Ok::<_, laravel::Error>(user)
        })
        .await?;

        let attached_handles: Vec<String> =
            resolved_roles.iter().map(|r| r.handle.clone()).collect();

        let _ = create!(AuditLog {
            actor_type: "cli",
            actor_id: None,
            transport: Some("cli".to_owned()),
            action: "cli.user.create",
            target_path: Some(format!("users/{}", created.id)),
            diff_summary: Some(format!(
                "Created {} user '{}' <{}> (id={}, roles=[{}])",
                if created.is_super_admin {
                    "super-admin"
                } else {
                    "standard"
                },
                created.name,
                created.email,
                created.id,
                attached_handles.join(", ")
            )),
            before_hash: None,
            after_hash: None,
            outcome: "ok",
            duration_ms: None,
        })
        .await;

        if self.json {
            let payload = serde_json::to_string_pretty(&json!({
                "id": created.id,
                "name": created.name,
                "email": created.email,
                "is_super_admin": created.is_super_admin,
                "roles": attached_handles,
            }))
            .map_err(|err| std::io::Error::other(format!("failed to serialize user JSON: {err}")))?;
            console.line(payload);
        } else {
            console.info(format!(
                "Created {} user '{}' <{}> (id={}).",
                if created.is_super_admin {
                    "super-admin"
                } else {
                    "standard"
                },
                created.name,
                created.email,
                created.id,
            ));
        }

        Ok(0)
    }
}

fn is_valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !email.chars().any(char::is_whitespace)
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}
