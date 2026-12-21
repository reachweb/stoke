//! `stoke token:revoke [--id <ID> | --prefix <PREFIX>] [--force] [--json]` CLI command
//! (`R7.1` Wave 4).
//!
//! Revokes an active MCP Personal Access Token (`mcp_tokens.revoked_at`), using interactive
//! `console.search(...)` to browse active tokens when neither `--id` nor `--prefix` is supplied.

use laravel::console::{Choice, Console, PromptError, clap};
use laravel::model::{create, update};
use serde_json::json;

use crate::models::{AuditLog, McpToken};

const MAX_SEARCH_RESULTS: u64 = 25;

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
        let mut token = match resolve_target_token(self.id, self.prefix.as_deref(), console).await?
        {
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
            .map_err(|err| {
                std::io::Error::other(format!("failed to serialize token JSON: {err}"))
            })?;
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

    if let Some(raw_prefix) = prefix {
        let trimmed = raw_prefix.trim();
        if trimmed.is_empty() {
            console.error("'--prefix' must not be empty or whitespace.");
            return Ok(None);
        }

        let active_matches = McpToken::query()
            .filter(McpToken::token_prefix.eq(trimmed) & McpToken::revoked_at.is_null())
            .order_by(McpToken::id.asc())
            .limit(2)
            .get()
            .await?;

        match active_matches.len() {
            1 => return Ok(active_matches.into_iter().next()),
            2.. => {
                console.error(format!(
                    "Multiple active MCP tokens match prefix '{trimmed}'. Re-run with '--id <ID>' to revoke a specific token."
                ));
                return Ok(None);
            }
            0 => {
                let any_matches = McpToken::query()
                    .filter(McpToken::token_prefix.eq(trimmed))
                    .order_by(McpToken::id.asc())
                    .limit(2)
                    .get()
                    .await?;
                match any_matches.len() {
                    1 => return Ok(any_matches.into_iter().next()),
                    2.. => {
                        console.error(format!(
                            "Multiple MCP tokens match prefix '{trimmed}'. Re-run with '--id <ID>' to identify a specific token."
                        ));
                        return Ok(None);
                    }
                    0 => {
                        console.error(format!("No MCP token found with prefix '{trimmed}'."));
                        return Ok(None);
                    }
                }
            }
        }
    }

    if !McpToken::query()
        .filter(McpToken::revoked_at.is_null())
        .exists()
        .await?
    {
        console.error("No active MCP tokens exist to revoke.");
        return Ok(None);
    }

    let selected_id = match console
        .search(
            "Select an MCP token to revoke",
            |query: String| async move { search_active_token_choices(&query).await },
        )
        .placeholder("Search by token name or prefix...")
        .await
    {
        Ok(id) => id,
        Err(PromptError::NonInteractive(_)) => {
            console.error(
                "Missing '--id' or '--prefix' in non-interactive mode. Specify '--id <ID>' or '--prefix <PREFIX>'.",
            );
            return Ok(None);
        }
        Err(err) => return Err(err.into()),
    };

    let token = McpToken::find(selected_id).await?;
    if token.is_none() {
        console.error(format!("MCP token id={selected_id} no longer exists."));
    }
    Ok(token)
}

async fn search_active_token_matches(query: &str) -> laravel::Result<Vec<(i64, String)>> {
    let needle = query.trim();
    let mut q = McpToken::query()
        .filter(McpToken::revoked_at.is_null())
        .order_by(McpToken::id.desc());

    if !needle.is_empty() {
        let mut cond = McpToken::name.contains(needle) | McpToken::token_prefix.contains(needle);
        if let Ok(id) = needle.parse::<i64>() {
            cond |= McpToken::id.eq(id);
        }
        q = q.filter(cond);
    }

    let tokens = q.limit(MAX_SEARCH_RESULTS).get().await?;
    Ok(tokens
        .into_iter()
        .map(|token| {
            (
                token.id,
                format!("{} ({}, id={})", token.name, token.token_prefix, token.id),
            )
        })
        .collect())
}

async fn search_active_token_choices(query: &str) -> laravel::Result<Vec<Choice<i64>>> {
    let matches = search_active_token_matches(query).await?;
    Ok(matches
        .into_iter()
        .map(|(id, label)| Choice::new(id, label))
        .collect())
}

#[cfg(test)]
mod tests {
    use laravel::testing::prelude::*;
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn token_revoke_rejects_empty_prefix_fails_closed_on_ambiguity_and_uses_sql_search() {
        let dir = TempDir::new().expect("temp dir");
        let app = crate::app::configure_with_root(dir.path())
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_ENV", "testing"),
                (
                    "APP_KEY",
                    "base64:dGVzdC1zdG9rZS10b2tlbi1yZXZva2Uta2V5LTMyYnk=",
                ),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .create();
        app.command("migrate --force").await.assert_successful();

        // Seed two active tokens sharing the same prefix, plus a `%` wildcard-named token and
        // a revoked token to verify SQL escaping and active-only filtering.
        let (tok_a_id, tok_b_id, pct_id) = app
            .scope(async || {
                let tok_a = create!(McpToken {
                    user_id: None,
                    name: "shared-a".to_owned(),
                    token_hash: "hash_a".to_owned(),
                    token_prefix: "stoke_pat_SHARED".to_owned(),
                    scopes: json!(["mcp:read"]),
                    draft_only: false,
                    rate_limit_rpm: 120,
                    expires_at: None,
                })
                .await
                .expect("create tok_a");
                let tok_b = create!(McpToken {
                    user_id: None,
                    name: "shared-b".to_owned(),
                    token_hash: "hash_b".to_owned(),
                    token_prefix: "stoke_pat_SHARED".to_owned(),
                    scopes: json!(["mcp:read"]),
                    draft_only: false,
                    rate_limit_rpm: 120,
                    expires_at: None,
                })
                .await
                .expect("create tok_b");
                let pct_tok = create!(McpToken {
                    user_id: None,
                    name: "100%_deploy_agent".to_owned(),
                    token_hash: "hash_pct".to_owned(),
                    token_prefix: "stoke_pat_PCT001".to_owned(),
                    scopes: json!(["mcp:read"]),
                    draft_only: false,
                    rate_limit_rpm: 120,
                    expires_at: None,
                })
                .await
                .expect("create pct_tok");
                let revoked = create!(McpToken {
                    user_id: None,
                    name: "already-revoked-shared".to_owned(),
                    token_hash: "hash_rev".to_owned(),
                    token_prefix: "stoke_pat_REV001".to_owned(),
                    scopes: json!(["mcp:read"]),
                    draft_only: false,
                    rate_limit_rpm: 120,
                    expires_at: None,
                })
                .await
                .expect("create revoked");
                let mut rev_mut = revoked;
                update!(rev_mut {
                    revoked_at: Some(laravel::now().timestamp()),
                })
                .await
                .expect("revoke seed token");
                (tok_a.id, tok_b.id, pct_tok.id)
            })
            .await;

        // 1. Explicit empty / whitespace `--prefix` MUST exit 1 without entering interactive search.
        for empty_arg in ["--prefix \"\"", "--prefix \"   \""] {
            let res = app.command(&format!("token:revoke {empty_arg}")).await;
            res.assert_exit_code(1);
            assert!(
                res.error_output().contains("--prefix"),
                "expected --prefix validation error, got: {:?}",
                res.error_output()
            );
        }

        // 2. Ambiguous `--prefix` matching >1 active token MUST fail closed with guidance to pass `--id`.
        let ambiguous = app
            .command("token:revoke --prefix stoke_pat_SHARED --force")
            .await;
        ambiguous.assert_exit_code(1);
        assert!(
            ambiguous.error_output().contains("--id"),
            "expected ambiguity error directing operator to --id, got: {:?}",
            ambiguous.error_output()
        );

        // Verify neither ambiguous token was revoked.
        app.scope(async || {
            let a = McpToken::find(tok_a_id).await.unwrap().unwrap();
            let b = McpToken::find(tok_b_id).await.unwrap().unwrap();
            assert!(a.revoked_at.is_none());
            assert!(b.revoked_at.is_none());

            // 3. SQL search escapes `%`/`_` literally and excludes revoked rows.
            let pct_matches = search_active_token_matches("100%_deploy")
                .await
                .expect("search literal percent/underscore");
            assert_eq!(pct_matches.len(), 1);
            assert_eq!(pct_matches[0].0, pct_id);

            let rev_matches = search_active_token_matches("already-revoked")
                .await
                .expect("search revoked");
            assert!(rev_matches.is_empty());

            let by_id = search_active_token_matches(&tok_a_id.to_string())
                .await
                .expect("search by id");
            assert!(by_id.iter().any(|(id, _)| *id == tok_a_id));
        })
        .await;
    }
}
