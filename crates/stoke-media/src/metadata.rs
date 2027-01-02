//! Asset sidecar metadata (`<dir>/.meta/<filename>.yaml`) model and strict YAML 1.2 codec.
//!
//! Sidecars are stored next to assets under `.meta/<filename>.yaml` in deterministic,
//! Git-friendly YAML 1.2 format compatible with `stoke-core`'s `ContentGraph` and `Augmenter`.

use std::path::{Component, Path};

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use stoke_core::media::LocalizedText;
use stoke_core::schema::{AesopNode, FieldValue};

use crate::disk::MediaError;

/// Default focal point centered horizontally and vertically (`[0.5, 0.5]`).
pub const DEFAULT_FOCAL_POINT: [f32; 2] = [0.5, 0.5];

/// Maximum raw byte size permitted for a sidecar `.meta/<filename>.yaml` file (64 KiB).
pub const MAX_SIDECAR_BYTES: usize = 64 * 1024;

/// Reserved directory name holding asset metadata sidecars.
pub const SIDECAR_DIR_NAME: &str = ".meta";

const LARAVEL_TEMP_PREFIX: &str = ".laravel-storage-";
const STOKE_TEMP_PREFIX: &str = ".stoke-tmp-";
const ATOMIC_TEMP_PREFIX: &str = ".tmp.";

/// Persisted metadata for a media asset stored at `<dir>/.meta/<filename>.yaml`.
///
/// `mime` serializes as `mime_type` (and accepts legacy/manual `mime` on read) so sidecars
/// written by `stoke-media` are directly readable by `stoke-core`'s `ContentGraph` and `Augmenter`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetMeta {
    /// Alternative text for accessibility (`<img alt="...">`).
    ///
    /// Supports either a single plain string (`alt: "..."`) or a per-site map
    /// (`alt: { el: "...", en: "..." }`) for multi-site projects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<LocalizedText>,
    /// Optional editorial caption displayed beneath the asset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    /// Optional photographer / attribution credit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credit: Option<String>,
    /// Normalized focal point `[x, y]` with each coordinate in `0.0..=1.0` (default `[0.5, 0.5]`).
    #[serde(default = "default_focal_point")]
    pub focal_point: [f32; 2],
    /// Intrinsic pixel width for raster images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Intrinsic pixel height for raster images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Verified MIME type (serialized as `mime_type` for `stoke-core` compatibility).
    #[serde(rename = "mime_type", alias = "mime")]
    pub mime: String,
    /// Asset file size in bytes.
    pub bytes: u64,
    /// Lowercase hexadecimal BLAKE3 digest of the asset bytes (used for transform cache keys).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    /// Last metadata or asset modification timestamp in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
    /// Arbitrary user-defined Blueprint/custom metadata fields in deterministic key order.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub custom: IndexMap<String, FieldValue>,
}

const fn default_focal_point() -> [f32; 2] {
    DEFAULT_FOCAL_POINT
}

impl AssetMeta {
    /// Returns the default/single alt text (or first non-empty localized entry when no site
    /// context is provided).
    #[must_use]
    pub fn alt_text(&self) -> Option<&str> {
        self.alt.as_ref().and_then(LocalizedText::default_text)
    }

    /// Resolves alt text along an ordered `site_chain` (e.g., `["en", "el"]`).
    #[must_use]
    pub fn alt_for_site(&self, site_chain: &[&str]) -> Option<&str> {
        self.alt.as_ref().and_then(|a| a.resolve(site_chain))
    }

    /// Resolves alt text strictly for `site` (returns plain string for single-language alt, or
    /// only the exact site entry for localized alt).
    #[must_use]
    pub fn alt_for_exact_site(&self, site: &str) -> Option<&str> {
        self.alt.as_ref().and_then(|a| a.resolve_exact(site))
    }

    /// Returns the per-site alt map when localized, or `None` when single-language / unset.
    #[must_use]
    pub fn alt_by_site(&self) -> Option<&IndexMap<String, String>> {
        self.alt.as_ref().and_then(LocalizedText::as_map)
    }

    /// Returns `true` when non-empty alt text is defined (single or localized).
    #[must_use]
    pub fn has_alt(&self) -> bool {
        self.alt.as_ref().is_some_and(|a| !a.is_empty())
    }

    /// Validates semantic invariants on this [`AssetMeta`] instance.
    pub fn validate(&self) -> Result<(), MediaError> {
        validate_focal_point(self.focal_point)?;

        if let Some(LocalizedText::Localized(ref map)) = self.alt {
            for site_key in map.keys() {
                if !is_valid_alt_site_key(site_key) {
                    return Err(MediaError::SidecarParse(format!(
                        "invalid site handle `{}` in localized `alt` map",
                        site_key.escape_debug()
                    )));
                }
            }
        }

        let mime = self.mime.trim();
        if mime.is_empty()
            || !mime.contains('/')
            || mime.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(MediaError::SidecarParse(format!(
                "invalid mime_type `{}` in asset metadata",
                self.mime.escape_debug()
            )));
        }

        validate_custom_values(&self.custom)?;
        Ok(())
    }

    /// Applies an [`AssetMetaUpdate`] patch to editable fields without clobbering intrinsic
    /// `width`, `height`, `mime`, `bytes`, or `content_hash`.
    pub fn apply_update(&mut self, update: AssetMetaUpdate) -> Result<(), MediaError> {
        update.apply_to(self)
    }
}

/// Partial update patch for editable fields on [`AssetMeta`].
///
/// Uses `Option<Option<String>>` for nullable text fields so callers can distinguish between
/// leaving a field unchanged (`None`), setting a value (`Some(Some("..."))`), and clearing it
/// (`Some(None)`). Intrinsic fields (`width`, `height`, `mime`, `bytes`, `content_hash`) are
/// intentionally excluded so metadata edits never corrupt stored file properties.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AssetMetaUpdate {
    /// Replace or clear the entire `alt` field (plain string or per-site map).
    #[serde(default)]
    pub alt: Option<Option<LocalizedText>>,
    /// Atomically update or clear plain `alt` under `MediaService::write_lock` while preserving
    /// sibling languages whenever the existing sidecar already stores a [`LocalizedText::Localized`]
    /// map (updating only [`Self::alt_default_site`] / `"default"` in that case).
    #[serde(default)]
    pub alt_preserve_localized: Option<Option<String>>,
    /// Incrementally update or clear individual site keys in `alt` under `MediaService::write_lock`
    /// without clobbering sibling languages.
    #[serde(default)]
    pub alt_site_updates: IndexMap<String, Option<String>>,
    /// Default site handle used when promoting a single-string `alt` into a localized map during
    /// [`Self::alt_site_updates`] or updating a localized map via [`Self::alt_preserve_localized`].
    #[serde(default)]
    pub alt_default_site: Option<String>,
    /// Update or clear `caption`.
    #[serde(default)]
    pub caption: Option<Option<String>>,
    /// Update or clear `credit`.
    #[serde(default)]
    pub credit: Option<Option<String>>,
    /// Replace `focal_point` (validated within `0.0..=1.0`).
    #[serde(default)]
    pub focal_point: Option<[f32; 2]>,
    /// Replace the `custom` metadata map.
    #[serde(default)]
    pub custom: Option<IndexMap<String, FieldValue>>,
    /// Incrementally upsert individual keys into `custom` under `MediaService::write_lock`
    /// without clobbering unrelated sibling keys.
    #[serde(default)]
    pub custom_updates: IndexMap<String, FieldValue>,
    /// Incrementally remove individual keys from `custom` under `MediaService::write_lock`.
    #[serde(default)]
    pub custom_removals: Vec<String>,
}

impl AssetMetaUpdate {
    /// Creates an empty patch that leaves all fields unchanged.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets or clears `alt` (accepts a plain string, `LocalizedText`, or per-site map).
    #[must_use]
    pub fn with_alt(mut self, alt: Option<impl Into<LocalizedText>>) -> Self {
        self.alt = Some(alt.map(Into::into));
        self
    }

    /// Incrementally updates or clears `alt` for a single `site` handle without clobbering other
    /// languages. Pass `default_site` so an existing single-string `alt` is preserved under the
    /// default site when promoted to a localized map.
    #[must_use]
    pub fn with_alt_for_site(
        mut self,
        site: impl Into<String>,
        alt: Option<impl Into<String>>,
        default_site: Option<impl Into<String>>,
    ) -> Self {
        self.alt_site_updates
            .insert(site.into(), alt.map(Into::into));
        if let Some(ds) = default_site {
            self.alt_default_site = Some(ds.into());
        }
        self
    }

    /// Atomically sets or clears plain `alt` under `MediaService::write_lock` without clobbering
    /// sibling languages when the existing sidecar already stores a per-site localized map.
    #[must_use]
    pub fn with_alt_preserving_localized(
        mut self,
        alt: Option<impl Into<String>>,
        default_site: Option<impl Into<String>>,
    ) -> Self {
        self.alt_preserve_localized = Some(alt.map(Into::into));
        if let Some(ds) = default_site {
            self.alt_default_site = Some(ds.into());
        }
        self
    }

    /// Sets or clears `caption`.
    #[must_use]
    pub fn with_caption(mut self, caption: Option<impl Into<String>>) -> Self {
        self.caption = Some(caption.map(Into::into));
        self
    }

    /// Sets or clears `credit`.
    #[must_use]
    pub fn with_credit(mut self, credit: Option<impl Into<String>>) -> Self {
        self.credit = Some(credit.map(Into::into));
        self
    }

    /// Sets `focal_point`.
    #[must_use]
    pub fn with_focal_point(mut self, focal_point: [f32; 2]) -> Self {
        self.focal_point = Some(focal_point);
        self
    }

    /// Replaces `custom` metadata fields.
    #[must_use]
    pub fn with_custom(mut self, custom: IndexMap<String, FieldValue>) -> Self {
        self.custom = Some(custom);
        self
    }

    /// Incrementally sets or updates a single key in `custom` without replacing sibling keys.
    #[must_use]
    pub fn with_custom_entry(mut self, key: impl Into<String>, value: FieldValue) -> Self {
        let k = key.into();
        self.custom_removals.retain(|existing| existing != &k);
        self.custom_updates.insert(k, value);
        self
    }

    /// Incrementally removes a single key from `custom` without replacing sibling keys.
    #[must_use]
    pub fn without_custom_key(mut self, key: impl Into<String>) -> Self {
        let k = key.into();
        self.custom_updates.shift_remove(&k);
        if !self.custom_removals.iter().any(|existing| existing == &k) {
            self.custom_removals.push(k);
        }
        self
    }

    /// Returns `true` if applying this patch to `meta` would leave all editable fields unchanged.
    #[must_use]
    pub fn is_noop_for(&self, meta: &AssetMeta) -> bool {
        let mut next_alt = match &self.alt {
            Some(v) => v.clone(),
            None => meta.alt.clone(),
        };
        if let Some(ref val) = self.alt_preserve_localized {
            next_alt = LocalizedText::apply_preserving_localized(
                next_alt,
                val.clone(),
                self.alt_default_site.as_deref(),
            );
        }
        for (site, val) in &self.alt_site_updates {
            next_alt = LocalizedText::apply_site_update(
                next_alt,
                site,
                val.clone(),
                self.alt_default_site.as_deref(),
            );
        }
        if next_alt != meta.alt
            || !self.caption.as_ref().is_none_or(|v| &meta.caption == v)
            || !self.credit.as_ref().is_none_or(|v| &meta.credit == v)
            || !self.focal_point.is_none_or(|fp| meta.focal_point == fp)
        {
            return false;
        }
        if self.custom.is_none()
            && self.custom_removals.is_empty()
            && self.custom_updates.is_empty()
        {
            return true;
        }
        let mut next_custom = self.custom.clone().unwrap_or_else(|| meta.custom.clone());
        for key in &self.custom_removals {
            next_custom.shift_remove(key);
        }
        for (key, value) in &self.custom_updates {
            next_custom.insert(key.clone(), value.clone());
        }
        next_custom == meta.custom
    }

    /// Validates and applies this patch to `meta`, updating `updated_at`.
    ///
    /// Validation runs before any field is mutated so invalid patches leave `meta` untouched.
    pub fn apply_to(self, meta: &mut AssetMeta) -> Result<(), MediaError> {
        if let Some(focal) = self.focal_point {
            validate_focal_point(focal)?;
        }
        if let Some(Some(LocalizedText::Localized(ref map))) = self.alt {
            for site_key in map.keys() {
                if !is_valid_alt_site_key(site_key) {
                    return Err(MediaError::SidecarParse(format!(
                        "invalid site handle `{}` in localized `alt` update",
                        site_key.escape_debug()
                    )));
                }
            }
        }
        for site_key in self.alt_site_updates.keys() {
            if !is_valid_alt_site_key(site_key) {
                return Err(MediaError::SidecarParse(format!(
                    "invalid site handle `{}` in localized `alt` update",
                    site_key.escape_debug()
                )));
            }
        }
        if let Some(ref default_site) = self.alt_default_site {
            let trimmed = default_site.trim();
            if !trimmed.is_empty() && !is_valid_alt_site_key(trimmed) {
                return Err(MediaError::SidecarParse(format!(
                    "invalid default site handle `{}` in localized `alt` update",
                    default_site.escape_debug()
                )));
            }
        }
        if let Some(ref custom) = self.custom {
            validate_custom_values(custom)?;
        }
        if !self.custom_updates.is_empty() {
            validate_custom_values(&self.custom_updates)?;
        }

        if let Some(alt) = self.alt {
            meta.alt = alt;
        }
        if let Some(val) = self.alt_preserve_localized {
            meta.alt = LocalizedText::apply_preserving_localized(
                meta.alt.take(),
                val,
                self.alt_default_site.as_deref(),
            );
        }
        for (site, val) in self.alt_site_updates {
            meta.alt = LocalizedText::apply_site_update(
                meta.alt.take(),
                &site,
                val,
                self.alt_default_site.as_deref(),
            );
        }
        if let Some(caption) = self.caption {
            meta.caption = caption;
        }
        if let Some(credit) = self.credit {
            meta.credit = credit;
        }
        if let Some(focal) = self.focal_point {
            meta.focal_point = focal;
        }
        if let Some(custom) = self.custom {
            meta.custom = custom;
        }
        for key in self.custom_removals {
            meta.custom.shift_remove(&key);
        }
        for (key, value) in self.custom_updates {
            meta.custom.insert(key, value);
        }
        meta.updated_at = Some(Utc::now());
        Ok(())
    }
}

/// Validates that a focal point `[x, y]` contains finite numbers within `0.0..=1.0`.
pub fn validate_focal_point(focal: [f32; 2]) -> Result<(), MediaError> {
    let [x, y] = focal;
    if !x.is_finite()
        || !y.is_finite()
        || !(0.0..=1.0).contains(&x)
        || !(0.0..=1.0).contains(&y)
    {
        return Err(MediaError::InvalidFocalPoint { x, y });
    }
    Ok(())
}

fn is_valid_alt_site_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn validate_custom_values(map: &IndexMap<String, FieldValue>) -> Result<(), MediaError> {
    for val in map.values() {
        validate_field_value_finite(val)?;
    }
    Ok(())
}

fn validate_field_value_finite(val: &FieldValue) -> Result<(), MediaError> {
    match val {
        FieldValue::Float(f) if !f.is_finite() => Err(MediaError::SidecarSerialize(
            "non-finite float in asset custom metadata".to_owned(),
        )),
        FieldValue::List(items) => {
            for item in items {
                validate_field_value_finite(item)?;
            }
            Ok(())
        }
        FieldValue::Map(map) => validate_custom_values(map),
        FieldValue::Replicator(blocks) => {
            for block in blocks {
                validate_custom_values(&block.values)?;
            }
            Ok(())
        }
        FieldValue::Aesop(nodes) => {
            for node in nodes {
                if let AesopNode::Set { values, .. } = node {
                    validate_custom_values(values)?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Reserved top-level directory prefix for private non-media operational objects
/// (visitor form uploads, stateless Git mutation staging) when sharing an object-storage bucket.
pub const PRIVATE_RESERVED_DIR_NAME: &str = "_private";

/// Returns `true` if `rel_path` resides inside a `.meta` sidecar directory (case-insensitive to
/// defend macOS APFS and Windows NTFS filesystems against `.META` casing bypasses).
#[must_use]
pub fn is_sidecar_path(rel_path: &str) -> bool {
    rel_path
        .split(['/', '\\'])
        .any(|segment| segment.eq_ignore_ascii_case(SIDECAR_DIR_NAME))
}

/// Returns `true` if `rel_path` targets the reserved top-level `_private` operational namespace
/// (case-insensitive), preventing CMS media endpoints, `/img/*`, MCP, or AI attachments from
/// accessing private visitor form uploads or Git staging objects on a shared bucket.
#[must_use]
pub fn is_reserved_private_path(rel_path: &str) -> bool {
    rel_path
        .split(['/', '\\'])
        .find(|segment| !segment.is_empty() && *segment != ".")
        .is_some_and(|first| first.eq_ignore_ascii_case(PRIVATE_RESERVED_DIR_NAME))
}

/// Validates and normalizes an asset-relative POSIX path, rejecting `.meta` segments,
/// traversal, leading/trailing slashes, backslashes, Windows prefixes, control chars,
/// and reserved temporary file prefixes.
pub fn normalize_asset_rel_path(raw: &str) -> Result<String, MediaError> {
    if raw.is_empty() {
        return Err(MediaError::InvalidPath("asset path must not be empty".to_owned()));
    }
    if raw.contains('\0') || raw.chars().any(char::is_control) {
        return Err(MediaError::InvalidPath(format!(
            "asset path `{}` contains control characters",
            raw.escape_debug()
        )));
    }
    if raw.contains('\\') || has_windows_drive_prefix(raw) {
        return Err(MediaError::InvalidPath(format!(
            "asset path `{}` contains disallowed separator or drive prefix",
            raw.escape_debug()
        )));
    }
    if raw.starts_with('/') || raw.ends_with('/') || Path::new(raw).is_absolute() {
        return Err(MediaError::InvalidPath(format!(
            "asset path `{}` must be a relative file path without leading or trailing slashes",
            raw.escape_debug()
        )));
    }

    let mut segments = Vec::new();
    for component in Path::new(raw).components() {
        match component {
            Component::Normal(seg) => {
                let Some(s) = seg.to_str() else {
                    return Err(MediaError::InvalidPath(format!(
                        "asset path `{}` must be valid UTF-8",
                        raw.escape_debug()
                    )));
                };
                if s.is_empty() || s.contains(':') || has_windows_drive_prefix(s) {
                    return Err(MediaError::InvalidPath(format!(
                        "asset path `{}` contains invalid segment `{}`",
                        raw.escape_debug(),
                        s.escape_debug()
                    )));
                }
                if s.eq_ignore_ascii_case(SIDECAR_DIR_NAME) {
                    return Err(MediaError::InvalidPath(format!(
                        "asset path `{}` cannot target reserved `{SIDECAR_DIR_NAME}` directory",
                        raw.escape_debug()
                    )));
                }
                if segments.is_empty() && s.eq_ignore_ascii_case(PRIVATE_RESERVED_DIR_NAME) {
                    return Err(MediaError::InvalidPath(format!(
                        "asset path `{}` cannot target reserved `{PRIVATE_RESERVED_DIR_NAME}` directory",
                        raw.escape_debug()
                    )));
                }
                if is_reserved_temp_name(s) {
                    return Err(MediaError::InvalidPath(format!(
                        "asset path `{}` uses reserved temporary file prefix",
                        raw.escape_debug()
                    )));
                }
                segments.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(MediaError::InvalidPath(format!(
                    "asset path `{}` contains forbidden parent traversal `..`",
                    raw.escape_debug()
                )));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(MediaError::InvalidPath(format!(
                    "asset path `{}` must be relative",
                    raw.escape_debug()
                )));
            }
        }
    }

    if segments.is_empty() {
        return Err(MediaError::InvalidPath("asset path must not be empty".to_owned()));
    }

    Ok(segments.join("/"))
}

fn has_windows_drive_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub(crate) fn is_reserved_temp_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(LARAVEL_TEMP_PREFIX)
        || lower.starts_with(STOKE_TEMP_PREFIX)
        || lower.starts_with(ATOMIC_TEMP_PREFIX)
}

/// Maps a relative asset path to its `.meta/<filename>.yaml` sidecar path.
///
/// Examples:
/// - `"heroes/cover.jpg"` -> `"heroes/.meta/cover.jpg.yaml"`
/// - `"cover.jpg"` -> `".meta/cover.jpg.yaml"`
///
/// Rejects paths containing `.meta` segments, `..`, leading/trailing `/`, backslashes,
/// Windows drive prefixes, control characters, or reserved temporary prefixes.
pub fn sidecar_path_for(asset_rel_path: &str) -> Result<String, MediaError> {
    let normalized = normalize_asset_rel_path(asset_rel_path)?;
    match normalized.rsplit_once('/') {
        Some((parent, file_name)) => Ok(format!("{parent}/{SIDECAR_DIR_NAME}/{file_name}.yaml")),
        None => Ok(format!("{SIDECAR_DIR_NAME}/{normalized}.yaml")),
    }
}

/// Returns the locked `serde-saphyr` YAML 1.2 deserialization options for asset sidecar files.
///
/// Enforces YAML 1.2 strict booleans, rejects duplicate keys, merge keys, non-finite floats,
/// anchors/aliases (zero alias replay), and enforces a 64 KiB reader budget with depth <= 16.
#[must_use]
pub fn sidecar_parse_options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        strict_booleans: true,
        legacy_octal_numbers: false,
        leading_zero_numbers_as_strings: true,
        underscored_numbers_as_strings: true,
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
        merge_keys: serde_saphyr::MergeKeyPolicy::Error,
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::Reject,
        budget: serde_saphyr::budget! {
            max_reader_input_bytes: Some(MAX_SIDECAR_BYTES),
            max_documents: 1,
            max_depth: 16,
            flow_nesting_limit: 8,
            max_events: 10_000,
            max_nodes: 5_000,
            max_total_scalar_bytes: MAX_SIDECAR_BYTES,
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

/// Returns the locked `serde-saphyr` serialization options for asset sidecar files.
///
/// Produces deterministic 2-space indented YAML with literal block scalars for multiline strings,
/// no unexpected single-line wrapping, and defensive YAML 1.1 trap quoting.
#[must_use]
pub fn sidecar_serializer_options() -> serde_saphyr::SerializerOptions {
    serde_saphyr::ser_options! {
        indent_step: 2,
        compact_list_indent: false,
        prefer_block_scalars: true,
        folded_wrap_chars: usize::MAX,
        yaml_12: false,
    }
}

/// Parses and validates an [`AssetMeta`] from strict YAML 1.2 sidecar content.
///
/// Enforces the 64 KiB byte cap, strict YAML 1.2 options (no anchors, aliases, merge keys,
/// duplicate keys, or non-finite floats), and focal point bounds `0.0..=1.0`.
pub fn parse_sidecar_yaml(raw: &str) -> Result<AssetMeta, MediaError> {
    if raw.len() > MAX_SIDECAR_BYTES {
        return Err(MediaError::SidecarParse(format!(
            "sidecar YAML size ({} bytes) exceeds maximum allowed ({MAX_SIDECAR_BYTES} bytes)",
            raw.len()
        )));
    }

    let cleaned = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let meta: AssetMeta = serde_saphyr::from_str_with_options(cleaned, sidecar_parse_options())
        .map_err(|err| MediaError::SidecarParse(err.to_string()))?;

    meta.validate()?;
    Ok(meta)
}

/// Serializes an [`AssetMeta`] into deterministic LF-terminated YAML 1.2 sidecar text.
///
/// Enforces [`MAX_SIDECAR_BYTES`] and the strict `serde-saphyr` reader budget (`max_nodes`,
/// `max_events`, `max_depth`) prior to returning so Stoke never writes a `.meta/*.yaml` sidecar
/// that cannot be parsed back on subsequent reads.
pub fn serialize_sidecar_yaml(meta: &AssetMeta) -> Result<String, MediaError> {
    meta.validate()?;

    let mut rendered = serde_saphyr::to_string_with_options(meta, sidecar_serializer_options())
        .map_err(|err| MediaError::SidecarSerialize(err.to_string()))?;

    if rendered.contains('\r') {
        rendered = rendered.replace("\r\n", "\n").replace('\r', "\n");
    }
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }

    if rendered.len() > MAX_SIDECAR_BYTES {
        return Err(MediaError::SidecarSerialize(format!(
            "sidecar YAML size ({} bytes) exceeds maximum allowed ({MAX_SIDECAR_BYTES} bytes)",
            rendered.len()
        )));
    }
    // Verify round-trip parseability against the locked reader budget (max_nodes/max_events/depth).
    parse_sidecar_yaml(&rendered).map_err(|err| {
        MediaError::SidecarSerialize(format!(
            "sidecar YAML exceeds safe parser budget and cannot be persisted: {err}"
        ))
    })?;

    Ok(rendered)
}

/// Computes a deterministic BLAKE3 hex ETag for an [`AssetMeta`] sidecar.
///
/// Hashes the canonical YAML 1.2 sidecar representation so any metadata mutation (`alt`,
/// `caption`, `credit`, `focal_point`, `custom`, `updated_at`) changes the ETag deterministically,
/// falling back to `meta.content_hash` only if serialization fails.
#[must_use]
pub fn asset_meta_etag(meta: &AssetMeta) -> Option<String> {
    match serialize_sidecar_yaml(meta) {
        Ok(yaml) => Some(blake3::hash(yaml.as_bytes()).to_hex().to_string()),
        Err(_) => meta.content_hash.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn sample_meta() -> AssetMeta {
        let mut custom = IndexMap::new();
        custom.insert("photographer".to_owned(), FieldValue::String("Ada Lovelace".to_owned()));
        custom.insert("featured".to_owned(), FieldValue::Bool(true));
        custom.insert("rating".to_owned(), FieldValue::Integer(5));
        custom.insert(
            "tags".to_owned(),
            FieldValue::List(vec![
                FieldValue::String("hero".to_owned()),
                FieldValue::String("NO".to_owned()),
            ]),
        );

        AssetMeta {
            alt: Some(LocalizedText::from("Mountain sunrise over alpine ridge")),
            caption: Some("Captured at dawn.".to_owned()),
            credit: Some("Stoke Studio".to_owned()),
            focal_point: [0.25, 0.75],
            width: Some(1920),
            height: Some(1080),
            mime: "image/jpeg".to_owned(),
            bytes: 245_120,
            content_hash: Some("a".repeat(64)),
            updated_at: Some(Utc.with_ymd_and_hms(2026, 6, 15, 12, 30, 0).unwrap()),
            custom,
        }
    }

    #[test]
    fn sidecar_path_maps_root_and_nested_paths() {
        assert_eq!(sidecar_path_for("cover.jpg").unwrap(), ".meta/cover.jpg.yaml");
        assert_eq!(
            sidecar_path_for("heroes/cover.jpg").unwrap(),
            "heroes/.meta/cover.jpg.yaml"
        );
        assert_eq!(
            sidecar_path_for("a/b/c/photo.png").unwrap(),
            "a/b/c/.meta/photo.png.yaml"
        );
        assert_eq!(
            sidecar_path_for("./heroes/./cover.jpg").unwrap(),
            "heroes/.meta/cover.jpg.yaml"
        );
    }

    #[test]
    fn sidecar_path_rejects_unsafe_and_reserved_paths() {
        for bad in [
            "",
            ".",
            "./.",
            "/etc/passwd",
            "heroes/",
            "../escape.png",
            "heroes/../escape.png",
            r"heroes\cover.jpg",
            "C:/cover.jpg",
            "heroes/foo:bar.jpg",
            "heroes/bad\0.jpg",
            "heroes/bad\n.jpg",
            ".meta/cover.jpg.yaml",
            "heroes/.meta/cover.jpg.yaml",
            ".tmp.1234",
            "heroes/.stoke-tmp-abc",
            "heroes/.laravel-storage-xyz",
        ] {
            assert!(
                matches!(sidecar_path_for(bad), Err(MediaError::InvalidPath(_))),
                "expected InvalidPath for {bad:?}"
            );
        }
    }

    #[test]
    fn detects_sidecar_paths() {
        assert!(is_sidecar_path(".meta/cover.jpg.yaml"));
        assert!(is_sidecar_path("heroes/.meta/cover.jpg.yaml"));
        assert!(is_sidecar_path("a/b/.meta/c.png.yaml"));
        assert!(!is_sidecar_path("heroes/cover.jpg"));
        assert!(!is_sidecar_path("heroes/metadata/cover.jpg"));
        assert!(!is_sidecar_path("heroes/.metadata/cover.jpg"));
    }

    #[test]
    fn yaml_round_trip_is_deterministic_and_stoke_core_compatible() {
        let meta = sample_meta();
        let yaml_a = serialize_sidecar_yaml(&meta).unwrap();
        let yaml_b = serialize_sidecar_yaml(&meta).unwrap();
        assert_eq!(yaml_a, yaml_b);
        assert!(!yaml_a.contains('\r'));
        assert!(yaml_a.ends_with('\n'));
        // Must emit `mime_type:` for `stoke-core` compatibility.
        assert!(yaml_a.contains("mime_type: image/jpeg"));
        assert!(!yaml_a.contains("\nmime:"));

        let parsed = parse_sidecar_yaml(&yaml_a).unwrap();
        assert_eq!(parsed, meta);

        // Verify `stoke-core` YAML 1.2 options parse our emitted sidecar identically.
        let as_json: serde_json::Value =
            serde_saphyr::from_str_with_options(&yaml_a, stoke_core::models::model_yaml_options())
                .unwrap();
        assert_eq!(as_json["mime_type"], "image/jpeg");
        assert_eq!(as_json["alt"], "Mountain sunrise over alpine ridge");
        assert_eq!(as_json["width"], 1920);
        assert_eq!(as_json["height"], 1080);
    }

    #[test]
    fn accepts_legacy_mime_alias_and_default_focal_point() {
        let legacy_yaml = "mime: image/png\nbytes: 1234\n";
        let parsed = parse_sidecar_yaml(legacy_yaml).unwrap();
        assert_eq!(parsed.mime, "image/png");
        assert_eq!(parsed.bytes, 1234);
        assert_eq!(parsed.focal_point, [0.5, 0.5]);
        assert!(parsed.custom.is_empty());
    }

    #[test]
    fn validates_focal_point_bounds() {
        assert!(validate_focal_point([0.0, 0.0]).is_ok());
        assert!(validate_focal_point([1.0, 1.0]).is_ok());
        assert!(validate_focal_point([0.5, 0.5]).is_ok());

        for bad in [
            [-0.01, 0.5],
            [0.5, 1.01],
            [f32::NAN, 0.5],
            [0.5, f32::INFINITY],
            [f32::NEG_INFINITY, 0.5],
        ] {
            assert!(matches!(
                validate_focal_point(bad),
                Err(MediaError::InvalidFocalPoint { .. })
            ));
        }

        let bad_yaml = "mime_type: image/png\nbytes: 100\nfocal_point:\n  - 1.5\n  - 0.5\n";
        assert!(matches!(
            parse_sidecar_yaml(bad_yaml),
            Err(MediaError::InvalidFocalPoint { .. })
        ));
    }

    #[test]
    fn rejects_anchor_bombs_duplicate_keys_merge_keys_and_oversized_sidecars() {
        let anchor_bomb = "\
a: &a [\"lol\", \"lol\"]
b: [*a, *a]
mime_type: image/png
bytes: 10
";
        assert!(matches!(
            parse_sidecar_yaml(anchor_bomb),
            Err(MediaError::SidecarParse(_))
        ));

        let dup_keys = "\
mime_type: image/png
mime_type: image/jpeg
bytes: 10
";
        assert!(matches!(
            parse_sidecar_yaml(dup_keys),
            Err(MediaError::SidecarParse(_))
        ));

        let non_finite_focal = "\
mime_type: image/png
bytes: 10
focal_point: [.nan, 0.5]
";
        assert!(matches!(
            parse_sidecar_yaml(non_finite_focal),
            Err(MediaError::SidecarParse(_) | MediaError::InvalidFocalPoint { .. })
        ));

        let non_finite_custom = "\
mime_type: image/png
bytes: 10
custom:
  bad_num: .inf
";
        assert!(matches!(
            parse_sidecar_yaml(non_finite_custom),
            Err(MediaError::SidecarParse(_))
        ));

        let merge_keys = "\
base:
  a: 1
merged:
  <<: { a: 1 }
mime_type: image/png
bytes: 10
";
        assert!(matches!(
            parse_sidecar_yaml(merge_keys),
            Err(MediaError::SidecarParse(_))
        ));

        let huge = format!("mime_type: image/png\nbytes: 10\nalt: \"{}\"\n", "x".repeat(MAX_SIDECAR_BYTES + 1));
        assert!(matches!(
            parse_sidecar_yaml(&huge),
            Err(MediaError::SidecarParse(_))
        ));
    }

    #[test]
    fn update_patch_preserves_intrinsic_fields_and_is_atomic_on_error() {
        let mut meta = sample_meta();
        let original_width = meta.width;
        let original_height = meta.height;
        let original_mime = meta.mime.clone();
        let original_bytes = meta.bytes;
        let original_hash = meta.content_hash.clone();

        // Invalid focal point leaves `meta` completely unchanged.
        let bad_patch = AssetMetaUpdate::new()
            .with_alt(Some("Should not apply"))
            .with_focal_point([2.0, 0.5]);
        assert!(matches!(
            meta.apply_update(bad_patch),
            Err(MediaError::InvalidFocalPoint { .. })
        ));
        assert_eq!(meta.alt_text(), Some("Mountain sunrise over alpine ridge"));

        // Valid patch updates editable fields and preserves intrinsic properties.
        let mut new_custom = IndexMap::new();
        new_custom.insert("license".to_owned(), FieldValue::String("CC-BY-4.0".to_owned()));
        let patch = AssetMetaUpdate::new()
            .with_alt(Some("Updated alt"))
            .with_caption(None::<String>)
            .with_focal_point([0.8, 0.2])
            .with_custom(new_custom.clone());
        meta.apply_update(patch).unwrap();

        assert_eq!(meta.alt_text(), Some("Updated alt"));
        assert_eq!(meta.caption, None);
        assert_eq!(meta.credit.as_deref(), Some("Stoke Studio"));
        assert_eq!(meta.focal_point, [0.8, 0.2]);
        assert_eq!(meta.custom, new_custom);
        assert_eq!(meta.width, original_width);
        assert_eq!(meta.height, original_height);
        assert_eq!(meta.mime, original_mime);
        assert_eq!(meta.bytes, original_bytes);
        assert_eq!(meta.content_hash, original_hash);
    }

    #[test]
    fn rejects_non_finite_floats_nested_in_replicator_and_aesop_custom_fields() {
        let mut meta = sample_meta();
        let mut block_vals = IndexMap::new();
        block_vals.insert("ratio".to_owned(), FieldValue::Float(f64::NAN));
        meta.custom.insert(
            "blocks".to_owned(),
            FieldValue::Replicator(vec![stoke_core::schema::ReplicatorBlock {
                id: "b1".to_owned(),
                block_type: "hero".to_owned(),
                enabled: true,
                values: block_vals,
            }]),
        );
        assert!(matches!(meta.validate(), Err(MediaError::SidecarSerialize(_))));

        let mut meta2 = sample_meta();
        let mut set_vals = IndexMap::new();
        set_vals.insert("scale".to_owned(), FieldValue::Float(f64::INFINITY));
        meta2.custom.insert(
            "notes".to_owned(),
            FieldValue::Aesop(vec![AesopNode::Set {
                id: "s1".to_owned(),
                block_type: "callout".to_owned(),
                enabled: true,
                values: set_vals,
            }]),
        );
        assert!(matches!(meta2.validate(), Err(MediaError::SidecarSerialize(_))));
    }

    #[test]
    fn sidecar_and_temp_checks_are_ascii_case_insensitive() {
        assert!(is_sidecar_path(".meta/photo.png.yaml"));
        assert!(is_sidecar_path(".META/photo.png.yaml"));
        assert!(is_sidecar_path("home/.Meta/whale.svg.yaml"));
        assert!(!is_sidecar_path("home/meta/whale.svg"));

        assert!(normalize_asset_rel_path(".META/photo.png.yaml").is_err());
        assert!(normalize_asset_rel_path("home/.Meta/whale.svg.yaml").is_err());
        assert!(normalize_asset_rel_path(".STOKE-TMP-123.png").is_err());
        assert!(normalize_asset_rel_path("home/.TMP.upload").is_err());
        assert!(normalize_asset_rel_path(".LARAVEL-STORAGE-abc").is_err());
    }

    #[test]
    fn asset_meta_etag_is_deterministic_and_changes_on_metadata_edit() {
        let mut meta = sample_meta();
        let etag_a = asset_meta_etag(&meta).expect("computed etag");
        let etag_b = asset_meta_etag(&meta).expect("computed etag");
        assert_eq!(etag_a, etag_b);
        assert_eq!(etag_a.len(), 64);

        meta.alt = Some(LocalizedText::from("Updated alt text"));
        let etag_c = asset_meta_etag(&meta).expect("updated etag");
        assert_ne!(etag_a, etag_c);
    }

    #[test]
    fn localized_alt_map_roundtrips_and_supports_per_site_updates() {
        let yaml = "\
alt:
  el: Ανατολή στο λιμάνι
  en: Sunrise over harbor
mime_type: image/jpeg
bytes: 4096
";
        let mut meta = parse_sidecar_yaml(yaml).unwrap();
        assert_eq!(meta.alt_for_site(&["el"]), Some("Ανατολή στο λιμάνι"));
        assert_eq!(meta.alt_for_site(&["en", "el"]), Some("Sunrise over harbor"));
        assert_eq!(meta.alt_for_site(&["fr", "el"]), Some("Ανατολή στο λιμάνι"));

        // Per-site patch updates only `fr` while keeping `el` and `en` intact.
        let patch = AssetMetaUpdate::new().with_alt_for_site(
            "fr",
            Some("Lever de soleil"),
            Some("el"),
        );
        assert!(!patch.is_noop_for(&meta));
        meta.apply_update(patch).unwrap();
        assert_eq!(meta.alt_for_exact_site("el"), Some("Ανατολή στο λιμάνι"));
        assert_eq!(meta.alt_for_exact_site("en"), Some("Sunrise over harbor"));
        assert_eq!(meta.alt_for_exact_site("fr"), Some("Lever de soleil"));

        let out_yaml = serialize_sidecar_yaml(&meta).unwrap();
        let reparsed = parse_sidecar_yaml(&out_yaml).unwrap();
        assert_eq!(reparsed.alt, meta.alt);
    }
}
