//! Real-time Collection Entry mutation broadcast event (`T5.1`).
//!
//! Broadcasts immediately over `private-cp.collection.{handle}` whenever an entry is created,
//! updated, or published so open Collection Index tables and co-editors stay in sync.

use laravel::event::Event;

/// Broadcast immediately over private Reverb channel `cp.collection.{handle}` whenever an entry
/// in that collection is persisted.
#[derive(Debug, Clone, Event)]
#[event(broadcast(
    private = "cp.collection.{handle}",
    name = "entry.saved",
    immediately,
))]
pub struct EntrySaved {
    /// Collection handle (single dot-free segment matching `cp.collection.{handle}`).
    pub handle: String,
    /// Entry ULID.
    #[event(rename = "entryId")]
    pub entry_id: String,
    /// Multi-site handle (e.g. `"default"`, `"en"`, `"fr"`).
    pub site: String,
    /// Entry slug.
    pub slug: String,
    /// Display title for instant UI refresh / notifications.
    pub title: String,
    /// Canonical status slug (`"draft"`, `"in_review"`, `"scheduled"`, `"published"`, `"archived"`).
    pub status: String,
    /// Latest BLAKE3 `content_hash` ETag for optimistic concurrency checks (`T5.3`).
    pub etag: String,
    /// Display name of the human editor or MCP agent that saved the entry.
    #[event(rename = "updatedBy")]
    pub updated_by: Option<String>,
    /// RFC 3339 UTC timestamp when the entry was saved.
    #[event(rename = "updatedAt")]
    pub updated_at: String,
}
