use laravel::db::{Driver, Transaction};

/// Dual-driver operational vector embeddings storage (`R8.1` Wave 4).
///
/// - **PostgreSQL with `pgvector`:** enables/detects the `vector` extension (inside a nested
///   savepoint so missing extension packages or unprivileged roles never abort the migration) and
///   stores native `vector(1536)` embeddings with an HNSW cosine similarity index alongside a
///   nullable `embedding_blob` column.
/// - **Vanilla PostgreSQL (without `pgvector`) & SQLite:** falls back gracefully to a nullable
///   `TEXT` `embedding` column plus packed little-endian `f32` bytes in `embedding_blob` (`BYTEA`
///   / `BLOB`) so all migrations succeed on vanilla PostgreSQL and semantic search runs exact
///   chunked cosine similarity seamlessly.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let driver = tx.driver();
    let use_pgvector = if driver == Driver::Postgres {
        let already_ready: bool = tx
            .query(
                "SELECT EXISTS (SELECT 1 FROM pg_extension WHERE extname = 'vector') \
                 AND to_regtype('vector') IS NOT NULL",
            )
            .scalar()
            .await?
            .unwrap_or(false);

        if already_ready {
            true
        } else {
            let mut savepoint = tx.begin().await?;
            match savepoint.schema().ensure_vector_extension().await {
                Ok(()) => {
                    savepoint.commit().await?;
                    tx.query("SELECT to_regtype('vector') IS NOT NULL")
                        .scalar()
                        .await?
                        .unwrap_or(false)
                }
                Err(err) => {
                    savepoint.rollback().await?;
                    tracing::warn!(
                        error = %err,
                        "pgvector extension is unavailable or lacks CREATE EXTENSION privilege; \
                         creating entry_embeddings with embedding_blob fallback"
                    );
                    false
                }
            }
        }
    } else {
        false
    };

    tx.schema()
        .create("entry_embeddings", |table| {
            table.id();
            table.string("entry_id");
            table.string("collection");
            table.string("site");
            table.string("status");
            table.string("content_hash");
            table.string("provider");
            table.string("model");
            table.integer("dimensions");

            if use_pgvector {
                table.vector("embedding", 1536).nullable().index();
                table.binary("embedding_blob").nullable();
            } else {
                table.text("embedding").nullable();
                table.binary("embedding_blob").nullable();
            }

            table.timestamps();

            table.unique(["entry_id", "site"]);
            table.index(["collection", "site", "status"]);
        })
        .await?;

    Ok(())
}
