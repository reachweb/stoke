//! `stoke maintenance:prune` isolated scheduled console command (`R7.1` Wave 4).
//!
//! Prunes expired `draft_autosaves`, historical `webhook_deliveries`, and aged `audit_logs`
//! using keyset-paginated `Model::query()...chunk_by_id(chunk_size)` streams so large tables
//! are cleaned with bounded memory and zero OFFSET-skip anomalies.

use laravel::config::Env;
use laravel::console::{Console, clap};
use laravel::db;
use laravel::stream::TryStreamExt;
use laravel::time::{Dates as _, Span, Timestamp, ToSpan};
use serde::{Deserialize, Serialize};

use crate::models::{AuditLog, DraftAutosave, WebhookDelivery};

/// Environment variable configuring `draft_autosaves` retention in days (`0` disables).
pub const ENV_PRUNE_AUTOSAVES_DAYS: &str = "STOKE_PRUNE_AUTOSAVES_DAYS";

/// Environment variable configuring `webhook_deliveries` retention in days (`0` disables).
pub const ENV_PRUNE_WEBHOOK_DELIVERIES_DAYS: &str = "STOKE_PRUNE_WEBHOOK_DELIVERIES_DAYS";

/// Environment variable configuring `audit_logs` retention in days (`0` disables).
pub const ENV_PRUNE_AUDIT_LOGS_DAYS: &str = "STOKE_PRUNE_AUDIT_LOGS_DAYS";

/// Default retention window (days) for provisional `draft_autosaves`.
pub const DEFAULT_PRUNE_AUTOSAVES_DAYS: u64 = 30;

/// Default retention window (days) for historical `webhook_deliveries`.
pub const DEFAULT_PRUNE_WEBHOOK_DELIVERIES_DAYS: u64 = 30;

/// Default retention window (days) for `audit_logs` (`0` disables pruning).
pub const DEFAULT_PRUNE_AUDIT_LOGS_DAYS: u64 = 90;

/// Default keyset batch size passed to `chunk_by_id`.
pub const DEFAULT_PRUNE_CHUNK_SIZE: u64 = 200;

const MAX_PRUNE_CHUNK_SIZE: u64 = 5_000;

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
}

impl Default for PruneRetentionConfig {
    fn default() -> Self {
        Self {
            autosaves_days: Ok(DEFAULT_PRUNE_AUTOSAVES_DAYS),
            webhook_deliveries_days: Ok(DEFAULT_PRUNE_WEBHOOK_DELIVERIES_DAYS),
            audit_logs_days: Ok(DEFAULT_PRUNE_AUDIT_LOGS_DAYS),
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
}

/// Isolated CLI command pruning aged operational database records via `chunk_by_id`.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "maintenance:prune",
    alias = "stoke:maintenance:prune",
    about = "Prune expired draft autosaves, old webhook deliveries, and aged audit logs via chunk_by_id"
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

#[laravel::console::command(isolated, isolated_exit_code = 0)]
impl MaintenancePruneCommand {
    fn isolation_lock_expires_at(&self) -> Span {
        30.minutes()
    }

    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if self.chunk_size == 0 || self.chunk_size > MAX_PRUNE_CHUNK_SIZE {
            console.error(format!(
                "'--chunk-size' must be between 1 and {MAX_PRUNE_CHUNK_SIZE}."
            ));
            return Ok(1);
        }

        let env_cfg = match laravel::resolve::<PruneRetentionConfig>().await {
            Ok(cfg) => (*cfg).clone(),
            Err(_) => PruneRetentionConfig::from_process_env(),
        };

        let autosaves_days = match resolve_retention_days(self.autosaves_days, &env_cfg.autosaves_days) {
            Ok(days) => days,
            Err(msg) => {
                console.error(msg);
                return Ok(1);
            }
        };
        let webhooks_days =
            match resolve_retention_days(self.webhooks_days, &env_cfg.webhook_deliveries_days) {
                Ok(days) => days,
                Err(msg) => {
                    console.error(msg);
                    return Ok(1);
                }
            };
        let audit_days = match resolve_retention_days(self.audit_days, &env_cfg.audit_logs_days) {
            Ok(days) => days,
            Err(msg) => {
                console.error(msg);
                return Ok(1);
            }
        };

        let conn = db::default_connection()?;

        let draft_autosaves = if conn.schema().has_table("draft_autosaves").await? {
            prune_draft_autosaves(autosaves_days, self.chunk_size, self.dry_run).await?
        } else {
            PruneTableSummary {
                retention_days: autosaves_days,
                table_present: false,
                ..PruneTableSummary::default()
            }
        };

        let webhook_deliveries = if conn.schema().has_table("webhook_deliveries").await? {
            prune_webhook_deliveries(webhooks_days, self.chunk_size, self.dry_run).await?
        } else {
            PruneTableSummary {
                retention_days: webhooks_days,
                table_present: false,
                ..PruneTableSummary::default()
            }
        };

        let audit_logs = if conn.schema().has_table("audit_logs").await? {
            prune_audit_logs(audit_days, self.chunk_size, self.dry_run).await?
        } else {
            PruneTableSummary {
                retention_days: audit_days,
                table_present: false,
                ..PruneTableSummary::default()
            }
        };

        let report = MaintenancePruneReport {
            ok: true,
            dry_run: self.dry_run,
            chunk_size: self.chunk_size,
            draft_autosaves,
            webhook_deliveries,
            audit_logs,
        };

        if self.json {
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
                "{verb} {} draft autosave(s), {} webhook delivery row(s), and {} audit log(s) (chunk_size={}).",
                report.draft_autosaves.rows,
                report.webhook_deliveries.rows,
                report.audit_logs.rows,
                report.chunk_size,
            ));
        }

        Ok(0)
    }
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
