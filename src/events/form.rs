//! Real-time Form submission broadcast events for the Control Panel Forms Index & Submissions
//! Inbox (Reverb `.live()`, `T11.3`, `T11.8`).
//!
//! Zero visitor PII (names, emails, field answers, IP addresses) is ever placed on the broadcast
//! wire — subscribers receive only safe metadata to trigger RBAC-filtered Inertia `.live()`
//! prop reloads.

use laravel::event::Event;

/// Broadcast immediately over `private-cp.forms.{handle}` whenever a submission is recorded
/// or triaged for that form.
#[derive(Debug, Clone, Event)]
#[event(broadcast(
    private = "cp.forms.{handle}",
    name = "form.submitted",
    immediately,
))]
pub struct FormSubmitted {
    /// Form handle (single dot-free segment matching `cp.forms.{handle}`).
    pub handle: String,
    /// Public submission ULID (`sub_...`).
    #[event(rename = "submissionId")]
    pub submission_id: String,
    /// Status (`"unread"`, `"spam"`, `"read"`, `"replied"`, `"archived"`).
    pub status: String,
    /// Whether this event represents a quarantined spam item.
    #[event(rename = "isSpam")]
    pub is_spam: bool,
    /// RFC 3339 UTC timestamp.
    #[event(rename = "createdAt")]
    pub created_at: String,
}

/// Broadcast immediately over `private-cp.forms` so the Studio Rail unread counter and Forms
/// Index page stay live across all forms without leaking form field data.
#[derive(Debug, Clone, Event)]
#[event(broadcast(
    private = "cp.forms",
    name = "form.inbox.updated",
    immediately,
))]
pub struct FormInboxUpdated {
    /// Form handle that changed.
    pub handle: String,
    /// Whether the update was a quarantined spam item.
    #[event(rename = "isSpam")]
    pub is_spam: bool,
    /// RFC 3339 UTC timestamp.
    #[event(rename = "updatedAt")]
    pub updated_at: String,
}
