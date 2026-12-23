//! RBAC-scoped CMS tool bridge for [`crate::ai::agents::StokeEditorialAgent`] (`R8.1` Wave 5).

pub mod cms_bridge;

pub use cms_bridge::{
    EditorSession, check_broken_links, delete_entry, get_blueprint, get_entry, list_assets,
    list_collections, query_entries, search_content, update_asset_meta, upsert_entry_draft,
    validate_project,
};
