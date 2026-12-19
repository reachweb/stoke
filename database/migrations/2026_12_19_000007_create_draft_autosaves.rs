use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("draft_autosaves", |table| {
            table.id();
            table.string("entry_id");
            table.string("collection");
            table.string("site");
            table
                .foreign_id("user_id")
                .references("users")
                .cascade_on_delete();
            table.string("base_etag").nullable();
            table.text("payload_json");
            table.string("content_hash");
            table.timestamps();

            table.unique(["entry_id", "user_id"]);
            table.index(["collection", "site"]);
            table.index("user_id");
        })
        .await?;

    Ok(())
}
