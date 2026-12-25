use laravel::db::Transaction;

/// Operational AI proposal staging table (`R8.1` Wave 6).
///
/// Stores pending/approved/rejected built-in AI proposals (bulk raster alt-text updates and SEO
/// metadata proposals) strictly in operational SQL so flat-file `.meta/*.yaml` sidecars and
/// Markdown entries remain completely untouched until a human editor approves them in AI / MCP Inbox.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("ai_proposals", |table| {
            table.id();
            table.string("kind");
            table.string("status").default("pending");
            table.text("target_key");
            table.string("collection").nullable();
            table.string("site").nullable();
            table.text("payload_json");
            table
                .foreign_id("requested_by_user_id")
                .nullable()
                .references("users")
                .null_on_delete();
            table
                .foreign_id("decided_by_user_id")
                .nullable()
                .references("users")
                .null_on_delete();
            table.timestamp("decided_at").nullable();
            table.timestamps();

            table.index(["status", "id"]);
            table.index(["kind", "status", "id"]);
            table.index(["target_key", "kind", "status"]);
            table.index("requested_by_user_id");
            table.index("decided_by_user_id");
        })
        .await?;

    Ok(())
}
