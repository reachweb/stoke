use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("webhook_deliveries", |table| {
            table.id();
            table.string("delivery_id").unique();
            table.string("job_id").nullable();
            table.string("endpoint_id");
            table.string("event");
            table.string("status");
            table.integer("http_status").nullable();
            table.integer("attempts").default(0);
            table.big_integer("duration_ms").nullable();
            table.text("error_message").nullable();
            table.timestamp("dispatched_at").use_current();
            table.timestamp("completed_at").nullable();
            table.timestamps();

            table.index("job_id");
            table.index("endpoint_id");
            table.index("status");
            table.index("created_at");
        })
        .await?;

    Ok(())
}
