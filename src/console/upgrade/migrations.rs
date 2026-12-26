//! Database migration inspection, pre-migration SQLite backup orchestration, and execution
//! for `stoke upgrade`.
//!
//! Supports both the booted host workspace (`laravel::db::migrate()`) and external `--path <DIR>`
//! workspaces (via `ScopedDatabaseConnection` + `laravel::db::using_connection(...)`, never
//! touching the host workspace's database or leaking connection pools).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use laravel::config::database::{
    ConnectionConfig as DbConnectionConfig, Source as DbSource, SqliteOptions,
};
use laravel::db;
use serde::{Deserialize, Serialize};

use crate::console::upgrade::backup::{
    BackupReport, BackupStatus, create_sqlite_backup, plan_sqlite_backup_rel_path,
    resolve_sqlite_file_path,
};
use crate::console::workspace_db::{
    ScopedDatabaseConnection, external_workspace_connection_name, is_same_workspace,
    parse_dotenv_file,
};

/// Outcome status of the database migrations phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationsStatus {
    /// All embedded Stoke migrations are already applied.
    UpToDate,
    /// Dry-run mode: one or more migrations are pending.
    Pending,
    /// Pending migrations were applied successfully.
    Migrated,
    /// Skipped by `--skip-migrations` or because no operational database is configured.
    Skipped,
}

/// Structured summary of the database migrations phase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationsReport {
    /// Outcome status.
    pub status: MigrationsStatus,
    /// Detected database driver (`sqlite`, `pgsql`, etc.) when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    /// Total migrations embedded in this Stoke binary.
    pub total_embedded: usize,
    /// Number of embedded migrations already applied before this run.
    pub previously_applied: usize,
    /// Migration names pending before execution (or still pending under `--dry-run`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<String>,
    /// Migration names applied during this run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applied_now: Vec<String>,
    /// Optional human-readable note (e.g., why migrations were skipped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Combined result of the backup + migrations steps.
#[derive(Debug, Clone)]
pub struct DatabaseUpgradeOutcome {
    pub backup: BackupReport,
    pub migrations: MigrationsReport,
}

#[derive(Debug, Clone)]
enum WorkspaceDatabaseTarget {
    /// Use the booted application's default database connection.
    Default {
        driver: String,
        sqlite_file: Option<PathBuf>,
        is_in_memory: bool,
        file_exists: bool,
    },
    /// Open an isolated named connection strictly for `--path <OTHER_DIR>`.
    External {
        driver: String,
        config: Box<DbConnectionConfig>,
        sqlite_file: Option<PathBuf>,
        file_exists: bool,
    },
    /// No operational database configured in this workspace (e.g., static-only site without `.env`).
    Unconfigured { reason: String },
}

/// Inspects pending migrations, creates a consistent pre-migration SQLite backup when applicable,
/// and applies pending migrations (unless `dry_run` or `skip_migrations` is set).
pub async fn run_database_upgrade(
    target_root: &Path,
    target_version: &str,
    skip_migrations: bool,
    no_backup: bool,
    dry_run: bool,
) -> Result<DatabaseUpgradeOutcome, String> {
    let total_embedded = super::EMBEDDED_MIGRATIONS.len();

    if skip_migrations {
        return Ok(DatabaseUpgradeOutcome {
            backup: BackupReport::skipped("skipped because --skip-migrations was passed"),
            migrations: MigrationsReport {
                status: MigrationsStatus::Skipped,
                driver: None,
                total_embedded,
                previously_applied: 0,
                pending: Vec::new(),
                applied_now: Vec::new(),
                note: Some("Skipped because --skip-migrations was passed.".to_owned()),
            },
        });
    }

    let target = resolve_workspace_database_target(target_root, dry_run).await;

    match target {
        WorkspaceDatabaseTarget::Unconfigured { reason } => Ok(DatabaseUpgradeOutcome {
            backup: BackupReport::skipped(reason.clone()),
            migrations: MigrationsReport {
                status: MigrationsStatus::Skipped,
                driver: None,
                total_embedded,
                previously_applied: 0,
                pending: Vec::new(),
                applied_now: Vec::new(),
                note: Some(reason),
            },
        }),
        WorkspaceDatabaseTarget::Default {
            driver,
            sqlite_file,
            is_in_memory,
            file_exists,
        } => {
            let applied_before = if !is_in_memory && sqlite_file.is_some() && !file_exists {
                BTreeSet::new()
            } else {
                let conn = db::default_connection()
                    .map_err(|err| format!("failed to open operational database: {err}"))?;
                fetch_applied_migrations(&conn).await?
            };

            let pending = compute_pending_migrations(&applied_before);
            let previously_applied = total_embedded.saturating_sub(pending.len());

            if pending.is_empty() {
                return Ok(DatabaseUpgradeOutcome {
                    backup: BackupReport::skipped("no pending migrations"),
                    migrations: MigrationsReport {
                        status: MigrationsStatus::UpToDate,
                        driver: Some(driver),
                        total_embedded,
                        previously_applied,
                        pending: Vec::new(),
                        applied_now: Vec::new(),
                        note: None,
                    },
                });
            }

            let backup = handle_pre_migration_backup(
                target_root,
                &driver,
                sqlite_file.as_deref(),
                file_exists,
                is_in_memory,
                target_version,
                no_backup,
                dry_run,
            )
            .await?;

            if dry_run {
                return Ok(DatabaseUpgradeOutcome {
                    backup,
                    migrations: MigrationsReport {
                        status: MigrationsStatus::Pending,
                        driver: Some(driver),
                        total_embedded,
                        previously_applied,
                        pending,
                        applied_now: Vec::new(),
                        note: None,
                    },
                });
            }

            if let Some(ref db_file) = sqlite_file
                && let Some(parent) = db_file.parent()
            {
                fs::create_dir_all(parent).map_err(|err| {
                    format!(
                        "failed to create SQLite directory '{}': {err}",
                        parent.display()
                    )
                })?;
            }

            db::migrate()
                .await
                .map_err(|err| format!("database migration failed: {err}"))?;

            let conn = db::default_connection()
                .map_err(|err| format!("failed to verify migrated database: {err}"))?;
            let applied_after = fetch_applied_migrations(&conn).await?;
            let applied_now: Vec<String> = pending
                .iter()
                .filter(|m| applied_after.contains(m.as_str()))
                .cloned()
                .collect();
            let remaining = compute_pending_migrations(&applied_after);

            Ok(DatabaseUpgradeOutcome {
                backup,
                migrations: MigrationsReport {
                    status: MigrationsStatus::Migrated,
                    driver: Some(driver),
                    total_embedded,
                    previously_applied,
                    pending: remaining,
                    applied_now,
                    note: None,
                },
            })
        }
        WorkspaceDatabaseTarget::External {
            driver,
            config,
            sqlite_file,
            file_exists,
        } => {
            let conn_name = external_workspace_connection_name("stoke_upgrade", target_root);
            let applied_before = if sqlite_file.is_some() && !file_exists {
                BTreeSet::new()
            } else {
                let probe_guard =
                    ScopedDatabaseConnection::register(conn_name.clone(), (*config).clone());
                let conn = db::connection(probe_guard.name()).map_err(|err| {
                    format!(
                        "failed to open workspace operational database at '{}': {err}",
                        target_root.display()
                    )
                })?;
                fetch_applied_migrations(&conn).await?
            };

            let pending = compute_pending_migrations(&applied_before);
            let previously_applied = total_embedded.saturating_sub(pending.len());

            if pending.is_empty() {
                return Ok(DatabaseUpgradeOutcome {
                    backup: BackupReport::skipped("no pending migrations"),
                    migrations: MigrationsReport {
                        status: MigrationsStatus::UpToDate,
                        driver: Some(driver),
                        total_embedded,
                        previously_applied,
                        pending: Vec::new(),
                        applied_now: Vec::new(),
                        note: None,
                    },
                });
            }

            let backup = handle_pre_migration_backup(
                target_root,
                &driver,
                sqlite_file.as_deref(),
                file_exists,
                false,
                target_version,
                no_backup,
                dry_run,
            )
            .await?;

            if dry_run {
                return Ok(DatabaseUpgradeOutcome {
                    backup,
                    migrations: MigrationsReport {
                        status: MigrationsStatus::Pending,
                        driver: Some(driver),
                        total_embedded,
                        previously_applied,
                        pending,
                        applied_now: Vec::new(),
                        note: None,
                    },
                });
            }

            if let Some(ref db_file) = sqlite_file
                && let Some(parent) = db_file.parent()
            {
                fs::create_dir_all(parent).map_err(|err| {
                    format!(
                        "failed to create SQLite directory '{}': {err}",
                        parent.display()
                    )
                })?;
            }

            let migrate_guard = ScopedDatabaseConnection::register(conn_name, *config);
            let scoped_name = migrate_guard.name().to_owned();
            db::using_connection(scoped_name.clone(), db::migrate())
                .await
                .map_err(|err| format!("database migration failed: {err}"))?;

            let conn = db::connection(&scoped_name)
                .map_err(|err| format!("failed to verify migrated database: {err}"))?;
            let applied_after = fetch_applied_migrations(&conn).await?;
            let applied_now: Vec<String> = pending
                .iter()
                .filter(|m| applied_after.contains(m.as_str()))
                .cloned()
                .collect();
            let remaining = compute_pending_migrations(&applied_after);

            Ok(DatabaseUpgradeOutcome {
                backup,
                migrations: MigrationsReport {
                    status: MigrationsStatus::Migrated,
                    driver: Some(driver),
                    total_embedded,
                    previously_applied,
                    pending: remaining,
                    applied_now,
                    note: None,
                },
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_pre_migration_backup(
    target_root: &Path,
    driver: &str,
    sqlite_file: Option<&Path>,
    file_exists: bool,
    is_in_memory: bool,
    target_version: &str,
    no_backup: bool,
    dry_run: bool,
) -> Result<BackupReport, String> {
    if no_backup {
        return Ok(BackupReport::skipped("skipped because --no-backup was passed"));
    }
    if is_in_memory {
        return Ok(BackupReport::skipped("in-memory SQLite database does not require a file backup"));
    }
    let Some(db_path) = sqlite_file else {
        return Ok(BackupReport::skipped(format!(
            "driver '{driver}' is not a local SQLite file; create an external database backup (e.g. pg_dump) before production migrations"
        )));
    };
    if !file_exists {
        return Ok(BackupReport::skipped(
            "SQLite database does not exist yet; a fresh database will be created",
        ));
    }

    if dry_run {
        let planned = plan_sqlite_backup_rel_path(target_root, target_version);
        return Ok(BackupReport {
            status: BackupStatus::WouldCreate,
            path: Some(planned),
            bytes: None,
            reason: None,
        });
    }

    create_sqlite_backup(target_root, db_path, target_version).await
}

async fn resolve_workspace_database_target(
    target_root: &Path,
    dry_run: bool,
) -> WorkspaceDatabaseTarget {
    if is_same_workspace(target_root).await {
        let manager = db::manager();
        let default_name = manager.default_connection_name();
        if let Ok(cfg) = manager.configuration(&default_name) {
            let base_path = laravel::config().app.base_path.clone();
            match &cfg.source {
                DbSource::Sqlite(opts) => {
                    if opts.in_memory {
                        return WorkspaceDatabaseTarget::Default {
                            driver: "sqlite".to_owned(),
                            sqlite_file: None,
                            is_in_memory: true,
                            file_exists: true,
                        };
                    }
                    let resolved = if opts.filename.is_absolute() {
                        opts.filename.clone()
                    } else {
                        base_path.join(&opts.filename)
                    };
                    let exists = resolved.is_file();
                    let has_explicit_db_config = target_root.join(".env").is_file()
                        || std::env::var_os("DATABASE_URL").is_some()
                        || std::env::var_os("DB_DATABASE").is_some();
                    if !exists && !has_explicit_db_config {
                        return WorkspaceDatabaseTarget::Unconfigured {
                            reason: "No operational database configured (.env and storage/stoke.sqlite not found).".to_owned(),
                        };
                    }
                    return WorkspaceDatabaseTarget::Default {
                        driver: "sqlite".to_owned(),
                        sqlite_file: Some(resolved),
                        is_in_memory: false,
                        file_exists: exists,
                    };
                }
                DbSource::Url(url) => {
                    if url.starts_with("sqlite:") {
                        if url.contains(":memory:") || url.contains("mode=memory") {
                            return WorkspaceDatabaseTarget::Default {
                                driver: "sqlite".to_owned(),
                                sqlite_file: None,
                                is_in_memory: true,
                                file_exists: true,
                            };
                        }
                        if let Some(resolved) = resolve_sqlite_file_path(url, &base_path) {
                            let exists = resolved.is_file();
                            let has_explicit_db_config = target_root.join(".env").is_file()
                                || std::env::var_os("DATABASE_URL").is_some()
                                || std::env::var_os("DB_DATABASE").is_some();
                            if !exists && !has_explicit_db_config {
                                return WorkspaceDatabaseTarget::Unconfigured {
                                    reason: "No operational database configured (.env and storage/stoke.sqlite not found).".to_owned(),
                                };
                            }
                            return WorkspaceDatabaseTarget::Default {
                                driver: "sqlite".to_owned(),
                                sqlite_file: Some(resolved),
                                is_in_memory: false,
                                file_exists: exists,
                            };
                        }
                    }
                    let driver = detect_driver_from_url(url, &default_name);
                    return WorkspaceDatabaseTarget::Default {
                        driver,
                        sqlite_file: None,
                        is_in_memory: false,
                        file_exists: true,
                    };
                }
                _ => {
                    return WorkspaceDatabaseTarget::Default {
                        driver: default_name,
                        sqlite_file: None,
                        is_in_memory: false,
                        file_exists: true,
                    };
                }
            }
        }
    }

    // External `--path <OTHER_DIR>` workspace: inspect `<root>/.env` and `<root>/storage/stoke.sqlite`.
    let env_path = target_root.join(".env");
    let has_dotenv = env_path.is_file();
    let dotenv = parse_dotenv_file(&env_path);
    let db_conn = dotenv
        .get("DB_CONNECTION")
        .map(String::as_str)
        .unwrap_or("sqlite");

    if let Some(url) = dotenv.get("DATABASE_URL").filter(|v| !v.trim().is_empty()) {
        if url.starts_with("sqlite:") {
            let Some(resolved) = resolve_sqlite_file_path(url, target_root) else {
                return WorkspaceDatabaseTarget::Unconfigured {
                    reason: "External workspace uses an in-memory SQLite DATABASE_URL.".to_owned(),
                };
            };
            let exists = resolved.is_file();
            let opts = SqliteOptions::new()
                .filename(&resolved)
                .create_if_missing(!dry_run);
            return WorkspaceDatabaseTarget::External {
                driver: "sqlite".to_owned(),
                config: Box::new(DbConnectionConfig::sqlite(opts)),
                sqlite_file: Some(resolved),
                file_exists: exists,
            };
        }
        let driver = detect_driver_from_url(url, db_conn);
        return WorkspaceDatabaseTarget::External {
            driver,
            config: Box::new(DbConnectionConfig::new(url.clone())),
            sqlite_file: None,
            file_exists: true,
        };
    }

    if db_conn != "sqlite" {
        return WorkspaceDatabaseTarget::Unconfigured {
            reason: format!(
                "External workspace sets DB_CONNECTION={db_conn} without DATABASE_URL in .env."
            ),
        };
    }

    let db_database = dotenv
        .get("DB_DATABASE")
        .map(String::as_str)
        .filter(|v| !v.trim().is_empty())
        .unwrap_or("storage/stoke.sqlite");

    let Some(resolved) = resolve_sqlite_file_path(db_database, target_root) else {
        return WorkspaceDatabaseTarget::Unconfigured {
            reason: "External workspace does not define a file-based SQLite database.".to_owned(),
        };
    };

    let exists = resolved.is_file();
    if !exists && !has_dotenv {
        return WorkspaceDatabaseTarget::Unconfigured {
            reason: "No operational database configured (.env and storage/stoke.sqlite not found)."
                .to_owned(),
        };
    }

    let opts = SqliteOptions::new()
        .filename(&resolved)
        .create_if_missing(!dry_run);
    WorkspaceDatabaseTarget::External {
        driver: "sqlite".to_owned(),
        config: Box::new(DbConnectionConfig::sqlite(opts)),
        sqlite_file: Some(resolved),
        file_exists: exists,
    }
}

fn detect_driver_from_url(url: &str, fallback: &str) -> String {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("postgres://") || lower.starts_with("postgresql://") {
        "pgsql".to_owned()
    } else if lower.starts_with("sqlite:") {
        "sqlite".to_owned()
    } else if lower.starts_with("mysql://") {
        "mysql".to_owned()
    } else {
        fallback.to_owned()
    }
}

fn compute_pending_migrations(applied: &BTreeSet<String>) -> Vec<String> {
    super::EMBEDDED_MIGRATIONS
        .iter()
        .filter(|&&name| !applied.contains(name))
        .map(|&name| name.to_owned())
        .collect()
}

async fn fetch_applied_migrations(conn: &db::Connection) -> Result<BTreeSet<String>, String> {
    let has_table = conn
        .schema()
        .has_table("migrations")
        .await
        .map_err(|err| format!("failed to inspect migrations table: {err}"))?;
    if !has_table {
        return Ok(BTreeSet::new());
    }

    #[derive(laravel::db::FromRow)]
    struct MigrationRow {
        migration: String,
    }

    let rows: Vec<MigrationRow> = db::query!(conn, "SELECT migration FROM migrations")
        .select_as::<MigrationRow>()
        .await
        .map_err(|err| format!("failed to read applied migrations: {err}"))?;

    Ok(rows.into_iter().map(|r| r.migration).collect())
}
