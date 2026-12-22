//! `stoke maintenance:prune` isolated scheduled console command (`R7.1` Wave 4).
//!
//! Prunes expired `draft_autosaves`, historical `webhook_deliveries`, and aged `audit_logs`
//! using keyset-paginated `Model::query()...chunk_by_id(chunk_size)` streams so large tables
//! are cleaned with bounded memory and zero OFFSET-skip anomalies.

use laravel::config::Env;
use laravel::console::{Console, clap};
use laravel::db;
use laravel::stream::TryStreamExt;
use laravel::time::{Dates as _, Timestamp, ToSpan};
use serde::{Deserialize, Serialize};

use crate::models::{AuditLog, DraftAutosave, WebhookDelivery};

/// Environment variable configuring `draft_autosaves` retention in days (`0` disables).
pub const ENV_PRUNE_AUTOSAVES_DAYS: &str = "STOKE_PRUNE_AUTOSAVES_DAYS";

/// Environment variable configuring `webhook_deliveries` retention in days (`0` disables).
pub const ENV_PRUNE_WEBHOOK_DELIVERIES_DAYS: &str = "STOKE_PRUNE_WEBHOOK_DELIVERIES_DAYS";

/// Environment variable configuring `audit_logs` retention in days (`0` disables).
pub const ENV_PRUNE_AUDIT_LOGS_DAYS: &str = "STOKE_PRUNE_AUDIT_LOGS_DAYS";

/// Environment variable configuring `agent_conversations` retention in days (`0` disables).
pub const ENV_PRUNE_AI_CONVERSATIONS_DAYS: &str = "STOKE_PRUNE_AI_CONVERSATIONS_DAYS";

/// Default retention window (days) for provisional `draft_autosaves`.
pub const DEFAULT_PRUNE_AUTOSAVES_DAYS: u64 = 30;

/// Default retention window (days) for historical `webhook_deliveries`.
pub const DEFAULT_PRUNE_WEBHOOK_DELIVERIES_DAYS: u64 = 30;

/// Default retention window (days) for `audit_logs` (`0` disables pruning).
pub const DEFAULT_PRUNE_AUDIT_LOGS_DAYS: u64 = 90;

/// Default retention window (days) for AI `agent_conversations` (`0` disables pruning).
pub const DEFAULT_PRUNE_AI_CONVERSATIONS_DAYS: u64 = 30;

/// Default keyset batch size passed to `chunk_by_id`.
pub const DEFAULT_PRUNE_CHUNK_SIZE: u64 = 200;

const MAX_PRUNE_CHUNK_SIZE: u64 = 5_000;

const PRUNE_ISOLATION_LOCK_KEY: &str = "framework/command:17:maintenance:prune";

/// Retention configuration resolved from `laravel::config::Env` (`.env`, process env, and test
/// `.with_env(...)` overrides) during `StokeCoreProvider::config`.
///
/// Storing per-field parse results ensures unrelated commands never fail on a typo while
/// `maintenance:prune` fails closed instead of silently falling back to destructive defaults.
#[derive(Debug, Clone)]
pub struct PruneRetentionConfig {
    /// Parsed `STOKE_PRUNE_AUTOSAVES_DAYS` or validation error.
    pub autosaves_days: Result<u64, String>,
    /// Parsed `STOKE_PRUNE_WEBHOOK_DELIVERIES_DAYS` or validation error.
    pub webhook_deliveries_days: Result<u64, String>,
    /// Parsed `STOKE_PRUNE_AUDIT_LOGS_DAYS` or validation error.
    pub audit_logs_days: Result<u64, String>,
    /// Parsed `STOKE_PRUNE_AI_CONVERSATIONS_DAYS` or validation error.
    pub ai_conversations_days: Result<u64, String>,
}

impl Default for PruneRetentionConfig {
    fn default() -> Self {
        Self {
            autosaves_days: Ok(DEFAULT_PRUNE_AUTOSAVES_DAYS),
            webhook_deliveries_days: Ok(DEFAULT_PRUNE_WEBHOOK_DELIVERIES_DAYS),
            audit_logs_days: Ok(DEFAULT_PRUNE_AUDIT_LOGS_DAYS),
            ai_conversations_days: Ok(DEFAULT_PRUNE_AI_CONVERSATIONS_DAYS),
        }
    }
}

impl PruneRetentionConfig {
    /// Resolves retention windows from Laravel's active [`Env`] (honoring `.env` and test overrides).
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        Self {
            autosaves_days: parse_retention_env_value(
                env.get::<String>(ENV_PRUNE_AUTOSAVES_DAYS).as_deref(),
                ENV_PRUNE_AUTOSAVES_DAYS,
                DEFAULT_PRUNE_AUTOSAVES_DAYS,
            ),
            webhook_deliveries_days: parse_retention_env_value(
                env.get::<String>(ENV_PRUNE_WEBHOOK_DELIVERIES_DAYS)
                    .as_deref(),
                ENV_PRUNE_WEBHOOK_DELIVERIES_DAYS,
                DEFAULT_PRUNE_WEBHOOK_DELIVERIES_DAYS,
            ),
            audit_logs_days: parse_retention_env_value(
                env.get::<String>(ENV_PRUNE_AUDIT_LOGS_DAYS).as_deref(),
                ENV_PRUNE_AUDIT_LOGS_DAYS,
                DEFAULT_PRUNE_AUDIT_LOGS_DAYS,
            ),
            ai_conversations_days: parse_retention_env_value(
                env.get::<String>(ENV_PRUNE_AI_CONVERSATIONS_DAYS)
                    .as_deref(),
                ENV_PRUNE_AI_CONVERSATIONS_DAYS,
                DEFAULT_PRUNE_AI_CONVERSATIONS_DAYS,
            ),
        }
    }

    fn from_process_env() -> Self {
        Self {
            autosaves_days: parse_retention_env_value(
                std::env::var(ENV_PRUNE_AUTOSAVES_DAYS).ok().as_deref(),
                ENV_PRUNE_AUTOSAVES_DAYS,
                DEFAULT_PRUNE_AUTOSAVES_DAYS,
            ),
            webhook_deliveries_days: parse_retention_env_value(
                std::env::var(ENV_PRUNE_WEBHOOK_DELIVERIES_DAYS)
                    .ok()
                    .as_deref(),
                ENV_PRUNE_WEBHOOK_DELIVERIES_DAYS,
                DEFAULT_PRUNE_WEBHOOK_DELIVERIES_DAYS,
            ),
            audit_logs_days: parse_retention_env_value(
                std::env::var(ENV_PRUNE_AUDIT_LOGS_DAYS).ok().as_deref(),
                ENV_PRUNE_AUDIT_LOGS_DAYS,
                DEFAULT_PRUNE_AUDIT_LOGS_DAYS,
            ),
            ai_conversations_days: parse_retention_env_value(
                std::env::var(ENV_PRUNE_AI_CONVERSATIONS_DAYS)
                    .ok()
                    .as_deref(),
                ENV_PRUNE_AI_CONVERSATIONS_DAYS,
                DEFAULT_PRUNE_AI_CONVERSATIONS_DAYS,
            ),
        }
    }
}

/// Per-table pruning summary returned inside [`MaintenancePruneReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneTableSummary {
    /// Retention window in days (`0` means pruning was disabled for this table).
    pub retention_days: u64,
    /// Number of rows deleted (or eligible when `dry_run = true`).
    pub rows: u64,
    /// Number of `chunk_by_id` pages scanned.
    pub chunks: u64,
    /// `false` if the table did not exist in the operational schema.
    pub table_present: bool,
}

/// Structured output emitted by `stoke maintenance:prune --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintenancePruneReport {
    /// `true` when pruning completed without errors.
    pub ok: bool,
    /// Optional top-level error message when pruning could not run (e.g., invalid options or lock contention).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Whether this run was a non-destructive `--dry-run`.
    pub dry_run: bool,
    /// Chunk size used for `chunk_by_id` pagination.
    pub chunk_size: u64,
    /// Pruning summary for `draft_autosaves`.
    pub draft_autosaves: PruneTableSummary,
    /// Pruning summary for `webhook_deliveries`.
    pub webhook_deliveries: PruneTableSummary,
    /// Pruning summary for `audit_logs`.
    pub audit_logs: PruneTableSummary,
    /// Pruning summary for AI `agent_conversations` (via `laravel::ai::prune_conversations`).
    #[serde(default)]
    pub ai_conversations: PruneTableSummary,
}

/// Isolated CLI command pruning aged operational database records via `chunk_by_id`.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "maintenance:prune",
    alias = "stoke:maintenance:prune",
    about = "Prune expired draft autosaves, old webhook deliveries, aged audit logs, and stale AI conversations"
)]
pub struct MaintenancePruneCommand {
    /// Retention in days for `draft_autosaves` (`0` disables; defaults to STOKE_PRUNE_AUTOSAVES_DAYS or 30).
    #[arg(long)]
    pub autosaves_days: Option<u64>,

    /// Retention in days for `webhook_deliveries` (`0` disables; defaults to STOKE_PRUNE_WEBHOOK_DELIVERIES_DAYS or 30).
    #[arg(long)]
    pub webhooks_days: Option<u64>,

    /// Retention in days for `audit_logs` (`0` disables; defaults to STOKE_PRUNE_AUDIT_LOGS_DAYS or 90).
    #[arg(long)]
    pub audit_days: Option<u64>,

    /// Retention in days for AI `agent_conversations` (`0` disables; defaults to STOKE_PRUNE_AI_CONVERSATIONS_DAYS or 30).
    #[arg(long)]
    pub ai_conversations_days: Option<u64>,

    /// Keyset batch size for `chunk_by_id` (`1..=5000`, default 200).
    #[arg(long, default_value_t = DEFAULT_PRUNE_CHUNK_SIZE)]
    pub chunk_size: u64,

    /// Count eligible rows via `chunk_by_id` without deleting any records.
    #[arg(long)]
    pub dry_run: bool,

    /// Emit structured JSON summary to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl MaintenancePruneCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let as_json = self.json;
        let dry_run = self.dry_run;
        let chunk_size = self.chunk_size;
        let lock = laravel::cache::lock(PRUNE_ISOLATION_LOCK_KEY, 30.minutes())?;
        if let Some(code) = lock.get(|| execute_prune(self, console)).await? {
            return Ok(code);
        }

        let msg = "The [maintenance:prune] command is already running.";
        if as_json {
            emit_prune_error(console, true, dry_run, chunk_size, msg)
        } else {
            console.line(msg);
            Ok(1)
        }
    }
}

async fn execute_prune(cmd: MaintenancePruneCommand, console: &mut Console) -> laravel::Result<u8> {
    if cmd.chunk_size == 0 || cmd.chunk_size > MAX_PRUNE_CHUNK_SIZE {
        let msg = format!("'--chunk-size' must be between 1 and {MAX_PRUNE_CHUNK_SIZE}.");
        return emit_prune_error(console, cmd.json, cmd.dry_run, cmd.chunk_size, &msg);
    }

    let env_cfg = match laravel::resolve::<PruneRetentionConfig>().await {
        Ok(cfg) => (*cfg).clone(),
        Err(_) => PruneRetentionConfig::from_process_env(),
    };

    let autosaves_days = match resolve_retention_days(cmd.autosaves_days, &env_cfg.autosaves_days) {
        Ok(days) => days,
        Err(msg) => {
            return emit_prune_error(console, cmd.json, cmd.dry_run, cmd.chunk_size, &msg);
        }
    };
    let webhooks_days =
        match resolve_retention_days(cmd.webhooks_days, &env_cfg.webhook_deliveries_days) {
            Ok(days) => days,
            Err(msg) => {
                return emit_prune_error(console, cmd.json, cmd.dry_run, cmd.chunk_size, &msg);
            }
        };
    let audit_days = match resolve_retention_days(cmd.audit_days, &env_cfg.audit_logs_days) {
        Ok(days) => days,
        Err(msg) => {
            return emit_prune_error(console, cmd.json, cmd.dry_run, cmd.chunk_size, &msg);
        }
    };
    let ai_conversations_days = match resolve_retention_days(
        cmd.ai_conversations_days,
        &env_cfg.ai_conversations_days,
    ) {
        Ok(days) => days,
        Err(msg) => {
            return emit_prune_error(console, cmd.json, cmd.dry_run, cmd.chunk_size, &msg);
        }
    };

    let conn = db::default_connection()?;

    let draft_autosaves = if conn.schema().has_table("draft_autosaves").await? {
        prune_draft_autosaves(autosaves_days, cmd.chunk_size, cmd.dry_run).await?
    } else {
        PruneTableSummary {
            retention_days: autosaves_days,
            table_present: false,
            ..PruneTableSummary::default()
        }
    };

    let webhook_deliveries = if conn.schema().has_table("webhook_deliveries").await? {
        prune_webhook_deliveries(webhooks_days, cmd.chunk_size, cmd.dry_run).await?
    } else {
        PruneTableSummary {
            retention_days: webhooks_days,
            table_present: false,
            ..PruneTableSummary::default()
        }
    };

    let audit_logs = if conn.schema().has_table("audit_logs").await? {
        prune_audit_logs(audit_days, cmd.chunk_size, cmd.dry_run).await?
    } else {
        PruneTableSummary {
            retention_days: audit_days,
            table_present: false,
            ..PruneTableSummary::default()
        }
    };

    let ai_conversations = if conn.schema().has_table("agent_conversations").await? {
        prune_ai_conversations(ai_conversations_days, cmd.dry_run).await?
    } else {
        PruneTableSummary {
            retention_days: ai_conversations_days,
            table_present: false,
            ..PruneTableSummary::default()
        }
    };

    let report = MaintenancePruneReport {
        ok: true,
        error: None,
        dry_run: cmd.dry_run,
        chunk_size: cmd.chunk_size,
        draft_autosaves,
        webhook_deliveries,
        audit_logs,
        ai_conversations,
    };

    if cmd.json {
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize prune report: {err}"))
        })?;
        console.line(payload);
    } else {
        let verb = if report.dry_run {
            "Would prune"
        } else {
            "Pruned"
        };
        console.info(format!(
            "{verb} {} draft autosave(s), {} webhook delivery row(s), {} audit log(s), and {} AI conversation(s) (chunk_size={}).",
            report.draft_autosaves.rows,
            report.webhook_deliveries.rows,
            report.audit_logs.rows,
            report.ai_conversations.rows,
            report.chunk_size,
        ));
    }

    Ok(0)
}

fn emit_prune_error(
    console: &mut Console,
    as_json: bool,
    dry_run: bool,
    chunk_size: u64,
    message: &str,
) -> laravel::Result<u8> {
    if as_json {
        let report = MaintenancePruneReport {
            ok: false,
            error: Some(message.to_owned()),
            dry_run,
            chunk_size,
            draft_autosaves: PruneTableSummary::default(),
            webhook_deliveries: PruneTableSummary::default(),
            audit_logs: PruneTableSummary::default(),
            ai_conversations: PruneTableSummary::default(),
        };
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize prune error report: {err}"))
        })?;
        console.line(payload);
    } else {
        console.error(message);
    }
    Ok(1)
}

fn parse_retention_env_value(
    raw: Option<&str>,
    env_key: &str,
    default_days: u64,
) -> Result<u64, String> {
    let Some(raw_val) = raw else {
        return Ok(default_days);
    };
    let trimmed = raw_val.trim();
    if trimmed.is_empty() {
        return Ok(default_days);
    }
    trimmed.parse::<u64>().map_err(|_| {
        format!(
            "Invalid value '{trimmed}' for {env_key}: expected a non-negative integer number of days (or 0 to disable pruning)."
        )
    })
}

fn resolve_retention_days(
    flag: Option<u64>,
    env_value: &Result<u64, String>,
) -> Result<u64, String> {
    if let Some(days) = flag {
        return Ok(days);
    }
    env_value.clone()
}

fn cutoff_timestamp(days: u64) -> Timestamp {
    let clamped = i64::try_from(days.min(36_500)).unwrap_or(36_500);
    laravel::now().minus(clamped.days()).timestamp()
}

async fn prune_draft_autosaves(
    retention_days: u64,
    chunk_size: u64,
    dry_run: bool,
) -> laravel::Result<PruneTableSummary> {
    if retention_days == 0 {
        return Ok(PruneTableSummary {
            retention_days: 0,
            rows: 0,
            chunks: 0,
            table_present: true,
        });
    }

    let cutoff = cutoff_timestamp(retention_days);
    let mut rows_pruned = 0u64;
    let mut chunks = 0u64;
    let mut stream = DraftAutosave::query()
        .filter(DraftAutosave::updated_at.lt(cutoff))
        .chunk_by_id(chunk_size);

    while let Some(batch) = stream.try_next().await? {
        if batch.is_empty() {
            continue;
        }
        chunks += 1;
        let ids: Vec<i64> = batch.iter().map(|row| row.id).collect();
        if dry_run {
            rows_pruned += batch.len() as u64;
        } else {
            // Re-assert `updated_at < cutoff` on the DELETE itself so an editor saving a stale
            // draft between the chunk SELECT and DELETE can never lose their freshly updated work.
            let deleted = DraftAutosave::query()
                .filter(DraftAutosave::id.is_in(ids))
                .filter(DraftAutosave::updated_at.lt(cutoff))
                .delete()
                .await?;
            rows_pruned += deleted;
        }
    }

    Ok(PruneTableSummary {
        retention_days,
        rows: rows_pruned,
        chunks,
        table_present: true,
    })
}

async fn prune_webhook_deliveries(
    retention_days: u64,
    chunk_size: u64,
    dry_run: bool,
) -> laravel::Result<PruneTableSummary> {
    if retention_days == 0 {
        return Ok(PruneTableSummary {
            retention_days: 0,
            rows: 0,
            chunks: 0,
            table_present: true,
        });
    }

    let cutoff = cutoff_timestamp(retention_days);
    let mut rows_pruned = 0u64;
    let mut chunks = 0u64;
    let mut stream = WebhookDelivery::query()
        .filter(WebhookDelivery::created_at.lt(cutoff))
        .chunk_by_id(chunk_size);

    while let Some(batch) = stream.try_next().await? {
        if batch.is_empty() {
            continue;
        }
        chunks += 1;
        let ids: Vec<i64> = batch.iter().map(|row| row.id).collect();
        if dry_run {
            rows_pruned += batch.len() as u64;
        } else {
            let deleted = WebhookDelivery::query()
                .filter(WebhookDelivery::id.is_in(ids))
                .filter(WebhookDelivery::created_at.lt(cutoff))
                .delete()
                .await?;
            rows_pruned += deleted;
        }
    }

    Ok(PruneTableSummary {
        retention_days,
        rows: rows_pruned,
        chunks,
        table_present: true,
    })
}

async fn prune_audit_logs(
    retention_days: u64,
    chunk_size: u64,
    dry_run: bool,
) -> laravel::Result<PruneTableSummary> {
    if retention_days == 0 {
        return Ok(PruneTableSummary {
            retention_days: 0,
            rows: 0,
            chunks: 0,
            table_present: true,
        });
    }

    let cutoff = cutoff_timestamp(retention_days);
    let mut rows_pruned = 0u64;
    let mut chunks = 0u64;
    let mut stream = AuditLog::query()
        .filter(AuditLog::created_at.lt(cutoff))
        .chunk_by_id(chunk_size);

    while let Some(batch) = stream.try_next().await? {
        if batch.is_empty() {
            continue;
        }
        chunks += 1;
        let ids: Vec<i64> = batch.iter().map(|row| row.id).collect();
        if dry_run {
            rows_pruned += batch.len() as u64;
        } else {
            let deleted = AuditLog::query()
                .filter(AuditLog::id.is_in(ids))
                .filter(AuditLog::created_at.lt(cutoff))
                .delete()
                .await?;
            rows_pruned += deleted;
        }
    }

    Ok(PruneTableSummary {
        retention_days,
        rows: rows_pruned,
        chunks,
        table_present: true,
    })
}

async fn prune_ai_conversations(
    retention_days: u64,
    dry_run: bool,
) -> laravel::Result<PruneTableSummary> {
    if retention_days == 0 {
        return Ok(PruneTableSummary {
            retention_days: 0,
            rows: 0,
            chunks: 0,
            table_present: true,
        });
    }

    let clamped = i64::try_from(retention_days.min(36_500)).unwrap_or(36_500);
    let rows = if dry_run {
        // Match `laravel::ai::prune_conversations(clamped.days())` exact 24h-day UTC subtraction.
        let now_utc = crate::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?;
        let cutoff = crate::compat::workflow::chrono_to_jiff(
            now_utc - chrono::Duration::days(clamped),
        )?;
        db::table("agent_conversations")
            .filter(db::col("updated_at").lt(cutoff))
            .count()
            .await?
    } else {
        laravel::ai::prune_conversations(clamped.days()).await?
    };

    Ok(PruneTableSummary {
        retention_days,
        rows,
        chunks: u64::from(rows > 0),
        table_present: true,
    })
}

#[cfg(test)]
mod tests {
    use laravel::testing::prelude::*;
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn maintenance_prune_lock_contention_preserves_json_stdout_contract_and_exits_1() {
        let dir = TempDir::new().expect("temp dir");
        let app = crate::app::configure_with_root(dir.path())
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_ENV", "testing"),
                (
                    "APP_KEY",
                    "base64:dGVzdC1zdG9rZS1wcnVuZS1sb2NrLWtleS0zMmJ5dGU=",
                ),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .create();
        app.command("migrate --force").await.assert_successful();

        let (owner_tx, owner_rx) = tokio::sync::oneshot::channel::<()>();
        let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel::<()>();
        let app_for_lock = app.clone();
        let holder = tokio::spawn(async move {
            app_for_lock
                .scope(async move || {
                    let lock = laravel::cache::lock(PRUNE_ISOLATION_LOCK_KEY, 5.minutes())
                        .expect("create prune lock");
                    assert!(lock.acquire().await.expect("acquire prune lock"));
                    let _ = acquired_tx.send(());
                    let _ = owner_rx.await;
                    let _ = lock.release().await;
                })
                .await;
        });

        acquired_rx.await.expect("lock acquired");

        // 1. `--json` contention MUST exit 1 and emit strictly valid JSON to stdout.
        let blocked_json = app.command("maintenance:prune --json").await;
        blocked_json.assert_exit_code(1);
        assert!(
            blocked_json.error_output().is_empty(),
            "expected empty stderr in --json mode, got: {:?}",
            blocked_json.error_output()
        );
        let report: MaintenancePruneReport = serde_json::from_str(blocked_json.output())
            .expect("contended maintenance:prune --json must emit valid JSON");
        assert!(!report.ok);
        assert!(
            report
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("already running")
        );

        // 2. Non-JSON contention exits 1 with the human message.
        let blocked_plain = app.command("maintenance:prune").await;
        blocked_plain
            .assert_exit_code(1)
            .assert_output_contains("The [maintenance:prune] command is already running.");

        let _ = owner_tx.send(());
        holder.await.expect("lock holder finished");

        // 3. After release, command succeeds cleanly with valid JSON.
        let ok = app.command("maintenance:prune --json").await;
        ok.assert_successful();
        let ok_report: MaintenancePruneReport =
            serde_json::from_str(ok.output()).expect("valid json after lock release");
        assert!(ok_report.ok);
        assert!(ok_report.error.is_none());
    }
}
