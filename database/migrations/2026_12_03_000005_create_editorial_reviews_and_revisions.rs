use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("editorial_reviews", |table| {
            table.id();
            table.string("entry_id").index();
            table.string("collection");
            table.string("site");
            table.string("workflow_run_id").nullable();
            table.string("status").default("pending");
            table
                .foreign_id("author_id")
                .nullable()
                .references("users")
                .null_on_delete();
            table
                .foreign_id("reviewer_id")
                .nullable()
                .references("users")
                .null_on_delete();
            table.text("notes").nullable();
            table.timestamp("decided_at").nullable();
            table.timestamps();

            table.index(["collection", "site", "status"]);
            table.index("workflow_run_id");
            table.index("author_id");
            table.index("reviewer_id");
        })
        .await?;

    tx.schema()
        .create("revisions", |table| {
            table.id();
            table.string("entry_id");
            table.string("collection");
            table.string("site");
            table.string("content_hash");
            table.text("yaml_snapshot");
            table
                .foreign_id("author_id")
                .nullable()
                .references("users")
                .null_on_delete();
            table.string("message").nullable();
            table.timestamp("created_at").use_current();

            table.index(["entry_id", "created_at"]);
            table.index(["entry_id", "content_hash"]);
            table.index("author_id");
        })
        .await?;

    Ok(())
}
