//! Structured collection tree (`content/trees/collections/[{site}/]{handle}.yaml`) models
//! and `{parent_uri}` URI resolution.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::fs::SafePath;
use crate::models::{
    MAX_MODEL_YAML_BYTES, ModelError, check_model_yaml_size, is_effectively_empty_yaml,
    model_yaml_options, read_capped_utf8_with_hash, validate_site_handle, validate_snake_handle,
};

/// Maximum nesting depth permitted in a [`CollectionTree`].
pub const MAX_TREE_DEPTH: usize = 32;

/// Single node inside a structured [`CollectionTree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeNode {
    /// Referenced collection entry ID.
    #[serde(alias = "entry_id")]
    pub entry: String,
    /// Ordered child entry nodes.
    #[serde(default)]
    pub children: Vec<TreeNode>,
}

/// Resolved hierarchy metadata and computed URI for a [`CollectionTree`] node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeNodeMeta {
    /// Entry ID of this node.
    pub entry_id: String,
    /// Parent entry ID (`None` for top-level root nodes).
    pub parent_id: Option<String>,
    /// Zero-based nesting depth (`0` for root nodes).
    pub depth: usize,
    /// Zero-based sibling position within its parent (or top-level forest).
    pub order: usize,
    /// Resolved `{parent_uri}` segment string (`""` for root nodes).
    pub parent_uri: String,
    /// Full normalized URI resolved from the collection's `route_pattern`.
    pub resolved_uri: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawTreeFile {
    tree: Vec<TreeNode>,
}

/// Ordered hierarchical structure for a collection loaded from
/// `content/trees/collections/[{site}/]{collection}.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionTree {
    /// Collection handle (`^[a-z0-9_]+$`).
    pub collection: String,
    /// Site / locale handle.
    pub site: String,
    /// Top-level entry nodes.
    pub tree: Vec<TreeNode>,
    /// Workspace-relative POSIX path to the source YAML file.
    pub source_path: PathBuf,
    /// BLAKE3 hex digest of exact raw source file bytes.
    pub content_hash: String,
}

impl CollectionTree {
    /// Loads a [`CollectionTree`] from `rel_path` inside `root` under `model_yaml_options()`.
    pub fn load_from_file(
        root: &Path,
        rel_path: &str,
        collection: &str,
        site: &str,
    ) -> Result<Self, ModelError> {
        validate_snake_handle("collection", collection)?;
        validate_site_handle(site)?;

        let safe_path = SafePath::resolve(root, rel_path)?;
        let (raw_yaml, _, _) =
            read_capped_utf8_with_hash(safe_path.as_path(), MAX_MODEL_YAML_BYTES)?;
        Self::from_yaml_str(&raw_yaml, &safe_path, collection, site)
    }

    /// Parses the text of a page tree file under the same limits as [`Self::load_from_file`].
    pub(crate) fn from_yaml_str(
        raw_yaml: &str,
        safe_path: &SafePath,
        collection: &str,
        site: &str,
    ) -> Result<Self, ModelError> {
        check_model_yaml_size(raw_yaml, safe_path.as_path())?;
        let cleaned = raw_yaml.strip_prefix('\u{FEFF}').unwrap_or(raw_yaml);

        let raw = if is_effectively_empty_yaml(cleaned) {
            RawTreeFile::default()
        } else {
            let parsed: Option<RawTreeFile> =
                serde_saphyr::from_str_with_options(cleaned, model_yaml_options()).map_err(
                    |source| ModelError::YamlParse {
                        path: Some(safe_path.as_path().to_path_buf()),
                        source: Box::new(source),
                    },
                )?;
            parsed.unwrap_or_default()
        };

        validate_tree_nodes(&raw.tree, collection, 0)?;

        Ok(Self {
            collection: collection.to_owned(),
            site: site.to_owned(),
            tree: raw.tree,
            source_path: safe_path.relative().to_path_buf(),
            content_hash: blake3::hash(raw_yaml.as_bytes()).to_hex().to_string(),
        })
    }

    /// Walks `self.tree` in deterministic DFS order, validates acyclicity, uniqueness, depth, and
    /// entry existence, and computes [`TreeNodeMeta`] (including nested `{parent_uri}` paths).
    pub fn resolve_uris(
        &self,
        route_pattern: &str,
        slugs_by_id: &HashMap<String, String>,
    ) -> Result<IndexMap<String, TreeNodeMeta>, ModelError> {
        let mut active_ancestors = HashSet::new();
        let mut seen = HashSet::new();
        let mut resolved = IndexMap::new();

        for (order, node) in self.tree.iter().enumerate() {
            self.walk_node(
                node,
                None,
                "",
                0,
                order,
                route_pattern,
                slugs_by_id,
                &mut active_ancestors,
                &mut seen,
                &mut resolved,
            )?;
        }

        Ok(resolved)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_node(
        &self,
        node: &TreeNode,
        parent_id: Option<&str>,
        parent_uri: &str,
        depth: usize,
        order: usize,
        route_pattern: &str,
        slugs_by_id: &HashMap<String, String>,
        active_ancestors: &mut HashSet<String>,
        seen: &mut HashSet<String>,
        out: &mut IndexMap<String, TreeNodeMeta>,
    ) -> Result<(), ModelError> {
        if active_ancestors.contains(&node.entry) {
            return Err(ModelError::TreeCycle {
                collection: self.collection.clone(),
                entry_id: node.entry.clone(),
            });
        }
        if seen.contains(&node.entry) {
            return Err(ModelError::DuplicateTreeEntry {
                collection: self.collection.clone(),
                entry_id: node.entry.clone(),
            });
        }
        if depth >= MAX_TREE_DEPTH {
            return Err(ModelError::MaxTreeDepthExceeded {
                collection: self.collection.clone(),
                max_depth: MAX_TREE_DEPTH,
            });
        }

        let slug = slugs_by_id
            .get(&node.entry)
            .ok_or_else(|| ModelError::MissingTreeEntry {
                collection: self.collection.clone(),
                entry_id: node.entry.clone(),
            })?;

        let resolved_uri = build_resolved_uri(route_pattern, parent_uri, slug);
        let meta = TreeNodeMeta {
            entry_id: node.entry.clone(),
            parent_id: parent_id.map(str::to_owned),
            depth,
            order,
            parent_uri: parent_uri.to_owned(),
            resolved_uri,
        };

        active_ancestors.insert(node.entry.clone());
        seen.insert(node.entry.clone());
        out.insert(node.entry.clone(), meta);

        let clean_slug = slug.trim_matches('/');
        let child_parent_uri = match (parent_uri.is_empty(), clean_slug.is_empty()) {
            (true, true) => String::new(),
            (true, false) => clean_slug.to_owned(),
            (false, true) => parent_uri.to_owned(),
            (false, false) => format!("{parent_uri}/{clean_slug}"),
        };
        for (child_order, child) in node.children.iter().enumerate() {
            if let Err(err) = self.walk_node(
                child,
                Some(&node.entry),
                &child_parent_uri,
                depth + 1,
                child_order,
                route_pattern,
                slugs_by_id,
                active_ancestors,
                seen,
                out,
            ) {
                active_ancestors.remove(&node.entry);
                return Err(err);
            }
        }

        active_ancestors.remove(&node.entry);
        Ok(())
    }

    /// Detects cycles in a flat `entry_id -> Option<parent_id>` pointer graph.
    pub fn validate_parent_links(
        collection: &str,
        parent_by_entry: &HashMap<String, Option<String>>,
    ) -> Result<(), ModelError> {
        let mut keys: Vec<&str> = parent_by_entry.keys().map(String::as_str).collect();
        keys.sort_unstable();

        let mut verified: HashSet<&str> = HashSet::with_capacity(keys.len());
        let mut visiting: HashSet<&str> = HashSet::new();

        for start in keys {
            if verified.contains(start) {
                continue;
            }
            visiting.clear();
            let mut current = start;
            loop {
                if verified.contains(current) {
                    break;
                }
                if !visiting.insert(current) {
                    return Err(ModelError::TreeCycle {
                        collection: collection.to_owned(),
                        entry_id: current.to_owned(),
                    });
                }
                match parent_by_entry.get(current).and_then(|p| p.as_deref()) {
                    Some(parent) => current = parent,
                    None => break,
                }
            }
            verified.extend(visiting.iter().copied());
        }

        Ok(())
    }

    /// Returns entry IDs from `all_entry_ids` that do not appear anywhere in `self.tree`.
    #[must_use]
    pub fn find_orphan_entries(&self, all_entry_ids: &[String]) -> Vec<String> {
        let mut present = HashSet::new();
        collect_tree_entry_ids(&self.tree, &mut present);
        all_entry_ids
            .iter()
            .filter(|id| !present.contains(id.as_str()))
            .cloned()
            .collect()
    }
}

fn validate_tree_nodes(
    nodes: &[TreeNode],
    collection: &str,
    depth: usize,
) -> Result<(), ModelError> {
    if depth >= MAX_TREE_DEPTH && !nodes.is_empty() {
        return Err(ModelError::MaxTreeDepthExceeded {
            collection: collection.to_owned(),
            max_depth: MAX_TREE_DEPTH,
        });
    }
    for node in nodes {
        if node.entry.trim().is_empty() {
            return Err(ModelError::InvalidField {
                field: "entry",
                message: "tree node 'entry' must not be empty".to_owned(),
            });
        }
        validate_tree_nodes(&node.children, collection, depth + 1)?;
    }
    Ok(())
}

fn collect_tree_entry_ids<'a>(nodes: &'a [TreeNode], out: &mut HashSet<&'a str>) {
    for node in nodes {
        out.insert(node.entry.as_str());
        collect_tree_entry_ids(&node.children, out);
    }
}

fn build_resolved_uri(route_pattern: &str, parent_uri: &str, slug: &str) -> String {
    let clean_slug = slug.trim_matches('/');
    let substituted = route_pattern
        .replace("{parent_uri}", parent_uri)
        .replace("{slug}", clean_slug);

    let mut collapsed = String::with_capacity(substituted.len() + 1);
    if !substituted.starts_with('/') {
        collapsed.push('/');
    }
    let mut prev_slash = false;
    for ch in substituted.chars() {
        if ch == '/' {
            if !prev_slash {
                collapsed.push('/');
            }
            prev_slash = true;
        } else {
            collapsed.push(ch);
            prev_slash = false;
        }
    }

    if collapsed.len() > 1 && collapsed.ends_with('/') {
        collapsed.pop();
    }
    if collapsed.is_empty() {
        "/".to_owned()
    } else {
        collapsed
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use tempfile::TempDir;

    use super::*;

    fn slugs(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(id, slug)| ((*id).to_owned(), (*slug).to_owned()))
            .collect()
    }

    #[test]
    fn resolves_four_level_parent_uri_and_static_prefix_without_duplication() {
        let dir = TempDir::new().unwrap();
        let tree_dir = dir.path().join("content/trees/collections");
        fs::create_dir_all(&tree_dir).unwrap();
        let yaml = r#"
tree:
  - entry: id_docs
    children:
      - entry: id_guides
        children:
          - entry: id_routing
            children:
              - entry_id: id_multi_site
  - entry: id_about
"#;
        fs::write(tree_dir.join("pages.yaml"), yaml).unwrap();

        let tree = CollectionTree::load_from_file(
            dir.path(),
            "content/trees/collections/pages.yaml",
            "pages",
            "default",
        )
        .unwrap();

        let slug_map = slugs(&[
            ("id_docs", "docs"),
            ("id_guides", "guides"),
            ("id_routing", "routing"),
            ("id_multi_site", "multi-site"),
            ("id_about", "about"),
        ]);

        // Root pattern `/{parent_uri}/{slug}`
        let meta = tree.resolve_uris("/{parent_uri}/{slug}", &slug_map).unwrap();
        assert_eq!(meta["id_docs"].parent_id, None);
        assert_eq!(meta["id_docs"].depth, 0);
        assert_eq!(meta["id_docs"].order, 0);
        assert_eq!(meta["id_docs"].parent_uri, "");
        assert_eq!(meta["id_docs"].resolved_uri, "/docs");

        assert_eq!(meta["id_guides"].parent_id.as_deref(), Some("id_docs"));
        assert_eq!(meta["id_guides"].depth, 1);
        assert_eq!(meta["id_guides"].parent_uri, "docs");
        assert_eq!(meta["id_guides"].resolved_uri, "/docs/guides");

        assert_eq!(meta["id_routing"].parent_id.as_deref(), Some("id_guides"));
        assert_eq!(meta["id_routing"].depth, 2);
        assert_eq!(meta["id_routing"].parent_uri, "docs/guides");
        assert_eq!(meta["id_routing"].resolved_uri, "/docs/guides/routing");

        assert_eq!(
            meta["id_multi_site"].parent_id.as_deref(),
            Some("id_routing")
        );
        assert_eq!(meta["id_multi_site"].depth, 3);
        assert_eq!(meta["id_multi_site"].parent_uri, "docs/guides/routing");
        assert_eq!(
            meta["id_multi_site"].resolved_uri,
            "/docs/guides/routing/multi-site"
        );

        assert_eq!(meta["id_about"].order, 1);
        assert_eq!(meta["id_about"].resolved_uri, "/about");

        // Static prefix pattern `/kb/{parent_uri}/{slug}` must not repeat `/kb/kb/...`
        let prefixed = tree
            .resolve_uris("/kb/{parent_uri}/{slug}", &slug_map)
            .unwrap();
        assert_eq!(prefixed["id_docs"].resolved_uri, "/kb/docs");
        assert_eq!(prefixed["id_guides"].parent_uri, "docs");
        assert_eq!(prefixed["id_guides"].resolved_uri, "/kb/docs/guides");
        assert_eq!(prefixed["id_routing"].parent_uri, "docs/guides");
        assert_eq!(
            prefixed["id_routing"].resolved_uri,
            "/kb/docs/guides/routing"
        );
        assert_eq!(
            prefixed["id_multi_site"].resolved_uri,
            "/kb/docs/guides/routing/multi-site"
        );

        // Static suffix pattern `/{parent_uri}/{slug}.html` must not leak `.html` into `parent_uri`
        let suffixed = tree
            .resolve_uris("/{parent_uri}/{slug}.html", &slug_map)
            .unwrap();
        assert_eq!(suffixed["id_docs"].resolved_uri, "/docs.html");
        assert_eq!(suffixed["id_guides"].parent_uri, "docs");
        assert_eq!(suffixed["id_guides"].resolved_uri, "/docs/guides.html");
        assert_eq!(
            suffixed["id_routing"].resolved_uri,
            "/docs/guides/routing.html"
        );
    }

    #[test]
    fn rejects_blank_entry_and_unknown_tree_node_keys_on_load() {
        let dir = TempDir::new().unwrap();
        let tree_dir = dir.path().join("content/trees/collections");
        fs::create_dir_all(&tree_dir).unwrap();

        fs::write(tree_dir.join("blank.yaml"), "tree:\n  - entry: \"   \"\n").unwrap();
        assert!(matches!(
            CollectionTree::load_from_file(
                dir.path(),
                "content/trees/collections/blank.yaml",
                "pages",
                "default"
            ),
            Err(ModelError::InvalidField { field: "entry", .. })
        ));

        fs::write(
            tree_dir.join("typo.yaml"),
            "tree:\n  - entry: id_a\n    chldren: []\n",
        )
        .unwrap();
        assert!(matches!(
            CollectionTree::load_from_file(
                dir.path(),
                "content/trees/collections/typo.yaml",
                "pages",
                "default"
            ),
            Err(ModelError::YamlParse { .. })
        ));
    }

    #[test]
    fn detects_cycles_duplicates_missing_entries_depth_and_orphans() {
        let tree_with_dup = CollectionTree {
            collection: "pages".to_owned(),
            site: "default".to_owned(),
            tree: vec![
                TreeNode {
                    entry: "a".to_owned(),
                    children: vec![TreeNode {
                        entry: "b".to_owned(),
                        children: vec![],
                    }],
                },
                TreeNode {
                    entry: "b".to_owned(),
                    children: vec![],
                },
            ],
            source_path: PathBuf::from("content/trees/collections/pages.yaml"),
            content_hash: "h".to_owned(),
        };
        let map = slugs(&[("a", "a"), ("b", "b")]);
        assert!(matches!(
            tree_with_dup.resolve_uris("/{parent_uri}/{slug}", &map),
            Err(ModelError::DuplicateTreeEntry { ref entry_id, .. }) if entry_id == "b"
        ));

        let tree_with_cycle = CollectionTree {
            collection: "pages".to_owned(),
            site: "default".to_owned(),
            tree: vec![TreeNode {
                entry: "a".to_owned(),
                children: vec![TreeNode {
                    entry: "b".to_owned(),
                    children: vec![TreeNode {
                        entry: "a".to_owned(),
                        children: vec![],
                    }],
                }],
            }],
            source_path: PathBuf::from("content/trees/collections/pages.yaml"),
            content_hash: "h".to_owned(),
        };
        assert!(matches!(
            tree_with_cycle.resolve_uris("/{parent_uri}/{slug}", &map),
            Err(ModelError::TreeCycle { ref entry_id, .. }) if entry_id == "a"
        ));

        let tree_missing = CollectionTree {
            collection: "pages".to_owned(),
            site: "default".to_owned(),
            tree: vec![TreeNode {
                entry: "missing_id".to_owned(),
                children: vec![],
            }],
            source_path: PathBuf::from("content/trees/collections/pages.yaml"),
            content_hash: "h".to_owned(),
        };
        assert!(matches!(
            tree_missing.resolve_uris("/{parent_uri}/{slug}", &map),
            Err(ModelError::MissingTreeEntry { ref entry_id, .. }) if entry_id == "missing_id"
        ));

        // Depth > MAX_TREE_DEPTH fails cleanly.
        let mut deep_node = TreeNode {
            entry: format!("n{MAX_TREE_DEPTH}"),
            children: vec![],
        };
        let mut deep_slugs = HashMap::new();
        deep_slugs.insert(deep_node.entry.clone(), deep_node.entry.clone());
        for idx in (0..MAX_TREE_DEPTH).rev() {
            let id = format!("n{idx}");
            deep_slugs.insert(id.clone(), id.clone());
            deep_node = TreeNode {
                entry: id,
                children: vec![deep_node],
            };
        }
        let deep_tree = CollectionTree {
            collection: "pages".to_owned(),
            site: "default".to_owned(),
            tree: vec![deep_node],
            source_path: PathBuf::from("content/trees/collections/pages.yaml"),
            content_hash: "h".to_owned(),
        };
        assert!(matches!(
            deep_tree.resolve_uris("/{parent_uri}/{slug}", &deep_slugs),
            Err(ModelError::MaxTreeDepthExceeded {
                max_depth: MAX_TREE_DEPTH,
                ..
            })
        ));

        // Parent link cycle detection.
        let mut links = HashMap::new();
        links.insert("a".to_owned(), Some("b".to_owned()));
        links.insert("b".to_owned(), Some("a".to_owned()));
        assert!(matches!(
            CollectionTree::validate_parent_links("pages", &links),
            Err(ModelError::TreeCycle { .. })
        ));

        let mut acyclic_links = HashMap::new();
        acyclic_links.insert("root".to_owned(), None);
        acyclic_links.insert("child".to_owned(), Some("root".to_owned()));
        assert!(CollectionTree::validate_parent_links("pages", &acyclic_links).is_ok());

        // Orphan detection.
        let orphans = tree_with_dup.find_orphan_entries(&[
            "a".to_owned(),
            "orphan_1".to_owned(),
            "b".to_owned(),
            "orphan_2".to_owned(),
        ]);
        assert_eq!(orphans, vec!["orphan_1", "orphan_2"]);
    }
}
