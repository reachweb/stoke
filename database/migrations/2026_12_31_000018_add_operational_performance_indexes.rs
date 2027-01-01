use laravel::db::Transaction;

/// Additive composite operational indexes eliminating full-table scans on high-frequency
/// Control Panel shared-prop counts, revision histories, audit logs, AI proposals, and
/// SQLite semantic vector scans.
///
/// Idempotent across both SQLite and PostgreSQL via `has_table` / `has_index` guards.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if tx.schema().has_table("editorial_reviews").await?
        && !tx
            .schema()
            .has_index("editorial_reviews", ["status", "site", "created_at"])
            .await?
    {
        tx.schema()
            .alter("editorial_reviews", |table| {
                table.index(["status", "site", "created_at"]);
            })
            .await?;
    }

    if tx.schema().has_table("revisions").await?
        && !tx
            .schema()
            .has_index("revisions", ["entry_id", "collection", "site", "id"])
            .await?
    {
        tx.schema()
            .alter("revisions", |table| {
                table.index(["entry_id", "collection", "site", "id"]);
            })
            .await?;
    }

    if tx.schema().has_table("audit_logs").await?
        && !tx
            .schema()
            .has_index("audit_logs", ["actor_type", "outcome", "id"])
            .await?
    {
        tx.schema()
            .alter("audit_logs", |table| {
                table.index(["actor_type", "outcome", "id"]);
            })
            .await?;
    }

    if tx.schema().has_table("ai_proposals").await?
        && !tx
            .schema()
            .has_index("ai_proposals", ["kind", "status", "collection"])
            .await?
    {
        tx.schema()
            .alter("ai_proposals", |table| {
                table.index(["kind", "status", "collection"]);
            })
            .await?;
    }

    if tx.schema().has_table("entry_embeddings").await?
        && !tx
            .schema()
            .has_index(
                "entry_embeddings",
                ["status", "provider", "model", "dimensions", "id"],
            )
            .await?
    {
        tx.schema()
            .alter("entry_embeddings", |table| {
                table.index(["status", "provider", "model", "dimensions", "id"]);
            })
            .await?;
    }

    Ok(())
}
