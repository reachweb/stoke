//! Taxonomy configuration (`taxonomy.yaml`) and flat-file [`Term`] models.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fs::SafePath;
use crate::models::{
    MAX_MODEL_YAML_BYTES, ModelError, humanize_slug, model_yaml_options, parse_flexible_datetime,
    parse_yaml_mapping, read_capped_bytes_and_meta, read_capped_utf8_with_hash,
    validate_site_handle, validate_snake_handle,
};
use crate::schema::FieldValue;

/// Pure metadata envelope keys stripped from [`Term::data`].
///
/// Note: `title` is intentionally preserved in `Term::data` when present in YAML so Blueprint
/// validators find `data.title`.
const TERM_STRIPPED_META_KEYS: &[&str] = &["id", "blueprint", "updated_at"];

/// Longest accepted taxonomy handle, in bytes.
pub const MAX_TAXONOMY_HANDLE_LEN: usize = 64;
/// Longest accepted taxonomy title, in characters.
pub const MAX_TAXONOMY_TITLE_CHARS: usize = 120;
/// Longest accepted term title, in characters.
pub const MAX_TERM_TITLE_CHARS: usize = 160;
const MAX_TERM_SLUG_LEN: usize = 120;
const MAX_TERM_ROUTE_LEN: usize = 255;
const TERM_ROUTE_TOKENS: &[&str] = &["slug", "taxonomy", "site", "id"];
const RESERVED_TERM_SLUGS: &[&str] = &["taxonomy", "collection", "nav", "global", "globals"];

/// Checks a handle for a new taxonomy.
pub fn validate_new_taxonomy_handle(handle: &str) -> Result<(), String> {
    if handle.len() <= MAX_TAXONOMY_HANDLE_LEN && validate_snake_handle("taxonomy", handle).is_ok() {
        Ok(())
    } else {
        Err(format!(
            "Handle must be 1 to {MAX_TAXONOMY_HANDLE_LEN} lowercase letters, digits, or underscores."
        ))
    }
}

/// Checks a term route pattern, accepting only what the site router can match: each token fills a
/// whole path segment, and `{slug}` or `{id}` gives every term its own URL.
pub fn validate_term_route(route: &str) -> Result<(), String> {
    if route.len() > MAX_TERM_ROUTE_LEN {
        return Err(format!("Route must be {MAX_TERM_ROUTE_LEN} characters or fewer."));
    }
    if !route.starts_with('/') {
        return Err("Route must start with `/`, for example `/tags/{slug}`.".to_owned());
    }
    if route.contains("..")
        || route
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '?' | '#'))
    {
        return Err("Route can't contain spaces, `..`, `\\`, `?`, or `#`.".to_owned());
    }

    let mut identifies_term = false;
    for segment in route.split('/') {
        if !segment.contains(['{', '}']) {
            continue;
        }
        let token = segment
            .strip_prefix('{')
            .and_then(|rest| rest.strip_suffix('}'))
            .filter(|token| !token.contains(['{', '}']))
            .ok_or_else(|| {
                format!("`{segment}` must be a single token between slashes, like `{{slug}}`.")
            })?;
        if !TERM_ROUTE_TOKENS.contains(&token) {
            return Err(format!(
                "Unsupported token `{{{token}}}`. Use {{slug}}, {{taxonomy}}, {{site}}, or {{id}}."
            ));
        }
        identifies_term |= matches!(token, "slug" | "id");
    }
    if identifies_term {
        Ok(())
    } else {
        Err("Route must include `{slug}` or `{id}` so every term has its own page.".to_owned())
    }
}

/// Derives a term slug from a title.
#[must_use]
pub fn slugify_term(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// Checks a slug someone is giving a term. Slugs already on disk may not follow these rules.
pub fn validate_new_term_slug(slug: &str) -> Result<(), String> {
    let well_formed = !slug.is_empty()
        && slug.len() <= MAX_TERM_SLUG_LEN
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--")
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !well_formed {
        Err("Slug must contain only lowercase letters, numbers, and single hyphens.".to_owned())
    } else if RESERVED_TERM_SLUGS.contains(&slug) {
        Err(format!("Slug '{slug}' is reserved and cannot be used for a term."))
    } else {
        Ok(())
    }
}

/// Configuration loaded from `content/taxonomies/{handle}/taxonomy.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaxonomyConfig {
    /// Unique taxonomy handle (`^[a-z0-9_]+$`). Derived from parent folder when omitted in YAML.
    #[serde(default)]
    pub handle: String,
    /// Human-readable taxonomy title.
    pub title: String,
    /// Optional URI route pattern (e.g., `"/tags/{slug}"`).
    #[serde(default)]
    pub route: Option<String>,
    /// Optional MiniJinja term template override.
    #[serde(default)]
    pub template: Option<String>,
    /// Optional MiniJinja layout override.
    #[serde(default)]
    pub layout: Option<String>,
    /// Default Blueprint key used when a term omits `blueprint`.
    #[serde(default)]
    pub default_blueprint: Option<String>,
    /// Configured site handles enabled for this taxonomy.
    #[serde(default)]
    pub sites: Vec<String>,
}

impl TaxonomyConfig {
    /// Parses and validates a [`TaxonomyConfig`] from a YAML 1.2 string.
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
            validate_snake_handle("taxonomy", &config.handle)?;
        }
        config.validate_fields()?;
        Ok(config)
    }

    /// Loads `content/taxonomies/{handle}/taxonomy.yaml` safely under `root`.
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
        validate_snake_handle("taxonomy", &config.handle)?;
        config.validate_fields()?;
        Ok(config)
    }

    fn validate_fields(&self) -> Result<(), ModelError> {
        if self.title.trim().is_empty() {
            return Err(ModelError::InvalidField {
                field: "title",
                message: "taxonomy title must not be empty".to_owned(),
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
        for site in &self.sites {
            validate_site_handle(site)?;
        }
        Ok(())
    }
}

/// A taxonomy term loaded from `content/taxonomies/{handle}/[{site}/]{slug}.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Term {
    /// Unique identifier (`id` from YAML or deterministic fallback `"{taxonomy}:{site}:{slug}"`).
    pub id: String,
    /// Owning taxonomy handle.
    pub taxonomy: String,
    /// Site / locale handle.
    pub site: String,
    /// Term slug derived from filename.
    pub slug: String,
    /// Term display title (`title` from YAML or derived from `slug`).
    pub title: String,
    /// Resolved Blueprint key.
    pub blueprint: String,
    /// Optional computed URI (populated by `ContentGraph`).
    pub uri: Option<String>,
    /// Last updated timestamp.
    pub updated_at: DateTime<Utc>,
    /// Term field values (preserving `title` when present in YAML; stripping `id`, `blueprint`, `updated_at`).
    pub data: IndexMap<String, FieldValue>,
    /// Workspace-relative POSIX path to the source YAML file.
    pub source_path: PathBuf,
    /// BLAKE3 hex digest of exact raw source file bytes.
    pub content_hash: String,
}

impl Term {
    /// Loads a [`Term`] from `rel_path` inside `root` under `model_yaml_options()`.
    pub fn load_from_file(
        root: &Path,
        rel_path: &str,
        taxonomy: &str,
        site: &str,
        config: Option<&TaxonomyConfig>,
    ) -> Result<Self, ModelError> {
        validate_snake_handle("taxonomy", taxonomy)?;
        validate_site_handle(site)?;

        let safe_path = SafePath::resolve(root, rel_path)?;
        let (raw_yaml, _, file_modified) =
            read_capped_utf8_with_hash(safe_path.as_path(), MAX_MODEL_YAML_BYTES)?;
        Self::from_yaml_str(
            &raw_yaml,
            safe_path.relative(),
            taxonomy,
            site,
            config,
            file_modified.unwrap_or_else(Utc::now),
        )
    }

    /// Parses the text of a term file under the same limits as [`Self::load_from_file`].
    pub(crate) fn from_yaml_str(
        raw_yaml: &str,
        rel: &Path,
        taxonomy: &str,
        site: &str,
        config: Option<&TaxonomyConfig>,
        file_modified: DateTime<Utc>,
    ) -> Result<Self, ModelError> {
        if raw_yaml.len() > MAX_MODEL_YAML_BYTES {
            return Err(ModelError::FileTooLarge {
                path: Some(rel.to_path_buf()),
                size: raw_yaml.len(),
                limit: MAX_MODEL_YAML_BYTES,
            });
        }
        let file_name = rel
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| ModelError::InvalidField {
                field: "source_path",
                message: "term filename must be valid UTF-8".to_owned(),
            })?;
        let slug = file_name
            .strip_suffix(".yaml")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ModelError::InvalidField {
                field: "source_path",
                message: format!("term file '{file_name}' must have a non-empty .yaml stem"),
            })?
            .to_owned();
        let content_hash = blake3::hash(raw_yaml.as_bytes()).to_hex().to_string();
        let map = parse_yaml_mapping(raw_yaml, Some(rel), "term YAML root must be a mapping")?;

        let id = match map.get("id") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
            Some(_) => {
                return Err(ModelError::InvalidField {
                    field: "id",
                    message: "term 'id' must be a non-empty string".to_owned(),
                });
            }
            None => format!("{taxonomy}:{site}:{slug}"),
        };

        let title = match map.get("title") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
            Some(_) => {
                return Err(ModelError::InvalidField {
                    field: "title",
                    message: "term 'title' must be a non-empty string".to_owned(),
                });
            }
            None => humanize_slug(&slug),
        };

        let blueprint = match map.get("blueprint") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
            Some(_) => {
                return Err(ModelError::InvalidField {
                    field: "blueprint",
                    message: "term 'blueprint' must be a non-empty string".to_owned(),
                });
            }
            None => config
                .and_then(|c| c.default_blueprint.clone())
                .unwrap_or_else(|| format!("taxonomies/{taxonomy}/term")),
        };

        let updated_at = match map.get("updated_at") {
            Some(Value::String(s)) => parse_flexible_datetime(s, "updated_at")?,
            Some(_) => {
                return Err(ModelError::InvalidField {
                    field: "updated_at",
                    message: "term 'updated_at' must be an RFC 3339 or YYYY-MM-DD string".to_owned(),
                });
            }
            None => file_modified,
        };

        let mut data = IndexMap::with_capacity(map.len());
        for (key, val) in &map {
            if TERM_STRIPPED_META_KEYS.contains(&key.as_str()) {
                continue;
            }
            let fv = FieldValue::from_json_value(val).map_err(|err| ModelError::InvalidField {
                field: "data",
                message: format!("invalid field value for '{key}': {err}"),
            })?;
            data.insert(key.clone(), fv);
        }

        Ok(Self {
            id,
            taxonomy: taxonomy.to_owned(),
            site: site.to_owned(),
            slug,
            title,
            blueprint,
            uri: None,
            updated_at,
            data,
            source_path: rel.to_path_buf(),
            content_hash,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn term_routes_accept_only_what_the_router_matches() {
        for valid in ["/tags/{slug}", "/{taxonomy}/{id}", "/{site}/t/{slug}", "/{slug}"] {
            assert_eq!(validate_term_route(valid), Ok(()), "{valid}");
        }
        for invalid in [
            "tags/{slug}",
            "/tags",
            "/tags/{year}/{slug}",
            "/tag-{slug}",
            "/tags/{slug",
            "/tags/{slug}{id}",
            "/tags/../{slug}",
            "/tags/{slug}?a=1",
            "/my tags/{slug}",
        ] {
            assert!(validate_term_route(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn slugs_from_titles_pass_the_slug_rules() {
        for (title, slug) in [("Editorial UX", "editorial-ux"), (" C++ & Rust! ", "c-rust")] {
            assert_eq!(slugify_term(title), slug);
            assert_eq!(validate_new_term_slug(slug), Ok(()));
        }
        for invalid in ["", "A", "a--b", "-a", "a_b", "../a", "taxonomy"] {
            assert!(validate_new_term_slug(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn loads_taxonomy_config_and_derives_handle() {
        let dir = TempDir::new().unwrap();
        let tax_dir = dir.path().join("content/taxonomies/tags");
        fs::create_dir_all(&tax_dir).unwrap();
        fs::write(
            tax_dir.join("taxonomy.yaml"),
            "title: Tags\nroute: /tags/{slug}\ndefault_blueprint: taxonomies/tags/tag\n",
        )
        .unwrap();

        let cfg =
            TaxonomyConfig::load_from_file(dir.path(), "content/taxonomies/tags/taxonomy.yaml")
                .unwrap();
        assert_eq!(cfg.handle, "tags");
        assert_eq!(cfg.title, "Tags");
        assert_eq!(cfg.route.as_deref(), Some("/tags/{slug}"));
        assert_eq!(
            cfg.default_blueprint.as_deref(),
            Some("taxonomies/tags/tag")
        );
    }

    #[test]
    fn loads_term_from_flat_yaml_preserving_title_and_stripping_meta() {
        let dir = TempDir::new().unwrap();
        let tax_dir = dir.path().join("content/taxonomies/tags");
        fs::create_dir_all(&tax_dir).unwrap();
        let raw = "\
id: term_rust_01
title: Rust Language
blueprint: taxonomies/tags/custom
updated_at: 2026-12-01
color: \"#C84E1D\"
description: Systems programming in Rust.
";
        fs::write(tax_dir.join("rust.yaml"), raw).unwrap();

        let expected_hash = blake3::hash(raw.as_bytes()).to_hex().to_string();
        let term =
            Term::load_from_file(dir.path(), "content/taxonomies/tags/rust.yaml", "tags", "default", None)
                .unwrap();

        assert_eq!(term.id, "term_rust_01");
        assert_eq!(term.taxonomy, "tags");
        assert_eq!(term.site, "default");
        assert_eq!(term.slug, "rust");
        assert_eq!(term.title, "Rust Language");
        assert_eq!(term.blueprint, "taxonomies/tags/custom");
        assert_eq!(term.uri, None);
        assert_eq!(term.source_path, PathBuf::from("content/taxonomies/tags/rust.yaml"));
        assert_eq!(term.content_hash, expected_hash);

        // `title` is preserved in `data`, while `id`, `blueprint`, `updated_at` are stripped.
        assert_eq!(
            term.data.get("title"),
            Some(&FieldValue::String("Rust Language".to_owned()))
        );
        assert_eq!(
            term.data.get("color"),
            Some(&FieldValue::String("#C84E1D".to_owned()))
        );
        assert!(!term.data.contains_key("id"));
        assert!(!term.data.contains_key("blueprint"));
        assert!(!term.data.contains_key("updated_at"));
    }

    #[test]
    fn loads_empty_term_with_defaults_and_rejects_bad_types() {
        let dir = TempDir::new().unwrap();
        let tax_dir = dir.path().join("content/taxonomies/tags");
        fs::create_dir_all(&tax_dir).unwrap();
        fs::write(tax_dir.join("web-assembly.yaml"), "").unwrap();

        let config = TaxonomyConfig::from_yaml_str("title: Tags\ndefault_blueprint: taxonomies/tags/tag\n").unwrap();
        let term = Term::load_from_file(
            dir.path(),
            "content/taxonomies/tags/web-assembly.yaml",
            "tags",
            "en",
            Some(&config),
        )
        .unwrap();
        assert_eq!(term.id, "tags:en:web-assembly");
        assert_eq!(term.title, "Web Assembly");
        assert_eq!(term.blueprint, "taxonomies/tags/tag");
        assert!(term.data.is_empty());

        // Non-mapping root fails loudly.
        fs::write(tax_dir.join("bad_root.yaml"), "- item1\n- item2\n").unwrap();
        assert!(matches!(
            Term::load_from_file(
                dir.path(),
                "content/taxonomies/tags/bad_root.yaml",
                "tags",
                "en",
                None
            ),
            Err(ModelError::InvalidField { field: "root", .. })
        ));

        // Wrong-typed `title` fails loudly.
        fs::write(tax_dir.join("bad_title.yaml"), "title: 123\n").unwrap();
        assert!(matches!(
            Term::load_from_file(
                dir.path(),
                "content/taxonomies/tags/bad_title.yaml",
                "tags",
                "en",
                None
            ),
            Err(ModelError::InvalidField { field: "title", .. })
        ));

        // Invalid `updated_at` fails loudly.
        fs::write(tax_dir.join("bad_date.yaml"), "updated_at: not-a-date\n").unwrap();
        assert!(matches!(
            Term::load_from_file(
                dir.path(),
                "content/taxonomies/tags/bad_date.yaml",
                "tags",
                "en",
                None
            ),
            Err(ModelError::InvalidField {
                field: "updated_at",
                ..
            })
        ));
    }
}
