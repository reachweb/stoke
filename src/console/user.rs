//! `stoke user:create [--name <NAME>] [--email <EMAIL>] [--super] [--role <HANDLE>]` CLI command (`T4.3`, `R7.1` Wave 4).
//!
//! Creates a Control Panel user account in the operational SQL database (with Bcrypt password
//! hashing via `laravel::model::create!`), prompting interactively for omitted fields (using
//! masked `console.password(...)` when `--password` is omitted to avoid shell-history exposure)
//! and supporting interactive RBAC role selection via `console.multiselect(...)`.

use laravel::console::{Choice, Console, PromptError, clap};
use laravel::db;
use laravel::hash::MAX_PASSWORD_BYTES;
use laravel::model::create;
use serde_json::json;

use crate::models::{AuditLog, Role, User};

/// Minimum allowed password length for Stoke Control Panel accounts.
pub const MIN_PASSWORD_LEN: usize = 12;

/// Maximum allowed user display name length (matching `/cp/setup`'s `SetupInput`).
pub const MAX_USER_NAME_LEN: usize = 255;

/// CLI command creating a Stoke Control Panel user (`stoke user:create --super`).
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "user:create",
    alias = "stoke:user:create",
    about = "Create a Stoke Control Panel user account"
)]
pub struct UserCreateCommand {
    /// Display name (e.g. `"Theo Brennan"`). Omit to enter interactively.
    #[arg(long)]
    pub name: Option<String>,

    /// Unique email address used to sign in (normalized to lowercase). Omit to enter interactively.
    #[arg(long)]
    pub email: Option<String>,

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
        let name = match self.name {
            Some(raw) => match validate_user_name(&raw) {
                Ok(valid) => valid,
                Err(msg) => {
                    console.error(msg);
                    return Ok(1);
                }
            },
            None => match console
                .ask("Name")
                .placeholder("Ada Lovelace")
                .required(true)
                .validate(|value: &String| validate_user_name(value).map(|_| ()))
                .await
            {
                Ok(raw) => raw.trim().to_owned(),
                Err(PromptError::NonInteractive(_)) => {
                    console.error("Missing '--name' in non-interactive mode.");
                    return Ok(1);
                }
                Err(err) => return Err(err.into()),
            },
        };

        let email = match self.email {
            Some(raw) => {
                let normalized = raw.trim().to_ascii_lowercase();
                if !is_valid_email(&normalized) {
                    console.error(format!("Invalid email address '{normalized}'."));
                    return Ok(1);
                }
                normalized
            }
            None => match console
                .ask("Email address")
                .placeholder("admin@example.com")
                .required(true)
                .validate(|value: &String| {
                    let normalized = value.trim().to_ascii_lowercase();
                    if is_valid_email(&normalized) {
                        Ok(())
                    } else {
                        Err("Enter a valid email address (e.g. admin@example.com).")
                    }
                })
                .await
            {
                Ok(raw) => raw.trim().to_ascii_lowercase(),
                Err(PromptError::NonInteractive(_)) => {
                    console.error("Missing '--email' in non-interactive mode.");
                    return Ok(1);
                }
                Err(err) => return Err(err.into()),
            },
        };

        if User::query().filter(User::email.eq(&email)).exists().await? {
            console.error(format!("A user with email '{email}' already exists."));
            return Ok(1);
        }

        let password = match self.password {
            Some(pw) => {
                if let Err(msg) = validate_password(&pw) {
                    console.error(msg);
                    return Ok(1);
                }
                pw
            }
            None => match console
                .password("Password")
                .required(true)
                .validate(|value: &String| validate_password(value))
                .await
            {
                Ok(pw) => pw,
                Err(PromptError::NonInteractive(_)) => {
                    console.error("Missing '--password' in non-interactive mode.");
                    return Ok(1);
                }
                Err(err) => return Err(err.into()),
            },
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

        let name_owned = name;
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

pub(crate) fn validate_user_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Name must not be empty.".to_owned());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Name must not contain control characters.".to_owned());
    }
    if trimmed.chars().count() > MAX_USER_NAME_LEN {
        return Err(format!(
            "Name must be at most {MAX_USER_NAME_LEN} characters long."
        ));
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn validate_password(raw: &str) -> Result<(), String> {
    if raw.chars().count() < MIN_PASSWORD_LEN {
        return Err(format!(
            "Password must be at least {MIN_PASSWORD_LEN} characters long."
        ));
    }
    if raw.len() > MAX_PASSWORD_BYTES {
        return Err(format!(
            "Password must be at most {MAX_PASSWORD_BYTES} bytes long."
        ));
    }
    Ok(())
}

pub(crate) fn is_valid_email(email: &str) -> bool {
    if email.len() > 254 {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && !email.chars().any(char::is_whitespace)
        && !email.chars().any(char::is_control)
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains("..")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validators_enforce_email_name_and_password_bounds() {
        assert!(is_valid_email("ada@example.com"));
        assert!(!is_valid_email("a@b@c.com"));
        assert!(!is_valid_email("missing-dot@localhost"));
        assert!(!is_valid_email("no-at.example.com"));
        assert!(!is_valid_email("a..b@example..com"));
        assert!(!is_valid_email("ada@example.com\n"));
        let too_long = format!("{}@example.com", "a".repeat(250));
        assert!(!is_valid_email(&too_long));

        assert!(validate_user_name("Ada Lovelace").is_ok());
        assert!(validate_user_name("   ").is_err());
        assert!(validate_user_name("Ada\nLovelace").is_err());
        assert!(validate_user_name(&"a".repeat(MAX_USER_NAME_LEN + 1)).is_err());

        assert!(validate_password("StrongPass12!").is_ok());
        assert!(validate_password("short").is_err());
        assert!(validate_password(&"x".repeat(MAX_PASSWORD_BYTES + 1)).is_err());
    }
}
