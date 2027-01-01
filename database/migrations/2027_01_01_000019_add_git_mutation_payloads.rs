use laravel::db::Transaction;

/// Additive durable mutation payload columns on `git_pending_mutations` (`T12.7`).
///
/// Enables stateless HTTPS GitHub Git Data API sync across ephemeral web and worker pods
/// (e.g. Laravel Cloud) where the worker processing `GitSyncJob` does not share a local disk or
/// `.git` directory with the web container that accepted the edit.
///
/// Idempotent across both SQLite and PostgreSQL via `has_table` / `has_column` guards.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if !tx.schema().has_table("git_pending_mutations").await? {
        return Ok(());
    }

    if !tx
        .schema()
        .has_column("git_pending_mutations", "operation")
        .await?
    {
        tx.schema()
            .alter("git_pending_mutations", |table| {
                table.string("operation").nullable();
            })
            .await?;
    }

    if !tx
        .schema()
        .has_column("git_pending_mutations", "content_base64")
        .await?
    {
        tx.schema()
            .alter("git_pending_mutations", |table| {
                table.text("content_base64").nullable();
            })
            .await?;
    }

    if !tx
        .schema()
        .has_column("git_pending_mutations", "content_storage_key")
        .await?
    {
        tx.schema()
            .alter("git_pending_mutations", |table| {
                table.text("content_storage_key").nullable();
            })
            .await?;
    }

    if !tx
        .schema()
        .has_column("git_pending_mutations", "content_sha256")
        .await?
    {
        tx.schema()
            .alter("git_pending_mutations", |table| {
                table.string("content_sha256").nullable();
            })
            .await?;
    }

    Ok(())
}
