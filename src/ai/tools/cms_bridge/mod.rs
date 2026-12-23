//! RBAC-scoped CMS tool bridge for [`crate::ai::agents::StokeEditorialAgent`] (`R8.1` Wave 5).
//!
//! Decomposed by responsibility:
//! - [`session`]: [`EditorSession`] carrying live Control Panel RBAC permissions and workspace policy.
//! - [`read`]: 8 concurrent read tools (`list_collections`, `get_blueprint`, `query_entries`,
//!   `get_entry`, `search_content`, `validate_project`, `check_broken_links`, `list_assets`).
//! - [`write`]: 3 approval-gated write tools (`upsert_entry_draft`, `delete_entry`,
//!   `update_asset_meta`) plus live approval reason evaluation.
//! - [`invariants`]: Shared V2.3 lineage/live guards, backlinks, diagnostic RBAC scoping, error
//!   mapping, and synchronous asset sidecar inspection.

mod invariants;
mod read;
mod session;
mod write;

pub use read::*;
pub use session::EditorSession;
pub use write::*;
