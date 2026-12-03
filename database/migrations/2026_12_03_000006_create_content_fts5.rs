use laravel::db::{AnyTransaction, Driver};

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    match tx.driver() {
        Driver::Sqlite => {
            tx.query(
                "CREATE VIRTUAL TABLE content_fts USING fts5(\
                    entry_id UNINDEXED, \
                    collection UNINDEXED, \
                    site UNINDEXED, \
                    title, \
                    slug, \
                    body_text, \
                    tokenize='porter unicode61'\
                )",
            )
            .statement()
            .await?;
        }
        Driver::Postgres => {
            tx.query(
                "CREATE TABLE content_fts (\
                    entry_id TEXT NOT NULL, \
                    collection TEXT NOT NULL, \
                    site TEXT NOT NULL, \
                    title TEXT NOT NULL, \
                    slug TEXT NOT NULL, \
                    body_text TEXT NOT NULL, \
                    search_tsv tsvector GENERATED ALWAYS AS (\
                        setweight(to_tsvector('english', coalesce(title, '')), 'A') || \
                        setweight(to_tsvector('english', coalesce(slug, '')), 'B') || \
                        setweight(to_tsvector('english', coalesce(body_text, '')), 'C')\
                    ) STORED, \
                    PRIMARY KEY (entry_id, site)\
                )",
            )
            .statement()
            .await?;

            tx.query(
                "CREATE INDEX content_fts_search_tsv_gin_index ON content_fts USING GIN (search_tsv)",
            )
            .statement()
            .await?;

            tx.query(
                "CREATE INDEX content_fts_collection_site_index ON content_fts (collection, site)",
            )
            .statement()
            .await?;
        }
        _ => {
            tx.schema()
                .create("content_fts", |table| {
                    table.string("entry_id");
                    table.string("collection");
                    table.string("site");
                    table.string("title");
                    table.string("slug");
                    table.text("body_text");

                    table.primary(["entry_id", "site"]);
                    table.index(["collection", "site"]);
                })
                .await?;
        }
    }

    Ok(())
}
