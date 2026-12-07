//! Collection configuration (`collection.yaml`) and canonical flat-file [`Entry`] models.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::fs::SafePath;
use crate::models::{
    MAX_MODEL_YAML_BYTES, ModelError, model_yaml_options, read_capped_bytes_and_meta,
    validate_site_handle, validate_snake_handle,
};
use crate::schema::{EntryStatus, FieldValue};

/// Default sort direction for entries inside a collection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    /// Ascending order (`A -> Z`, oldest -> newest).
    #[default]
    Asc,
    /// Descending order (`Z -> A`, newest -> oldest).
    Desc,
}

/// Configuration loaded from `content/collections/{handle}/collection.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionConfig {
    /// Unique collection handle (`^[a-z0-9_]+$`). Derived from parent folder when omitted in YAML.
    #[serde(default)]
    pub handle: String,
    /// Human-readable display title.
    pub title: String,
    /// Optional URI route pattern (e.g., `"/articles/{slug}"` or `"/{parent_uri}/{slug}"`).
    #[serde(default)]
    pub route: Option<String>,
    /// Optional default MiniJinja template path override.
    #[serde(default)]
    pub template: Option<String>,
    /// Optional default MiniJinja layout override.
    #[serde(default)]
    pub layout: Option<String>,
    /// Whether entries in this collection use the `YYYY-MM-DD.<slug>` dated convention.
    #[serde(default)]
    pub dated: bool,
    /// Whether this collection maintains an ordered hierarchical [`super::CollectionTree`].
    #[serde(default)]
    pub structured: bool,
    /// Default field handle used when sorting collection queries.
    #[serde(default)]
    pub sort_field: Option<String>,
    /// Default sort direction (`asc` or `desc`).
    #[serde(default)]
    pub sort_dir: SortDirection,
    /// Default Blueprint key used when an entry omits `blueprint`.
    #[serde(default)]
    pub default_blueprint: Option<String>,
    /// Associated taxonomy handles.
    #[serde(default)]
    pub taxonomies: Vec<String>,
    /// Configured site handles enabled for this collection.
    #[serde(default)]
    pub sites: Vec<String>,
    /// Whether editorial revisions are tracked for entries in this collection.
    #[serde(default)]
    pub revisions: bool,
}

impl CollectionConfig {
    /// Parses and validates a [`CollectionConfig`] from a YAML 1.2 string.
    pub fn from_yaml_str(yaml: &str) -> Result<Self, ModelError> {
        Self::from_yaml_str_with_path(yaml, None)
    }

    fn from_yaml_str_with_path(yaml: &str, path: Option<&Path>) -> Result<Self, ModelError> {
        if yaml.len() > MAX_MODEL_YAML_BYTES {
            return Err(ModelError::FileTooLarge {
                path: path.map(Path::to_path_buf),
                size: yaml.len(),
                limit: MAX_MODEL_YAML_BYTES,
            });
        }

        let cleaned = yaml.strip_prefix('\u{FEFF}').unwrap_or(yaml);
        let config: Self = serde_saphyr::from_str_with_options(cleaned, model_yaml_options())
            .map_err(|source| ModelError::YamlParse {
                path: path.map(Path::to_path_buf),
                source: Box::new(source),
            })?;

        if !config.handle.is_empty() {
            validate_snake_handle("collection", &config.handle)?;
        }
        config.validate_fields()?;
        Ok(config)
    }

    /// Loads `content/collections/{handle}/collection.yaml` safely under `root`.
    ///
    /// Derives `handle` from the parent directory of `rel_path` when omitted in YAML, and
    /// validates that the resulting handle matches `^[a-z0-9_]+$`.
    pub fn load_from_file(root: &Path, rel_path: &str) -> Result<Self, ModelError> {
        let safe_path = SafePath::resolve(root, rel_path)?;
        let (bytes, _) = read_capped_bytes_and_meta(safe_path.as_path(), MAX_MODEL_YAML_BYTES)?;
        let yaml = String::from_utf8(bytes).map_err(|err| ModelError::Io {
            path: safe_path.as_path().to_path_buf(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
        })?;

        let mut config = Self::from_yaml_str_with_path(&yaml, Some(safe_path.as_path()))?;
        if config.handle.is_empty()
            && let Some(parent_name) = safe_path
                .relative()
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
        {
            config.handle = parent_name.to_owned();
        }
        validate_snake_handle("collection", &config.handle)?;
        config.validate_fields()?;
        Ok(config)
    }

    fn validate_fields(&self) -> Result<(), ModelError> {
        if self.title.trim().is_empty() {
            return Err(ModelError::InvalidField {
                field: "title",
                message: "collection title must not be empty".to_owned(),
            });
        }
        if let Some(bp) = &self.default_blueprint
            && bp.trim().is_empty()
        {
            return Err(ModelError::InvalidField {
                field: "default_blueprint",
                message: "default_blueprint must not be empty when specified".to_owned(),
            });
        }
        for tax in &self.taxonomies {
            validate_snake_handle("taxonomy", tax)?;
        }
        for site in &self.sites {
            validate_site_handle(site)?;
        }
        Ok(())
    }
}

/// Canonical flat-file content entry stored in `ContentGraph`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Unique identifier (explicit frontmatter `id` or deterministic fallback).
    pub id: String,
    /// Owning collection handle.
    pub collection: String,
    /// Resolved blueprint key (e.g., `"collections/articles/article"`).
    pub blueprint: String,
    /// Site / locale handle.
    pub site: String,
    /// Optional origin entry ID for multi-site translation lineage.
    pub origin_id: Option<String>,
    /// URL slug for this entry.
    pub slug: String,
    /// Computed URI from collection route pattern and optional tree parentage.
    pub uri: Option<String>,
    /// Publication lifecycle status.
    pub status: EntryStatus,
    /// Optional publication timestamp.
    pub published_at: Option<DateTime<Utc>>,
    /// Last updated timestamp (frontmatter `updated_at`, file mtime, or load time).
    pub updated_at: DateTime<Utc>,
    /// Optional identifier of the user/agent that last updated this entry.
    pub updated_by: Option<String>,
    /// Blueprint-governed content fields (preserving `title` and `slug` when present).
    pub data: IndexMap<String, FieldValue>,
    /// Trailing Markdown body after closing `---` frontmatter fence.
    pub body_markdown: Option<String>,
    /// Workspace-relative POSIX path to the source file.
    pub source_path: PathBuf,
    /// BLAKE3 hex digest of exact raw source file bytes.
    pub content_hash: String,
}

#[cfg(test)]
mod tests {
    use std::fs;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn parses_collection_config_with_defaults_and_explicit_fields() {
        let yaml = r#"
title: Articles
route: /articles/{slug}
template: articles/show.html
layout: layouts/base.html
dated: true
sort_field: published_at
sort_dir: desc
default_blueprint: collections/articles/article
taxonomies:
  - tags
  - categories
sites:
  - en
  - fr
revisions: true
"#;
        let cfg = CollectionConfig::from_yaml_str(yaml).unwrap();
        assert_eq!(cfg.handle, "");
        assert_eq!(cfg.title, "Articles");
        assert_eq!(cfg.route.as_deref(), Some("/articles/{slug}"));
        assert_eq!(cfg.template.as_deref(), Some("articles/show.html"));
        assert_eq!(cfg.layout.as_deref(), Some("layouts/base.html"));
        assert!(cfg.dated);
        assert!(!cfg.structured);
        assert_eq!(cfg.sort_field.as_deref(), Some("published_at"));
        assert_eq!(cfg.sort_dir, SortDirection::Desc);
        assert_eq!(
            cfg.default_blueprint.as_deref(),
            Some("collections/articles/article")
        );
        assert_eq!(cfg.taxonomies, vec!["tags", "categories"]);
        assert_eq!(cfg.sites, vec!["en", "fr"]);
        assert!(cfg.revisions);
    }

    #[test]
    fn loads_collection_config_from_file_deriving_handle_and_rejecting_bad_inputs() {
        let dir = TempDir::new().unwrap();
        let col_dir = dir.path().join("content/collections/case_studies");
        fs::create_dir_all(&col_dir).unwrap();
        fs::write(
            col_dir.join("collection.yaml"),
            "title: Case Studies\nstructured: true\n",
        )
        .unwrap();

        let cfg =
            CollectionConfig::load_from_file(dir.path(), "content/collections/case_studies/collection.yaml")
                .unwrap();
        assert_eq!(cfg.handle, "case_studies");
        assert_eq!(cfg.title, "Case Studies");
        assert!(cfg.structured);
        assert_eq!(cfg.sort_dir, SortDirection::Asc);

        // Unknown fields must fail.
        assert!(matches!(
            CollectionConfig::from_yaml_str("title: Pages\nextra_key: 1\n"),
            Err(ModelError::YamlParse { .. })
        ));

        // Invalid handle must fail.
        assert!(matches!(
            CollectionConfig::from_yaml_str("handle: Bad-Handle\ntitle: Pages\n"),
            Err(ModelError::InvalidHandle {
                kind: "collection",
                ..
            })
        ));

        // Empty title must fail.
        assert!(matches!(
            CollectionConfig::from_yaml_str("handle: pages\ntitle: \"   \"\n"),
            Err(ModelError::InvalidField { field: "title", .. })
        ));

        // Unsafe site handle must fail.
        assert!(matches!(
            CollectionConfig::from_yaml_str("handle: pages\ntitle: Pages\nsites:\n  - \"../escape\"\n"),
            Err(ModelError::InvalidField { field: "site", .. })
        ));
    }
}
