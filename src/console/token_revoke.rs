//! `stoke token:revoke [--id <ID> | --prefix <PREFIX>] [--force] [--json]` CLI command
//! (`R7.1` Wave 4).
//!
//! Revokes an active MCP Personal Access Token (`mcp_tokens.revoked_at`), using interactive
//! `console.search(...)` to browse active tokens when neither `--id` nor `--prefix` is supplied.

use laravel::console::{Choice, Console, clap};
use laravel::model::{create, update};
use laravel::stream::TryStreamExt;
use serde_json::json;

use crate::models::{AuditLog, McpToken};

const MAX_SEARCH_RESULTS: usize = 25;

/// CLI command revoking an active MCP Personal Access Token.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "token:revoke",
    alias = "stoke:token:revoke",
    about = "Revoke an active MCP Personal Access Token"
)]
pub struct TokenRevokeCommand {
    /// Numeric `mcp_tokens.id` to revoke.
    #[arg(long, conflicts_with = "prefix")]
    pub id: Option<i64>,

    /// Token prefix (e.g. `stoke_pat_...`) to revoke.
    #[arg(long, conflicts_with = "id")]
    pub prefix: Option<String>,

    /// Skip confirmation prompt when running in production.
    #[arg(long)]
    pub force: bool,

    /// Emit structured JSON output to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl TokenRevokeCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut token = match resolve_target_token(self.id, self.prefix.as_deref(), console).await? {
            Some(token) => token,
            None => return Ok(1),
        };

        if token.revoked_at.is_some() {
            console.error(format!(
                "MCP token '{}' (id={}, prefix={}) is already revoked.",
                token.name, token.id, token.token_prefix
            ));
            return Ok(1);
        }

        if !console.confirm_to_proceed(self.force).await? {
            return Ok(1);
        }

        let now = laravel::now().timestamp();
        update!(token {
            revoked_at: Some(now),
        })
        .await?;

        let _ = create!(AuditLog {
            actor_type: "cli",
            actor_id: None,
            transport: Some("cli".to_owned()),
            action: "cli.mcp.token.revoke",
            target_path: Some(format!("mcp_tokens/{}", token.id)),
            diff_summary: Some(format!(
                "Revoked MCP token '{}' (id={}, prefix={})",
                token.name, token.id, token.token_prefix
            )),
            before_hash: None,
            after_hash: None,
            outcome: "ok",
            duration_ms: None,
        })
        .await;

        if self.json {
            let payload = serde_json::to_string_pretty(&json!({
                "id": token.id,
                "name": token.name,
                "token_prefix": token.token_prefix,
                "revoked_at": token.revoked_at.map(|ts| ts.to_string()),
            }))
            .map_err(|err| std::io::Error::other(format!("failed to serialize token JSON: {err}")))?;
            console.line(payload);
        } else {
            console.info(format!(
                "Revoked MCP Personal Access Token '{}' (id={}, prefix={}).",
                token.name, token.id, token.token_prefix
            ));
        }

        Ok(0)
    }
}

async fn resolve_target_token(
    id: Option<i64>,
    prefix: Option<&str>,
    console: &mut Console,
) -> laravel::Result<Option<McpToken>> {
    if let Some(token_id) = id {
        let token = McpToken::find(token_id).await?;
        if token.is_none() {
            console.error(format!("No MCP token found with id={token_id}."));
        }
        return Ok(token);
    }

    if let Some(raw_prefix) = prefix.map(str::trim).filter(|s| !s.is_empty()) {
        let token = McpToken::query()
            .filter(McpToken::token_prefix.eq(raw_prefix))
            .first()
            .await?;
        if token.is_none() {
            console.error(format!("No MCP token found with prefix '{raw_prefix}'."));
        }
        return Ok(token);
    }

    if !McpToken::query()
        .filter(McpToken::revoked_at.is_null())
        .exists()
        .await?
    {
        console.error("No active MCP tokens exist to revoke.");
        return Ok(None);
    }

    let selected_id = console
        .search("Select an MCP token to revoke", |query: String| async move {
            search_active_token_choices(&query).await
        })
        .placeholder("Search by token name or prefix...")
        .await?;

    let token = McpToken::find(selected_id).await?;
    if token.is_none() {
        console.error(format!("MCP token id={selected_id} no longer exists."));
    }
    Ok(token)
}

async fn search_active_token_choices(query: &str) -> laravel::Result<Vec<Choice<i64>>> {
    let needle = query.trim().to_lowercase();
    let mut choices = Vec::new();
    let mut stream = McpToken::query()
        .filter(McpToken::revoked_at.is_null())
        .chunk_by_id_desc(200);

    while let Some(batch) = stream.try_next().await? {
        for token in batch {
            let matches = needle.is_empty()
                || token.name.to_lowercase().contains(&needle)
                || token.token_prefix.to_lowercase().contains(&needle)
                || token.id.to_string() == needle;
            if matches {
                choices.push(Choice::new(
                    token.id,
                    format!(
                        "{} ({}, id={})",
                        token.name, token.token_prefix, token.id
                    ),
                ));
                if choices.len() >= MAX_SEARCH_RESULTS {
                    return Ok(choices);
                }
            }
        }
    }

    Ok(choices)
}
