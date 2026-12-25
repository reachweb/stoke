//! Control Panel editor session and fine-grained RBAC helpers for AI tools.

use stoke_core::store::ContentGraph;

use crate::models::{Role, User};

/// Collection permissions granting read visibility to a collection and its entries.
const COLLECTION_VIEW_PERMS: &[&str] = &[
    "entries.view",
    "entries.edit",
    "entries.create",
    "entries.publish",
];

/// Authenticated Control Panel session context carried by [`crate::ai::agents::StokeEditorialAgent`]
/// so every tool enforces the invoking user's exact CP [`Role`] permissions and workspace policies.
#[derive(Debug, Clone)]
pub struct EditorSession {
    /// Authenticated `users.id` primary key.
    pub user_id: i64,
    /// Whether the user has unconditional super-admin privileges.
    pub is_super_admin: bool,
    /// Loaded RBAC roles attached to the user.
    pub roles: Vec<Role>,
    /// Active multi-site handle selected in the Control Panel (or default configured site).
    pub active_site: String,
    /// Whether workspace `ai.draft_only_policy` holds AI writes for approval/review and blocks
    /// live publishing.
    pub draft_only_policy: bool,
}

impl EditorSession {
    /// Returns `true` when this session grants `permission` within optional `scope`.
    #[must_use]
    pub fn can(&self, permission: &str, scope: Option<&str>) -> bool {
        if !User::permission_matches("*", permission, scope) {
            return false;
        }
        if self.is_super_admin {
            return true;
        }
        self.roles.iter().any(|role| {
            role.permissions_iter()
                .any(|granted| User::permission_matches(granted, permission, scope))
        })
    }

    /// Returns `true` when this session grants any permission in `permissions` for `scope`.
    #[must_use]
    pub fn can_any(&self, permissions: &[&str], scope: Option<&str>) -> bool {
        permissions.iter().any(|perm| self.can(perm, scope))
    }

    /// Whether the user may view entries and metadata in `collection`.
    #[must_use]
    pub fn can_view_collection(&self, collection: &str) -> bool {
        self.can_any(COLLECTION_VIEW_PERMS, Some(collection))
    }

    /// Whether the user may create new entries in `collection`.
    #[must_use]
    pub fn can_create_collection(&self, collection: &str) -> bool {
        self.can_any(&["entries.create", "entries.edit"], Some(collection))
    }

    /// Whether the user may edit existing entries in `collection`.
    #[must_use]
    pub fn can_edit_collection(&self, collection: &str) -> bool {
        self.can("entries.edit", Some(collection))
    }

    /// Whether the user may publish or mutate live/scheduled entries in `collection`.
    #[must_use]
    pub fn can_publish_collection(&self, collection: &str) -> bool {
        self.can("entries.publish", Some(collection))
    }

    /// Whether the user may delete entries in `collection`.
    #[must_use]
    pub fn can_delete_collection(&self, collection: &str) -> bool {
        self.can("entries.delete", Some(collection))
    }

    /// Returns `true` when the user holds `entries.delete` for at least one collection in `graph`.
    #[must_use]
    pub fn has_any_delete_access(&self, graph: &ContentGraph) -> bool {
        self.is_super_admin
            || graph
                .collections
                .keys()
                .any(|col| self.can_delete_collection(col))
    }

    /// Whether the user may view or edit a Global set by `handle`.
    #[must_use]
    pub fn can_view_global(&self, handle: &str) -> bool {
        !handle.is_empty() && self.can_any(&["globals.view", "globals.edit"], Some(handle))
    }

    /// Whether the user may view or edit a Taxonomy by `handle`.
    #[must_use]
    pub fn can_view_taxonomy(&self, handle: &str) -> bool {
        !handle.is_empty()
            && self.can_any(
                &["taxonomies.view", "taxonomies.edit", "taxonomies.manage"],
                Some(handle),
            )
    }

    /// Whether the user may view or edit a Navigation tree by `handle`.
    #[must_use]
    pub fn can_view_navigation(&self, handle: &str) -> bool {
        !handle.is_empty()
            && self.can_any(
                &["navigations.view", "navigations.edit", "navigations.manage"],
                Some(handle),
            )
    }

    /// Whether the user may list or inspect media assets.
    #[must_use]
    pub fn can_view_assets(&self) -> bool {
        self.can_any(
            &["assets.view", "assets.upload", "assets.edit", "assets.manage"],
            None,
        )
    }

    /// Whether the user may edit media asset metadata sidecars (`.meta/*.yaml`).
    #[must_use]
    pub fn can_edit_assets(&self) -> bool {
        self.can_any(&["assets.edit", "assets.manage"], None)
    }

    /// Whether the user may view a Blueprint, Fieldset, or Block schema by canonical `key`.
    #[must_use]
    pub fn can_view_blueprint(&self, graph: &ContentGraph, canonical_key: &str) -> bool {
        if self.is_super_admin || self.can("blueprints.manage", None) {
            return true;
        }
        if let Some(rest) = canonical_key.strip_prefix("collections/") {
            let col = rest.split('/').next().unwrap_or("");
            return !col.is_empty() && self.can_view_collection(col);
        }
        if let Some(handle) = canonical_key.strip_prefix("globals/") {
            let handle = handle.split('/').next().unwrap_or("");
            return self.can_view_global(handle);
        }
        if let Some(rest) = canonical_key.strip_prefix("taxonomies/") {
            let handle = rest.split('/').next().unwrap_or("");
            return self.can_view_taxonomy(handle);
        }
        if canonical_key.starts_with("blocks/") || canonical_key.starts_with("fieldsets/") {
            return self.has_any_content_view_access(graph);
        }
        false
    }

    /// Returns `true` when the user has project-wide validation/admin permissions or can view at
    /// least one collection.
    #[must_use]
    pub fn has_any_content_view_access(&self, graph: &ContentGraph) -> bool {
        if self.is_super_admin
            || self.can_any(
                &[
                    "settings.manage",
                    "blueprints.manage",
                    "collections.manage",
                ],
                None,
            )
        {
            return true;
        }
        graph
            .collections
            .keys()
            .any(|col| self.can_view_collection(col))
    }

    /// Returns `true` when the user may inspect every collection in `graph` (including drafts).
    #[must_use]
    pub fn can_view_all_collections(&self, graph: &ContentGraph) -> bool {
        if self.is_super_admin || self.can("settings.manage", None) {
            return true;
        }
        graph
            .collections
            .keys()
            .all(|col| self.can_view_collection(col))
    }

    /// Returns a formatted actor label recorded in flat-file `updated_by` and SQL `audit_logs`.
    #[must_use]
    pub fn actor_id(&self) -> String {
        format!("user:{}", self.user_id)
    }
}
