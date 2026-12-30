//! `stoke token:create --name <NAME> --scopes <SCOPES> [--draft-only]` console command (`T3.6`, `R7.1` Wave 4).
//!
//! Creates a cryptographically random Personal Access Token (`stoke_pat_<43-char base64url>`),
//! stores only its SHA-256 hex digest and 16-char prefix in `mcp_tokens`, and emits the plaintext
//! token **once** to `stdout`. When `--user-id` is omitted in an interactive session (or scripted
//! test with `expects_search`), uses `console.search(...)` to pick an owning user.

use std::str::FromStr;

use laravel::console::{Choice, Console, PromptError, clap};
use laravel::model::create;
use laravel::time::{Dates as _, ToSpan};
use serde_json::json;
use stoke_mcp::McpScope;

use crate::console::user_role::search_user_matches;
use crate::http::middleware::mcp_auth::generate_pat;
use crate::models::{AuditLog, McpToken, User};
use crate::state::AppState;

/// Maximum permitted `--expires-in-days` lifetime (100 years) to prevent `jiff` date math overflow.
const MAX_TOKEN_EXPIRES_IN_DAYS: i64 = 36_500;

/// CLI command creating a scoped Personal Access Token for Streamable HTTP `/mcp`.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "token:create",
    alias = "stoke:token:create",
    about = "Create a scoped Personal Access Token for the Stoke MCP Streamable HTTP endpoint"
)]
pub struct TokenCreateCommand {
    /// Human-readable label for this token (e.g. `"ci-agent"`).
    #[arg(long)]
    pub name: String,

    /// Comma-separated MCP scopes (e.g. `"mcp:read,mcp:write"`, `"mcp:schema"`, `"mcp:publish"`).
    #[arg(long, default_value = "mcp:read")]
    pub scopes: String,

    /// Restrict this token to draft/review mutations only (disables direct publishing).
    #[arg(long)]
    pub draft_only: bool,

    /// Per-token requests-per-minute ceiling (defaults to `config.mcp.rate_limit_rpm`, 120).
    #[arg(long)]
    pub rate_limit_rpm: Option<u32>,

    /// Optional token lifetime in days from now (never expires when omitted).
    #[arg(long)]
    pub expires_in_days: Option<i64>,

    /// Optional owning `users.id` to associate with this token.
    #[arg(long, conflicts_with = "no_user")]
    pub user_id: Option<i64>,

    /// Create an unassigned service token without prompting to search for an owning user.
    #[arg(long, conflicts_with = "user_id")]
    pub no_user: bool,

    /// Output structured JSON (including the one-time plaintext token) to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl TokenCreateCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let name = self.name.trim();
        if name.is_empty() {
            console.error("Token '--name' must not be empty.");
            return Ok(1);
        }

        let scopes = match parse_and_validate_scopes(&self.scopes) {
            Ok(list) => list,
            Err(msg) => {
                console.error(msg);
                return Ok(1);
            }
        };

        if let Some(days) = self.expires_in_days {
            if days <= 0 {
                console.error("'--expires-in-days' must be a positive integer.");
                return Ok(1);
            }
            if days > MAX_TOKEN_EXPIRES_IN_DAYS {
                console.error(format!(
                    "'--expires-in-days' must not exceed {MAX_TOKEN_EXPIRES_IN_DAYS} days (100 years)."
                ));
                return Ok(1);
            }
        }

        let default_rpm = laravel::resolve::<AppState>()
            .await
            .map(|s| s.config.mcp.rate_limit_rpm)
            .unwrap_or(120);
        let rate_limit_rpm = self.rate_limit_rpm.unwrap_or(default_rpm);
        if rate_limit_rpm == 0 {
            console.error("'--rate-limit-rpm' must be greater than 0.");
            return Ok(1);
        }

        let resolved_user_id = match self.user_id {
            Some(id) => {
                if User::find(id).await?.is_none() {
                    console.error(format!("No user found with id={id}."));
                    return Ok(1);
                }
                Some(id)
            }
            None if self.no_user => None,
            None => {
                if User::query().exists().await? {
                    match console
                        .search("Assign token to a user", |query: String| async move {
                            let mut options: Vec<Choice<Option<i64>>> = search_user_matches(&query)
                                .await?
                                .into_iter()
                                .map(|(id, label)| Choice::new(Some(id), label))
                                .collect();
                            let needle = query.trim().to_lowercase();
                            if needle.is_empty()
                                || "none unassigned service token".contains(&needle)
                            {
                                options
                                    .push(Choice::new(None, "No owner (unassigned service token)"));
                            }
                            Ok(options)
                        })
                        .placeholder("Search users by name or email (or pick No owner)...")
                        .await
                    {
                        Ok(user_id) => user_id,
                        Err(PromptError::NonInteractive(_)) => None,
                        Err(err) => return Err(err.into()),
                    }
                } else {
                    None
                }
            }
        };

        let generated = match generate_pat() {
            Ok(pat) => pat,
            Err(err) => {
                console.error(err);
                return Ok(1);
            }
        };

        let expires_at = self
            .expires_in_days
            .map(|days| laravel::now().plus(days.days()).timestamp());

        let rpm_i32 = i32::try_from(rate_limit_rpm).unwrap_or(i32::MAX);
        let created = create!(McpToken {
            user_id: resolved_user_id,
            name: name.to_owned(),
            token_hash: generated.token_hash.clone(),
            token_prefix: generated.token_prefix.clone(),
            scopes: json!(scopes),
            draft_only: self.draft_only,
            rate_limit_rpm: rpm_i32,
            expires_at: expires_at,
        })
        .await?;

        let _ = create!(AuditLog {
            actor_type: "cli",
            actor_id: None,
            transport: Some("cli".to_owned()),
            action: "cli.mcp.token.create",
            target_path: Some(format!("mcp_tokens/{}", created.id)),
            diff_summary: Some(format!(
                "Created MCP token '{}' (id={}, user_id={:?}, prefix={}, scopes=[{}], draft_only={})",
                created.name,
                created.id,
                created.user_id,
                created.token_prefix,
                scopes.join(", "),
                created.draft_only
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
                "user_id": created.user_id,
                "name": created.name,
                "token": generated.plaintext,
                "token_prefix": created.token_prefix,
                "scopes": scopes,
                "draft_only": created.draft_only,
                "rate_limit_rpm": created.rate_limit_rpm,
                "expires_at": created.expires_at.map(|ts| ts.to_string()),
            }))
            .map_err(|err| {
                std::io::Error::other(format!("failed to serialize token JSON: {err}"))
            })?;
            console.line(payload);
        } else {
            console.info(format!(
                "Created MCP Personal Access Token '{}' (id={}, user_id={:?}, prefix={}, scopes=[{}], draft_only={}, rate_limit_rpm={}).",
                created.name,
                created.id,
                created.user_id,
                created.token_prefix,
                scopes.join(", "),
                created.draft_only,
                created.rate_limit_rpm,
            ));
            if scopes.iter().any(|s| s == "mcp:submissions" || s == "*") {
                console.warn(
                    "Warning: This token grants access to 'mcp:submissions' (read & triage access to visitor form submissions containing PII).",
                );
            }
            console.info("Store this token securely — it will not be shown again:");
            // Emit the plaintext token once to stdout so scripts can capture it cleanly.
            console.line(generated.plaintext);
        }

        Ok(0)
    }
}

fn parse_and_validate_scopes(raw: &str) -> Result<Vec<String>, String> {
    let mut scopes = Vec::new();
    for piece in raw.split(',') {
        let trimmed = piece.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed != "*" && trimmed != "mcp:*" && McpScope::from_str(trimmed).is_err() {
            return Err(format!(
                "Invalid MCP scope '{trimmed}'. Allowed scopes: mcp:read, mcp:schema, mcp:write, mcp:publish, mcp:submissions, mcp:*, *."
            ));
        }
        if !scopes.iter().any(|s| s == trimmed) {
            scopes.push(trimmed.to_owned());
        }
    }

    if scopes.is_empty() {
        return Err("At least one valid MCP scope must be provided via '--scopes'.".to_owned());
    }

    Ok(scopes)
}

#[cfg(test)]
mod tests {
    use laravel::testing::prelude::*;
    use serde_json::Value;
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn token_create_rejects_overflowing_expires_in_days_without_panicking() {
        let dir = TempDir::new().expect("temp dir");
        let app = crate::app::configure_with_root(dir.path())
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_ENV", "testing"),
                (
                    "APP_KEY",
                    "base64:dGVzdC1zdG9rZS10b2tlbi1jcmVhdGUta2V5LTMyYnk=",
                ),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .create();
        app.command("migrate --force").await.assert_successful();

        // Extreme overflow value and boundary+1 must fail cleanly with exit 1 instead of panicking.
        for bad_days in [0_i64, -5, MAX_TOKEN_EXPIRES_IN_DAYS + 1, 999_999_999_999] {
            let res = app
                .command(&format!(
                    "token:create --name overflow-test --scopes mcp:read --no-user --expires-in-days={bad_days}"
                ))
                .await;
            res.assert_exit_code(1);
            assert!(
                res.error_output().contains("--expires-in-days"),
                "expected clear --expires-in-days error for {bad_days}, got: {:?}",
                res.error_output()
            );
        }

        // Maximum supported value (36_500 days) succeeds cleanly.
        let ok = app
            .command(&format!(
                "token:create --name max-lifetime --scopes mcp:read --no-user --expires-in-days {MAX_TOKEN_EXPIRES_IN_DAYS} --json"
            ))
            .await;
        ok.assert_successful();
        let parsed: Value = serde_json::from_str(ok.output()).expect("valid token JSON");
        assert!(parsed["expires_at"].is_string());
    }
}
