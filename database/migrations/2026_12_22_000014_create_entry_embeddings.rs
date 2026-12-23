use laravel::db::{Driver, Transaction};

/// Dual-driver operational vector embeddings storage (`R8.1` Wave 4).
///
/// - **PostgreSQL (`pgvector`):** ensures the `vector` extension and stores native `vector(1536)`
///   embeddings with an HNSW cosine similarity index (`table.vector("embedding", 1536).index()`).
/// - **SQLite (and fallback drivers):** stores packed little-endian `f32` bytes in
///   `embedding_blob` (`BLOB`) alongside a nullable `embedding` column kept `NULL` so the shared
///   [`crate::models::EntryEmbedding`] model decodes cleanly across both drivers.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let driver = tx.driver();
    if driver == Driver::Postgres {
        tx.schema().ensure_vector_extension().await?;
    }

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

            match driver {
                Driver::Postgres => {
                    table.vector("embedding", 1536).nullable().index();
                    table.binary("embedding_blob").nullable();
                }
                _ => {
                    table.text("embedding").nullable();
                    table.binary("embedding_blob").nullable();
                }
            }

            table.timestamps();

            table.unique(["entry_id", "site"]);
            table.index(["collection", "site", "status"]);
        })
        .await?;

    Ok(())
}
