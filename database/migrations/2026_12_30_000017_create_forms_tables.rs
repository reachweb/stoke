use laravel::db::Transaction;

/// Operational Forms Engine tables (`T11.2`, `R11.1 §5.1`).
///
/// Stores visitor submissions, private/ephemeral file upload records, queued Connect delivery
/// receipts (email, Slack, webhooks), and internal editorial notes strictly in operational SQL
/// so zero visitor PII or untrusted uploads ever touch Git flat files or `public/`.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("form_submissions", |table| {
            table.id();
            table.string("submission_id").unique();
            table.string("form_handle");
            table.string("site").default("default");
            table.string("entry_id").nullable();
            table.text("origin_uri").nullable();
            table.string("status").default("unread");
            table.text("spam_reasons_json").nullable();
            table.text("data_json");
            table.text("search_text").default("");
            table.string("ip_hash_or_addr").nullable();
            table.text("user_agent").nullable();
            table
                .foreign_id("user_id")
                .nullable()
                .references("users")
                .null_on_delete();
            table.timestamp("connect_dispatched_at").nullable();
            table.timestamps();

            table.index("entry_id");
            table.index("user_id");
            table.index(["form_handle", "status", "id"]);
            table.index(["form_handle", "entry_id", "status", "id"]);
            table.index(["form_handle", "created_at"]);
            table.index(["status", "created_at"]);
        })
        .await?;

    tx.schema()
        .create("form_submission_files", |table| {
            table.id();
            table.string("file_id").unique();
            table
                .foreign_id("submission_id")
                .nullable()
                .references("form_submissions")
                .cascade_on_delete();
            table.string("form_handle");
            table.string("field_handle");
            table.string("original_name");
            table.text("stored_path");
            table.string("mime_type");
            table.big_integer("size_bytes");
            table.string("sha256");
            table.string("storage_mode").default("private");
            table.timestamp("ephemeral_expires_at").nullable();
            table.timestamp("deleted_at").nullable();
            table.timestamp("created_at").use_current();

            table.index("submission_id");
            table.index(["form_handle", "created_at"]);
            table
                .index(["storage_mode", "deleted_at", "ephemeral_expires_at"])
                .name("form_submission_files_ephemeral_idx");
        })
        .await?;

    tx.schema()
        .create("form_deliveries", |table| {
            table.id();
            table.string("delivery_id").unique();
            table
                .foreign_id("submission_id")
                .nullable()
                .references("form_submissions")
                .cascade_on_delete();
            table.string("form_handle");
            table.string("channel");
            table.string("rule_id");
            table.string("rule_name");
            table.string("target_summary");
            table.string("status").default("pending");
            table.integer("attempts").default(0);
            table.integer("http_status").nullable();
            table.text("provider_message_id").nullable();
            table.text("error_message").nullable();
            table.string("idempotency_key").nullable().unique();
            table.timestamp("dispatched_at").use_current();
            table.timestamp("completed_at").nullable();
            table.timestamps();

            table.index(["submission_id", "id"]);
            table.index(["form_handle", "status", "created_at"]);
        })
        .await?;

    tx.schema()
        .create("form_submission_notes", |table| {
            table.id();
            table
                .foreign_id("submission_id")
                .references("form_submissions")
                .cascade_on_delete();
            table
                .foreign_id("user_id")
                .nullable()
                .references("users")
                .null_on_delete();
            table.string("author_name");
            table.text("body");
            table.timestamps();

            table.index(["submission_id", "id"]);
            table.index("user_id");
        })
        .await?;

    Ok(())
}
