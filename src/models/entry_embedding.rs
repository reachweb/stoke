use laravel::db::Vector;
use laravel::model::model;
use laravel::time::Timestamp;

/// Operational vector embedding record for a single `(entry_id, site)` entry (`R8.1` Wave 4).
///
/// Stored strictly in operational SQL (never in flat-file Markdown/YAML) so Git diffs remain clean:
/// - **PostgreSQL:** `embedding` holds a `pgvector` `vector(1536)` with an HNSW index
///   (`embedding_blob` is `None`).
/// - **SQLite:** `embedding_blob` holds packed little-endian `f32` bytes (`embedding` is `None`).
#[model]
pub struct EntryEmbedding {
    pub id: i64,
    pub entry_id: String,
    pub collection: String,
    pub site: String,
    pub status: String,
    pub content_hash: String,
    pub provider: String,
    pub model: String,
    pub dimensions: i32,
    pub embedding: Option<Vector>,
    pub embedding_blob: Option<Vec<u8>>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
