//! `stoke user:create [--super]` CLI command (`T4.3`).
//!
//! Creates a Control Panel user account in the operational SQL database (with Bcrypt password
//! hashing via `laravel::model::create!`), optionally granting super-admin privileges (`--super`)
//! and attaching existing RBAC roles (`--role <handle>`).

use laravel::console::{Console, clap};
use laravel::db;
use laravel::model::create;
use serde_json::json;

use crate::models::{Role, User};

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

    /// Account password (minimum 12 characters).
    #[arg(long)]
    pub password: String,

    /// Grant full super-admin privileges across all collections, blueprints, and settings.
    #[arg(long = "super", alias = "super-admin")]
    pub super_admin: bool,

    /// Optional RBAC role handles to attach (may be repeated).
    #[arg(long = "role")]
    pub roles: Vec<String>,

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

        if self.password.chars().count() < MIN_PASSWORD_LEN {
            console.error(format!(
                "Password must be at least {MIN_PASSWORD_LEN} characters long."
            ));
            return Ok(1);
        }

        if User::query().filter(User::email.eq(&email)).exists().await? {
            console.error(format!("A user with email '{email}' already exists."));
            return Ok(1);
        }

        // Validate all requested role handles up front before inserting the user.
        let mut resolved_roles: Vec<Role> = Vec::with_capacity(self.roles.len());
        for handle in &self.roles {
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

        let created = create!(User {
            name: name,
            email: &email,
            password: self.password.as_str(),
            is_super_admin: self.super_admin,
        })
        .await?;

        for role in &resolved_roles {
            let uid = created.id;
            let rid = role.id;
            db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
                .insert()
                .await?;
        }

        let attached_handles: Vec<String> =
            resolved_roles.iter().map(|r| r.handle.clone()).collect();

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
