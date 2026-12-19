use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    // 1. Active scheduled publishing state per `(entry_id, site)` (`T5.4`, `R5.1 §2.2`).
    //    Stores a deterministic `schedule_nonce` + `workflow_run_id` so rescheduled or reverted
    //    `ScheduledPublishWorkflow` runs become 100% idempotent no-ops across restarts.
    tx.schema()
        .create("entry_schedules", |table| {
            table.id();
            table.string("entry_id");
            table.string("collection");
            table.string("site");
            table.string("schedule_nonce");
            table.string("workflow_run_id").nullable();
            table.timestamp("scheduled_at");
            table
                .foreign_id("created_by")
                .nullable()
                .references("users")
                .null_on_delete();
            table.timestamps();

            table.unique(["entry_id", "site"]);
            table.index(["collection", "site"]);
            table.index("schedule_nonce");
            table.index("workflow_run_id");
            table.index("created_by");
        })
        .await?;

    // 2. Extend `editorial_reviews` with reviewer `feedback` and base snapshot metadata (`T5.4`).
    //    Preserves the author's submission note in `notes` while storing reviewer request-changes
    //    feedback separately in `feedback`. Portable across SQLite and PostgreSQL.
    tx.query("ALTER TABLE editorial_reviews ADD COLUMN feedback TEXT")
        .statement()
        .await?;
    tx.query("ALTER TABLE editorial_reviews ADD COLUMN base_etag TEXT")
        .statement()
        .await?;
    tx.query("ALTER TABLE editorial_reviews ADD COLUMN base_revision_id BIGINT")
        .statement()
        .await?;

    // 3. Per-field origin-change tracking for multi-site localizations (`T5.8`).
    //    Keeps operational `Outdated` flags and origin previous/current diff snapshots strictly
    //    in SQL so flat-file Markdown/YAML entries never suffer Git diff pollution.
    tx.schema()
        .create("entry_localization_field_states", |table| {
            table.id();
            table.string("entry_id");
            table.string("origin_entry_id");
            table.string("collection");
            table.string("site");
            table.string("field_handle");
            table.boolean("is_outdated").default(true);
            table.text("origin_previous_json").nullable();
            table.text("origin_current_json").nullable();
            table.timestamp("origin_updated_at");
            table.string("origin_updated_by").nullable();
            table.timestamp("acknowledged_at").nullable();
            table
                .foreign_id("acknowledged_by")
                .nullable()
                .references("users")
                .null_on_delete();
            table.timestamps();

            table.unique(["entry_id", "field_handle"]);
            table.index(["origin_entry_id", "is_outdated"]);
            table.index(["entry_id", "is_outdated"]);
            table.index(["collection", "site"]);
        })
        .await?;

    Ok(())
}
