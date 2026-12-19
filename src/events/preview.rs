//! Real-time Split-Screen Live Preview broadcast event (`T5.1`, `T5.2`).
//!
//! Broadcasts compact metadata (never full rendered HTML, keeping payloads well below Reverb's
//! `10,000`-byte `REVERB_MAX_REQUEST_SIZE` default) immediately over `private-cp.preview.{token}`
//! so `LivePreviewPane.tsx` fetches the latest snapshot and applies an `Idiomorph` DOM morph
//! without waiting on a background queue worker.

use laravel::event::Event;

/// Broadcast immediately over private Reverb channel `cp.preview.{token}` whenever a transient
/// draft preview snapshot is rendered for an editor session.
#[derive(Debug, Clone, Event)]
#[event(broadcast(
    private = "cp.preview.{token}",
    name = "preview.updated",
    immediately,
))]
pub struct PreviewUpdated {
    /// Dot-free opaque preview session token ID (ULID bound to the authenticated editor).
    pub token: String,
    /// Monotonically increasing snapshot version used to drop stale in-flight fetches.
    pub version: u64,
    /// Server-side MiniJinja render duration in microseconds.
    #[event(rename = "renderUs")]
    pub render_us: u64,
    /// Whether the transient draft currently has Blueprint validation or template warnings/errors.
    #[event(rename = "hasErrors")]
    pub has_errors: bool,
    /// RFC 3339 UTC timestamp when the preview snapshot was rendered.
    #[event(rename = "updatedAt")]
    pub updated_at: String,
}
