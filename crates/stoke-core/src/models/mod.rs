//! Flat-file CMS domain models: entries, collections, taxonomies, globals, navigations, and trees.

pub mod collection;
pub mod form;
pub mod global;
pub mod navigation;
pub mod taxonomy;
pub mod tree;

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;

use crate::fs::SafePathError;

pub use collection::{CollectionConfig, Entry, SortDirection};
pub use form::{
    AutomagicConfig, CaptchaConfig, CaptchaProvider, ConnectConfig,
    DEFAULT_FORM_MAIL_ATTACHMENT_MAX_MB, EmailBodyMode, FormCapMode, FormConfig, FormEmailRule,
    FormLimits, FormRuntimeStatus, FormSlackRule, FormStarterPreset, FormWebhookRule,
    IpStorageMode, MAX_FORM_HANDLE_LEN, MAX_FORM_MAIL_ATTACHMENT_MAX_MB, MAX_FORM_TITLE_CHARS,
    MAX_FORMS, PrivacyConfig, SpamConfig, is_allowed_email_template_path,
    is_valid_captcha_secret_key_env, is_valid_captcha_site_key_env, is_valid_env_var_name,
    is_valid_redirect_url, is_valid_slack_webhook_env, is_valid_webhook_secret_env,
    validate_form_handle, validate_form_webhook_url_ssrf,
};
pub use global::GlobalSet;
pub use navigation::{NavNode, NavTree};
pub use taxonomy::{
    MAX_TAXONOMY_HANDLE_LEN, MAX_TAXONOMY_TITLE_CHARS, MAX_TERM_TITLE_CHARS, TaxonomyConfig, Term,
    slugify_term, validate_new_taxonomy_handle, validate_new_term_slug, validate_term_route,
};
pub use tree::{CollectionTree, MAX_TREE_DEPTH, TreeNode, TreeNodeMeta};

/// Maximum raw YAML byte size accepted for model configuration and data files (1 MiB).
pub const MAX_MODEL_YAML_BYTES: usize = 1_048_576;

/// Returns the locked `serde-saphyr` v2.2 options for flat-file CMS model YAML files.
///
/// Matches [`crate::schema::schema_yaml_options`]: enforces YAML 1.2 strict booleans, rejects
/// duplicate keys, merge keys, non-finite floats, and forbids YAML anchors/aliases completely
/// (`max_anchors: 0`, `max_aliases: 0`).
#[must_use]
pub fn model_yaml_options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        strict_booleans: true,
        legacy_octal_numbers: false,
        leading_zero_numbers_as_strings: true,
        underscored_numbers_as_strings: true,
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
        merge_keys: serde_saphyr::MergeKeyPolicy::Error,
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::Reject,
        budget: serde_saphyr::budget! {
            max_reader_input_bytes: Some(MAX_MODEL_YAML_BYTES),
            max_documents: 1,
            max_depth: 32,
            flow_nesting_limit: 16,
            max_events: 50_000,
            max_nodes: 25_000,
            max_total_scalar_bytes: MAX_MODEL_YAML_BYTES,
            max_anchors: 0,
            max_aliases: 0,
            max_recorded_anchor_events: 0,
            max_recorded_anchor_bytes: 0,
            max_merge_keys: 0,
            max_inclusion_depth: 0,
        },
        alias_limits: serde_saphyr::alias_limits! {
            max_total_replayed_events: 0,
            max_replay_stack_depth: 0,
            max_alias_expansions_per_anchor: 0,
        },
    }
}

/// Errors returned while loading, parsing, or validating CMS domain models.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    /// Filesystem I/O failure while reading a model file.
    #[error("I/O error accessing model path '{path}': {source}")]
    Io {
        /// Offending filesystem path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Sandbox path validation or symlink-escape rejection from [`crate::fs::SafePath`].
    #[error("unsafe model path: {0}")]
    SafePath(#[from] SafePathError),

    /// Model YAML file exceeded [`MAX_MODEL_YAML_BYTES`].
    #[error(
        "model YAML size ({size} bytes) exceeds maximum allowed ({limit} bytes){}",
        path.as_ref().map_or_else(String::new, |p| format!(" at '{}'", p.display()))
    )]
    FileTooLarge {
        /// Optional path on disk if loaded from a file.
        path: Option<PathBuf>,
        /// Observed byte count.
        size: usize,
        /// Configured byte limit.
        limit: usize,
    },

    /// YAML 1.2 parsing, duplicate-key, anchor/alias, or budget error.
    #[error(
        "failed to parse model YAML{}: {source}",
        path.as_ref().map_or_else(String::new, |p| format!(" '{}'", p.display()))
    )]
    YamlParse {
        /// Optional path on disk if loaded from a file.
        path: Option<PathBuf>,
        /// Underlying `serde-saphyr` error.
        #[source]
        source: Box<serde_saphyr::Error>,
    },

    /// A model handle violated Stoke identifier syntax (`^[a-z0-9_]+$`).
    #[error("invalid {kind} handle '{value}' (must match ^[a-z0-9_]+$)")]
    InvalidHandle {
        /// Entity category (e.g., `"collection"`, `"taxonomy"`, `"global"`, `"navigation"`).
        kind: &'static str,
        /// Offending handle string.
        value: String,
    },

    /// A model field failed semantic or type validation.
    #[error("invalid field '{field}': {message}")]
    InvalidField {
        /// Field name or `"root"`.
        field: &'static str,
        /// Human-readable validation message.
        message: String,
    },

    /// Cycle detected while walking a structured collection tree or parent-link graph.
    #[error("cycle detected in collection tree '{collection}' at entry '{entry_id}'")]
    TreeCycle {
        /// Collection handle.
        collection: String,
        /// Entry ID where the cycle was encountered.
        entry_id: String,
    },

    /// Same entry appeared more than once in a collection tree.
    #[error("duplicate entry '{entry_id}' in collection tree '{collection}'")]
    DuplicateTreeEntry {
        /// Collection handle.
        collection: String,
        /// Duplicated entry ID.
        entry_id: String,
    },

    /// Tree referenced an entry ID missing from the collection's loaded entries.
    #[error("missing entry '{entry_id}' referenced by collection tree '{collection}'")]
    MissingTreeEntry {
        /// Collection handle.
        collection: String,
        /// Missing entry ID.
        entry_id: String,
    },

    /// Tree nesting depth exceeded [`MAX_TREE_DEPTH`].
    #[error("collection tree '{collection}' exceeds maximum depth of {max_depth}")]
    MaxTreeDepthExceeded {
        /// Collection handle.
        collection: String,
        /// Maximum permitted depth.
        max_depth: usize,
    },
}

pub(crate) fn validate_snake_handle(kind: &'static str, value: &str) -> Result<(), ModelError> {
    let valid = !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if valid {
        Ok(())
    } else {
        Err(ModelError::InvalidHandle {
            kind,
            value: value.to_owned(),
        })
    }
}

pub(crate) fn validate_site_handle(value: &str) -> Result<(), ModelError> {
    let valid = !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid {
        Ok(())
    } else {
        Err(ModelError::InvalidField {
            field: "site",
            message: format!("site handle '{value}' must be non-empty and match [a-zA-Z0-9_-]+"),
        })
    }
}

pub(crate) fn read_capped_bytes_and_meta(
    path: &Path,
    max_bytes: usize,
) -> Result<(Vec<u8>, Option<DateTime<Utc>>), ModelError> {
    let file = File::open(path).map_err(|source| ModelError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let modified = file
        .metadata()
        .ok()
        .and_then(|meta| meta.modified().ok())
        .map(DateTime::<Utc>::from);
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|source| ModelError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if buf.len() > max_bytes {
        return Err(ModelError::FileTooLarge {
            path: Some(path.to_path_buf()),
            size: buf.len(),
            limit: max_bytes,
        });
    }
    Ok((buf, modified))
}

pub(crate) fn read_capped_utf8_with_hash(
    path: &Path,
    max_bytes: usize,
) -> Result<(String, String, Option<DateTime<Utc>>), ModelError> {
    let (bytes, modified) = read_capped_bytes_and_meta(path, max_bytes)?;
    let content_hash = blake3::hash(&bytes).to_hex().to_string();
    let text = String::from_utf8(bytes).map_err(|err| ModelError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
    })?;
    Ok((text, content_hash, modified))
}

/// Applies the size limit of [`read_capped_utf8_with_hash`] to text that isn't on disk yet.
pub(crate) fn check_model_yaml_size(raw_yaml: &str, path: &Path) -> Result<(), ModelError> {
    if raw_yaml.len() > MAX_MODEL_YAML_BYTES {
        return Err(ModelError::FileTooLarge {
            path: Some(path.to_path_buf()),
            size: raw_yaml.len(),
            limit: MAX_MODEL_YAML_BYTES,
        });
    }
    Ok(())
}

pub(crate) fn is_effectively_empty_yaml(yaml: &str) -> bool {
    let yaml = yaml.strip_prefix('\u{FEFF}').unwrap_or(yaml);
    yaml.lines().all(|line| {
        let trimmed = line.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
        trimmed.is_empty() || trimmed.starts_with('#')
    })
}

pub(crate) fn parse_yaml_mapping(
    raw: &str,
    path: Option<&Path>,
    non_mapping_msg: &str,
) -> Result<serde_json::Map<String, Value>, ModelError> {
    let cleaned = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    if is_effectively_empty_yaml(cleaned) {
        return Ok(serde_json::Map::new());
    }
    let val: Value = serde_saphyr::from_str_with_options(cleaned, model_yaml_options()).map_err(
        |source| ModelError::YamlParse {
            path: path.map(Path::to_path_buf),
            source: Box::new(source),
        },
    )?;
    match val {
        Value::Null => Ok(serde_json::Map::new()),
        Value::Object(map) => Ok(map),
        _ => Err(ModelError::InvalidField {
            field: "root",
            message: non_mapping_msg.to_owned(),
        }),
    }
}

pub(crate) fn parse_strict_naive_date(raw: &str) -> Option<NaiveDate> {
    let bytes = raw.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    if !bytes
        .iter()
        .enumerate()
        .all(|(idx, &b)| idx == 4 || idx == 7 || b.is_ascii_digit())
    {
        return None;
    }
    NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()
}

pub(crate) fn parse_flexible_datetime(
    raw: &str,
    field: &'static str,
) -> Result<DateTime<Utc>, ModelError> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Some(date) = parse_strict_naive_date(raw) {
        let midnight = date.and_hms_opt(0, 0, 0).ok_or_else(|| ModelError::InvalidField {
            field,
            message: format!("failed to construct UTC midnight for date '{raw}'"),
        })?;
        return Ok(midnight.and_utc());
    }
    Err(ModelError::InvalidField {
        field,
        message: format!("expected RFC 3339 timestamp or YYYY-MM-DD date, got '{raw}'"),
    })
}

pub(crate) fn humanize_slug(slug: &str) -> String {
    slug.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = first.to_uppercase().to_string();
                    out.push_str(chars.as_str());
                    out
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
