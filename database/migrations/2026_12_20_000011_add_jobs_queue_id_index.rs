use laravel::db::Transaction;

/// Forward-only migration upgrading existing `v0.1.5` `jobs` tables from the single-column
/// `jobs_queue_index (queue)` index to `laravel-rust v0.2+`'s composite `jobs_queue_id_index
/// (queue, id)` index.
///
/// Idempotent on fresh `v0.4.0` installs where `2026_12_20_000010_create_queue_tables.rs`
/// already created `jobs(queue, id)`.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if !tx.schema().has_table("jobs").await? {
        return Ok(());
    }

    if !tx.schema().has_index("jobs", ["queue", "id"]).await? {
        tx.schema()
            .alter("jobs", |table| {
                table.index(["queue", "id"]);
            })
            .await?;
    }

    if tx.schema().has_index("jobs", "jobs_queue_index").await? {
        tx.schema()
            .alter("jobs", |table| {
                table.drop_index("jobs_queue_index");
            })
            .await?;
    }

    Ok(())
}
