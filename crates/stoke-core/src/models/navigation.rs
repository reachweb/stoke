//! Hierarchical navigation tree (`content/trees/navigations/[{site}/]{handle}.yaml`) models.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::fs::SafePath;
use crate::models::{
    MAX_MODEL_YAML_BYTES, ModelError, check_model_yaml_size, is_effectively_empty_yaml,
    model_yaml_options, read_capped_utf8_with_hash, validate_site_handle, validate_snake_handle,
};
use crate::schema::FieldValue;

/// Single navigation item inside a [`NavTree`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NavNode {
    /// Optional unique identifier for this navigation item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Display label shown in menus.
    pub title: String,
    /// Optional referenced collection entry ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    /// Optional explicit URL (for external or custom links).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional link target attribute (e.g., `"_blank"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Optional custom metadata fields attached to this navigation item.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub data: IndexMap<String, FieldValue>,
    /// Nested child navigation items.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<NavNode>,
}

impl NavNode {
    fn count_recursive(&self) -> usize {
        1 + self.children.iter().map(Self::count_recursive).sum::<usize>()
    }

    fn collect_entry_ids<'a>(&'a self, out: &mut Vec<&'a str>) {
        if let Some(entry_id) = self.entry_id.as_deref()
            && !entry_id.is_empty()
        {
            out.push(entry_id);
        }
        for child in &self.children {
            child.collect_entry_ids(out);
        }
    }
}

/// Raw YAML representation of a navigation file before attaching path/hash metadata.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawNavFile {
    title: Option<String>,
    max_depth: Option<usize>,
    tree: Vec<NavNode>,
}

/// Hierarchical navigation menu loaded from `content/trees/navigations/[{site}/]{handle}.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NavTree {
    /// Navigation handle (`^[a-z0-9_]+$`).
    pub handle: String,
    /// Site / locale handle.
    pub site: String,
    /// Optional display title for the navigation menu.
    pub title: Option<String>,
    /// Optional maximum allowed nesting depth configured for the Control Panel.
    pub max_depth: Option<usize>,
    /// Top-level navigation items.
    pub tree: Vec<NavNode>,
    /// Workspace-relative POSIX path to the source YAML file.
    pub source_path: PathBuf,
    /// BLAKE3 hex digest of exact raw source file bytes.
    pub content_hash: String,
}

impl NavTree {
    /// Returns the total number of nodes across all nesting levels in `self.tree`.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.tree.iter().map(NavNode::count_recursive).sum()
    }

    /// Returns all non-empty `entry_id` references across `self.tree` in deterministic DFS order.
    #[must_use]
    pub fn referenced_entry_ids(&self) -> Vec<&str> {
        let mut ids = Vec::new();
        for node in &self.tree {
            node.collect_entry_ids(&mut ids);
        }
        ids
    }

    /// Loads a [`NavTree`] from `rel_path` inside `root` under `model_yaml_options()`.
    pub fn load_from_file(
        root: &Path,
        rel_path: &str,
        handle: &str,
        site: &str,
    ) -> Result<Self, ModelError> {
        validate_snake_handle("navigation", handle)?;
        validate_site_handle(site)?;

        let safe_path = SafePath::resolve(root, rel_path)?;
        let (raw_yaml, _, _) =
            read_capped_utf8_with_hash(safe_path.as_path(), MAX_MODEL_YAML_BYTES)?;
        Self::from_yaml_str(&raw_yaml, &safe_path, handle, site)
    }

    /// Parses the text of a navigation file under the same limits as [`Self::load_from_file`].
    pub(crate) fn from_yaml_str(
        raw_yaml: &str,
        safe_path: &SafePath,
        handle: &str,
        site: &str,
    ) -> Result<Self, ModelError> {
        check_model_yaml_size(raw_yaml, safe_path.as_path())?;
        let cleaned = raw_yaml.strip_prefix('\u{FEFF}').unwrap_or(raw_yaml);

        let raw = if is_effectively_empty_yaml(cleaned) {
            RawNavFile::default()
        } else {
            let parsed: Option<RawNavFile> =
                serde_saphyr::from_str_with_options(cleaned, model_yaml_options()).map_err(
                    |source| ModelError::YamlParse {
                        path: Some(safe_path.as_path().to_path_buf()),
                        source: Box::new(source),
                    },
                )?;
            parsed.unwrap_or_default()
        };

        Ok(Self {
            handle: handle.to_owned(),
            site: site.to_owned(),
            title: raw.title,
            max_depth: raw.max_depth,
            tree: raw.tree,
            source_path: safe_path.relative().to_path_buf(),
            content_hash: blake3::hash(raw_yaml.as_bytes()).to_hex().to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn loads_nav_tree_counts_nodes_and_collects_entry_ids() {
        let dir = TempDir::new().unwrap();
        let nav_dir = dir.path().join("content/trees/navigations");
        fs::create_dir_all(&nav_dir).unwrap();
        let raw = r#"
title: Main Navigation
max_depth: 3
tree:
  - id: nav_1
    title: Home
    entry_id: entry_home
  - id: nav_2
    title: Docs
    url: /docs
    data:
      badge: New
    children:
      - title: Getting Started
        entry_id: entry_start
        children:
          - title: Installation
            entry_id: entry_install
      - title: External GitHub
        url: https://github.com/reachweb/stoke
        target: _blank
"#;
        fs::write(nav_dir.join("main.yaml"), raw).unwrap();

        let nav = NavTree::load_from_file(
            dir.path(),
            "content/trees/navigations/main.yaml",
            "main",
            "default",
        )
        .unwrap();

        assert_eq!(nav.handle, "main");
        assert_eq!(nav.site, "default");
        assert_eq!(nav.title.as_deref(), Some("Main Navigation"));
        assert_eq!(nav.max_depth, Some(3));
        assert_eq!(nav.node_count(), 5);
        assert_eq!(
            nav.referenced_entry_ids(),
            vec!["entry_home", "entry_start", "entry_install"]
        );
        assert_eq!(
            nav.tree[1].data.get("badge"),
            Some(&FieldValue::String("New".to_owned()))
        );
        assert_eq!(
            nav.source_path,
            PathBuf::from("content/trees/navigations/main.yaml")
        );
    }

    #[test]
    fn loads_empty_nav_tree_and_rejects_unknown_top_level_fields() {
        let dir = TempDir::new().unwrap();
        let nav_dir = dir.path().join("content/trees/navigations");
        fs::create_dir_all(&nav_dir).unwrap();
        fs::write(nav_dir.join("footer.yaml"), "").unwrap();

        let empty = NavTree::load_from_file(
            dir.path(),
            "content/trees/navigations/footer.yaml",
            "footer",
            "default",
        )
        .unwrap();
        assert_eq!(empty.node_count(), 0);
        assert!(empty.referenced_entry_ids().is_empty());

        fs::write(nav_dir.join("bad.yaml"), "unknown_key: true\n").unwrap();
        assert!(matches!(
            NavTree::load_from_file(
                dir.path(),
                "content/trees/navigations/bad.yaml",
                "bad",
                "default"
            ),
            Err(ModelError::YamlParse { .. })
        ));

        fs::write(
            nav_dir.join("bad_node.yaml"),
            "tree:\n  - title: Home\n    chldren: []\n",
        )
        .unwrap();
        assert!(matches!(
            NavTree::load_from_file(
                dir.path(),
                "content/trees/navigations/bad_node.yaml",
                "bad_node",
                "default"
            ),
            Err(ModelError::YamlParse { .. })
        ));
    }
}
