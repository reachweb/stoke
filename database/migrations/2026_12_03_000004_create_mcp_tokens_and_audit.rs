use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("mcp_tokens", |table| {
            table.id();
            table
                .foreign_id("user_id")
                .nullable()
                .references("users")
                .null_on_delete();
            table.string("name");
            table.string("token_hash").unique();
            table.string("token_prefix");
            table.json("scopes").default("[]");
            table.boolean("draft_only").default(false);
            table.integer("rate_limit_rpm").default(120);
            table.timestamp("last_used_at").nullable();
            table.timestamp("expires_at").nullable();
            table.timestamp("revoked_at").nullable();
            table.timestamps();

            table.index("user_id");
        })
        .await?;

    tx.schema()
        .create("audit_logs", |table| {
            table.id();
            table.string("actor_type");
            table.string("actor_id").nullable();
            table.string("transport").nullable();
            table.string("action");
            table.string("target_path").nullable();
            table.text("diff_summary").nullable();
            table.string("before_hash").nullable();
            table.string("after_hash").nullable();
            table.string("outcome");
            table.big_integer("duration_ms").nullable();
            table.timestamp("created_at").use_current();

            table.index(["actor_type", "actor_id"]);
            table.index("action");
            table.index("target_path");
            table.index("created_at");
        })
        .await?;

    Ok(())
}
