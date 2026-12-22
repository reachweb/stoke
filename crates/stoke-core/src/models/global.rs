//! Global settings set (`content/globals/[{site}/]{handle}.yaml`) model.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fs::SafePath;
use crate::models::{
    MAX_MODEL_YAML_BYTES, ModelError, check_model_yaml_size, parse_flexible_datetime,
    parse_yaml_mapping, read_capped_utf8_with_hash, validate_site_handle, validate_snake_handle,
};
use crate::schema::FieldValue;

/// Pure metadata keys stripped from [`GlobalSet::data`].
///
/// Note: `title` is intentionally preserved in `GlobalSet::data` when present in YAML so
/// Blueprint validators find `data.title`.
const GLOBAL_STRIPPED_META_KEYS: &[&str] = &["blueprint", "updated_at"];

/// Global variable set loaded from `content/globals/[{site}/]{handle}.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlobalSet {
    /// Global set handle (`^[a-z0-9_]+$`).
    pub handle: String,
    /// Site / locale handle.
    pub site: String,
    /// Optional global set display title.
    pub title: Option<String>,
    /// Resolved Blueprint key (default: `"globals/{handle}"`).
    pub blueprint: String,
    /// Last updated timestamp.
    pub updated_at: DateTime<Utc>,
    /// Global field values (preserving `title` when present; stripping `blueprint`, `updated_at`).
    pub data: IndexMap<String, FieldValue>,
    /// Workspace-relative POSIX path to the source YAML file.
    pub source_path: PathBuf,
    /// BLAKE3 hex digest of exact raw source file bytes.
    pub content_hash: String,
}

impl GlobalSet {
    /// Loads a [`GlobalSet`] from `rel_path` inside `root` under `model_yaml_options()`.
    pub fn load_from_file(
        root: &Path,
        rel_path: &str,
        handle: &str,
        site: &str,
    ) -> Result<Self, ModelError> {
        validate_snake_handle("global", handle)?;
        validate_site_handle(site)?;

        let safe_path = SafePath::resolve(root, rel_path)?;
        let (raw_yaml, _, file_modified) =
            read_capped_utf8_with_hash(safe_path.as_path(), MAX_MODEL_YAML_BYTES)?;
        let modified = file_modified.unwrap_or_else(Utc::now);
        Self::from_yaml_str(&raw_yaml, &safe_path, handle, site, modified)
    }

    /// Parses the text of a global set file under the same limits as [`Self::load_from_file`].
    pub(crate) fn from_yaml_str(
        raw_yaml: &str,
        safe_path: &SafePath,
        handle: &str,
        site: &str,
        file_modified: DateTime<Utc>,
    ) -> Result<Self, ModelError> {
        check_model_yaml_size(raw_yaml, safe_path.as_path())?;
        let map = parse_yaml_mapping(
            raw_yaml,
            Some(safe_path.as_path()),
            "global set YAML root must be a mapping",
        )?;

        let title = match map.get("title") {
            Some(Value::Null) | None => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => {
                return Err(ModelError::InvalidField {
                    field: "title",
                    message: "global set 'title' must be a string or null".to_owned(),
                });
            }
        };

        let blueprint = match map.get("blueprint") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
            Some(_) => {
                return Err(ModelError::InvalidField {
                    field: "blueprint",
                    message: "global set 'blueprint' must be a non-empty string".to_owned(),
                });
            }
            None => format!("globals/{handle}"),
        };

        let updated_at = match map.get("updated_at") {
            Some(Value::String(s)) => parse_flexible_datetime(s, "updated_at")?,
            Some(_) => {
                return Err(ModelError::InvalidField {
                    field: "updated_at",
                    message:
                        "global set 'updated_at' must be an RFC 3339 or YYYY-MM-DD string"
                            .to_owned(),
                });
            }
            None => file_modified,
        };

        let mut data = IndexMap::with_capacity(map.len());
        for (key, val) in &map {
            if GLOBAL_STRIPPED_META_KEYS.contains(&key.as_str()) {
                continue;
            }
            let fv = FieldValue::from_json_value(val).map_err(|err| ModelError::InvalidField {
                field: "data",
                message: format!("invalid field value for '{key}': {err}"),
            })?;
            data.insert(key.clone(), fv);
        }

        Ok(Self {
            handle: handle.to_owned(),
            site: site.to_owned(),
            title,
            blueprint,
            updated_at,
            data,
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
    fn loads_global_set_preserving_title_and_stripping_meta() {
        let dir = TempDir::new().unwrap();
        let globals_dir = dir.path().join("content/globals");
        fs::create_dir_all(&globals_dir).unwrap();
        let raw = "\
title: Stoke Studio
blueprint: globals/site_custom
updated_at: 2026-12-02T10:00:00Z
tagline: Flat-file speed
footer_links:
  - label: Docs
    url: /docs
";
        fs::write(globals_dir.join("site.yaml"), raw).unwrap();

        let expected_hash = blake3::hash(raw.as_bytes()).to_hex().to_string();
        let global =
            GlobalSet::load_from_file(dir.path(), "content/globals/site.yaml", "site", "default")
                .unwrap();

        assert_eq!(global.handle, "site");
        assert_eq!(global.site, "default");
        assert_eq!(global.title.as_deref(), Some("Stoke Studio"));
        assert_eq!(global.blueprint, "globals/site_custom");
        assert_eq!(
            global.source_path,
            PathBuf::from("content/globals/site.yaml")
        );
        assert_eq!(global.content_hash, expected_hash);

        assert_eq!(
            global.data.get("title"),
            Some(&FieldValue::String("Stoke Studio".to_owned()))
        );
        assert_eq!(
            global.data.get("tagline"),
            Some(&FieldValue::String("Flat-file speed".to_owned()))
        );
        assert!(!global.data.contains_key("blueprint"));
        assert!(!global.data.contains_key("updated_at"));
    }

    #[test]
    fn loads_empty_global_set_and_rejects_invalid_shapes() {
        let dir = TempDir::new().unwrap();
        let globals_dir = dir.path().join("content/globals");
        fs::create_dir_all(&globals_dir).unwrap();
        fs::write(globals_dir.join("empty.yaml"), "---\n").unwrap();

        let empty =
            GlobalSet::load_from_file(dir.path(), "content/globals/empty.yaml", "empty", "default")
                .unwrap();
        assert_eq!(empty.title, None);
        assert_eq!(empty.blueprint, "globals/empty");
        assert!(empty.data.is_empty());

        fs::write(globals_dir.join("bad.yaml"), "- a\n- b\n").unwrap();
        assert!(matches!(
            GlobalSet::load_from_file(dir.path(), "content/globals/bad.yaml", "bad", "default"),
            Err(ModelError::InvalidField { field: "root", .. })
        ));

        fs::write(globals_dir.join("bad_bp.yaml"), "blueprint: 42\n").unwrap();
        assert!(matches!(
            GlobalSet::load_from_file(
                dir.path(),
                "content/globals/bad_bp.yaml",
                "bad_bp",
                "default"
            ),
            Err(ModelError::InvalidField {
                field: "blueprint",
                ..
            })
        ));
    }
}
