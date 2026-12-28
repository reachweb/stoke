use laravel::db::Transaction;

/// Operational Git sync telemetry and queued batch attribution tables (`T9.3`, `R9.1 §4.3`).
///
/// - `git_pending_mutations`: records allowlisted flat-file mutations made by CP editors, MCP
///   agents, or workflows so debounced background [`GitSyncJob`] batches preserve real human
///   `GIT_AUTHOR_*` attribution and GitHub-native `Co-authored-by:` trailers across queue hops.
/// - `git_sync_runs`: observable commit/push/PR sync telemetry rendered on `/cp/git` and pruned
///   periodically by `stoke maintenance:prune`.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("git_pending_mutations", |table| {
            table.id();
            table.string("batch_id").nullable();
            table.text("path");
            table.string("collection");
            table.string("action");
            table.string("slug");
            table.string("author_name");
            table.string("author_email");
            table.string("actor_type").default("cp_user");
            table.timestamp("created_at").use_current();

            table.index("batch_id");
            table.index("created_at");
            table.index(["batch_id", "id"]);
        })
        .await?;

    tx.schema()
        .create("git_sync_runs", |table| {
            table.id();
            table.string("run_id").unique();
            table.string("job_id").nullable();
            table.string("trigger");
            table.string("mode");
            table.string("status");
            table.string("remote");
            table.string("branch");
            table.string("target_branch").nullable();
            table.string("commit_hash").nullable();
            table.integer("commits_pushed").default(0);
            table.text("pr_url").nullable();
            table.big_integer("pr_number").nullable();
            table.text("conflicted_files").nullable();
            table
                .foreign_id("triggered_by_user_id")
                .nullable()
                .references("users")
                .null_on_delete();
            table.integer("attempts").default(0);
            table.big_integer("duration_ms").nullable();
            table.string("error_code").nullable();
            table.text("error_message").nullable();
            table.timestamp("dispatched_at").use_current();
            table.timestamp("completed_at").nullable();
            table.timestamps();

            table.index("job_id");
            table.index("status");
            table.index("created_at");
            table.index("triggered_by_user_id");
        })
        .await?;

    Ok(())
}
