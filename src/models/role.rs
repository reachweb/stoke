use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// RBAC role with a JSON array of permission patterns (e.g. `["entries.view", "entries.publish:articles", "*"]`).
#[model]
pub struct Role {
    pub id: i64,
    pub handle: String,
    pub title: String,
    #[default]
    pub permissions: Value,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Role {
    /// Iterate over granted permission strings from the JSON `permissions` column without
    /// allocating.
    pub fn permissions_iter(&self) -> impl Iterator<Item = &str> {
        self.permissions
            .as_array()
            .into_iter()
            .flat_map(|items| items.iter())
            .filter_map(|value| value.as_str())
    }

    /// Extract the list of granted permission strings from the JSON `permissions` column.
    #[must_use]
    pub fn permission_list(&self) -> Vec<String> {
        self.permissions_iter().map(str::to_owned).collect()
    }
}
