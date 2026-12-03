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
    /// Extract the list of granted permission strings from the JSON `permissions` column.
    #[must_use]
    pub fn permission_list(&self) -> Vec<String> {
        self.permissions
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }
}
