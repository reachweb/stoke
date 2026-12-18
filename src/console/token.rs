//! `stoke token:create --name <NAME> --scopes <SCOPES> [--draft-only]` console command (`T3.6`).
//!
//! Creates a cryptographically random Personal Access Token (`stoke_pat_<43-char base64url>`),
//! stores only its SHA-256 hex digest and 16-char prefix in `mcp_tokens`, and emits the plaintext
//! token **once** to `stdout`.

use std::str::FromStr;

use laravel::console::{Console, clap};
use laravel::model::create;
use laravel::time::{Dates as _, ToSpan};
use serde_json::json;
use stoke_mcp::McpScope;

use crate::http::middleware::mcp_auth::generate_pat;
use crate::models::McpToken;
use crate::state::AppState;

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
    #[arg(long)]
    pub user_id: Option<i64>,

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

        if let Some(days) = self.expires_in_days
            && days <= 0
        {
            console.error("'--expires-in-days' must be a positive integer.");
            return Ok(1);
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
            user_id: self.user_id,
            name: name.to_owned(),
            token_hash: generated.token_hash.clone(),
            token_prefix: generated.token_prefix.clone(),
            scopes: json!(scopes),
            draft_only: self.draft_only,
            rate_limit_rpm: rpm_i32,
            expires_at: expires_at,
        })
        .await?;

        if self.json {
            let payload = serde_json::to_string_pretty(&json!({
                "id": created.id,
                "name": created.name,
                "token": generated.plaintext,
                "token_prefix": created.token_prefix,
                "scopes": scopes,
                "draft_only": created.draft_only,
                "rate_limit_rpm": created.rate_limit_rpm,
                "expires_at": created.expires_at.map(|ts| ts.to_string()),
            }))
            .map_err(|err| std::io::Error::other(format!("failed to serialize token JSON: {err}")))?;
            console.line(payload);
        } else {
            console.info(format!(
                "Created MCP Personal Access Token '{}' (id={}, prefix={}, scopes=[{}], draft_only={}, rate_limit_rpm={}).",
                created.name,
                created.id,
                created.token_prefix,
                scopes.join(", "),
                created.draft_only,
                created.rate_limit_rpm,
            ));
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
                "Invalid MCP scope '{trimmed}'. Allowed scopes: mcp:read, mcp:schema, mcp:write, mcp:publish, mcp:*, *."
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
