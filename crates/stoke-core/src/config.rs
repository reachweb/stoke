//! Brand and CMS configuration loader (`config/stoke.yaml`).
//!
//! Loads Stoke CMS configuration using YAML 1.2 (`serde-saphyr` v2.2) with locked
//! DoS budgets, strict YAML 1.2 booleans, duplicate-key rejection, `${ENV_VAR}` /
//! `${ENV_VAR:-default}` interpolation in string values, `STOKE_*` environment
//! variable overrides, and semantic validation.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum raw YAML configuration size accepted by the loader (1 MiB).
pub const MAX_CONFIG_BYTES: usize = 1_048_576;

/// Default maximum upload size for media assets (25 MiB).
pub const DEFAULT_MAX_UPLOAD_BYTES: u64 = 25 * 1024 * 1024;

/// Default lifetime (in days) for Control Panel "Remember this device" cookies.
pub const DEFAULT_AUTH_REMEMBER_DAYS: u32 = 30;

/// Browser ceiling (in days) for persistent cookies (`400` days per RFC 6265bis / Chrome).
pub const MAX_AUTH_REMEMBER_DAYS: u32 = 400;

/// Default maximum agent loop steps per AI request.
pub const DEFAULT_AI_MAX_STEPS: usize = 8;

/// Hard upper bound on agent loop steps per AI request.
pub const MAX_AI_MAX_STEPS: usize = 25;

/// Default maximum output tokens per AI request.
pub const DEFAULT_AI_MAX_TOKENS_PER_REQUEST: u32 = 4_096;

/// Default per-user AI requests per minute limit.
pub const DEFAULT_AI_RATE_LIMIT_RPM: u32 = 30;

/// Default vector dimensionality for semantic embeddings.
pub const DEFAULT_AI_EMBEDDING_DIMENSIONS: u32 = 1_536;

/// Default cache TTL (in days) for cached individual embeddings.
pub const DEFAULT_AI_EMBEDDING_CACHE_TTL_DAYS: u32 = 30;

/// Maximum cache TTL (in days) for cached embeddings (10 years).
pub const MAX_AI_EMBEDDING_CACHE_TTL_DAYS: u32 = 3_650;

/// Default maximum attachment size (10 MiB) read for multimodal AI calls.
pub const DEFAULT_AI_MAX_ATTACHMENT_BYTES: u64 = 10 * 1024 * 1024;

/// Default debounce delay (in seconds) before a queued Git sync job runs.
pub const DEFAULT_GIT_DISPATCH_DELAY_SECONDS: u64 = 60;

/// Maximum allowed debounce delay (in seconds) before a queued Git sync job runs (1 hour).
pub const MAX_GIT_DISPATCH_DELAY_SECONDS: u64 = 3_600;

/// Reserved internal failover provider name managed by Stoke's `App` boot wiring.
pub const INTERNAL_AI_FAILOVER_PROVIDER_NAME: &str = "stoke-default";

/// Returns the locked `serde-saphyr` v2.2 deserialization options for Stoke
/// configuration, blueprint, and collection YAML files.
///
/// Enforces YAML 1.2 strict booleans (`"NO"`, `"on"`, `"yes"`, `"off"` remain strings),
/// rejects duplicate mapping keys, merge keys (`<<`), non-finite floats, and `!include`
/// directives, and caps parsing/alias expansion budgets against billion-laughs payloads.
pub fn config_yaml_options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        strict_booleans: true,
        legacy_octal_numbers: false,
        leading_zero_numbers_as_strings: true,
        underscored_numbers_as_strings: true,
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
        merge_keys: serde_saphyr::MergeKeyPolicy::Error,
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::Reject,
        budget: serde_saphyr::budget! {
            max_reader_input_bytes: Some(MAX_CONFIG_BYTES),
            max_documents: 1,
            max_depth: 24,
            flow_nesting_limit: 16,
            max_events: 50_000,
            max_nodes: 25_000,
            max_total_scalar_bytes: MAX_CONFIG_BYTES,
            max_anchors: 64,
            max_aliases: 128,
            max_recorded_anchor_events: 2_000,
            max_recorded_anchor_bytes: 262_144,
            max_merge_keys: 0,
            max_inclusion_depth: 0,
            enforce_alias_anchor_ratio: true,
            alias_anchor_min_aliases: 16,
            alias_anchor_ratio_multiplier: 4,
        },
        alias_limits: serde_saphyr::alias_limits! {
            max_total_replayed_events: 4_000,
            max_replay_stack_depth: 8,
            max_alias_expansions_per_anchor: 16,
        },
    }
}

/// Errors produced when reading, parsing, interpolating, overriding, or validating `StokeConfig`.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Failed to read the configuration file from disk.
    #[error("failed to read config file '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Raw YAML input exceeded [`MAX_CONFIG_BYTES`].
    #[error("config input size ({size} bytes) exceeds maximum allowed ({max_bytes} bytes)")]
    FileTooLarge { size: usize, max_bytes: usize },

    /// YAML 1.2 parsing or security-budget violation.
    #[error("failed to parse YAML configuration: {0}")]
    YamlParse(#[from] serde_saphyr::Error),

    /// Deserializing the interpolated YAML structure into [`StokeConfig`] failed.
    #[error("invalid configuration structure: {0}")]
    Deserialize(#[from] serde_json::Error),

    /// An unrecognized key appeared in `config/stoke.yaml` (typo or newer Stoke version).
    #[error("{}", format_unknown_key_error(.key, .path.as_deref()))]
    UnknownKey {
        /// Dotted key path (for example `"git.future_key"` or `"unknown_top_level"`).
        key: String,
        /// Configuration file path when loaded from disk.
        path: Option<PathBuf>,
        /// Underlying serde deserialization error text.
        detail: String,
    },

    /// The root YAML document was neither empty/null nor a mapping.
    #[error("configuration root must be a YAML mapping")]
    InvalidRootType,

    /// Referenced `${ENV_VAR}` was not set and had no `:-default` fallback.
    #[error("missing required environment variable '${{{var}}}' in configuration")]
    MissingEnvVar { var: String },

    /// Malformed `${...}` environment placeholder syntax in configuration.
    #[error("invalid environment placeholder in configuration: {message}")]
    InvalidEnvPlaceholder { message: String },

    /// A `STOKE_*` environment override could not be parsed into the target type.
    #[error("invalid environment override {var}='{value}': expected {expected}")]
    InvalidEnvOverride {
        var: &'static str,
        value: String,
        expected: &'static str,
    },

    /// Color value is not a valid `#RGB` or `#RRGGBB` hex string.
    #[error("invalid hex color for '{field}': '{value}' (expected #RGB or #RRGGBB)")]
    InvalidHexColor { field: &'static str, value: String },

    /// Path prefix is not a valid normalized URL mount path.
    #[error("invalid path prefix for '{field}': '{value}'")]
    InvalidPathPrefix { field: &'static str, value: String },

    /// No sites were configured.
    #[error("configuration must define at least one site")]
    NoSitesConfigured,

    /// Two or more sites share the same handle.
    #[error("duplicate site handle '{handle}'")]
    DuplicateSiteHandle { handle: String },

    /// Zero or multiple sites were marked as `default: true`.
    #[error("exactly one site must be marked as default, found {count}")]
    InvalidDefaultSiteCount { count: usize },

    /// A site's `fallback_site` references itself or a non-existent handle.
    #[error("site '{site}' references invalid fallback_site '{fallback}'")]
    InvalidFallbackSite { site: String, fallback: String },

    /// A field failed semantic validation.
    #[error("invalid configuration for '{field}': {message}")]
    InvalidField {
        field: &'static str,
        message: String,
    },
}

impl ConfigError {
    /// Attaches the source file `path` to errors that report a configuration filename.
    #[must_use]
    pub fn with_path(self, file_path: &Path) -> Self {
        match self {
            Self::UnknownKey { key, detail, .. } => Self::UnknownKey {
                key,
                path: Some(file_path.to_path_buf()),
                detail,
            },
            other => other,
        }
    }
}

fn format_unknown_key_error(key: &str, path: Option<&Path>) -> String {
    let file = path.map_or_else(
        || "config/stoke.yaml".to_owned(),
        |p| p.display().to_string(),
    );
    format!(
        "unknown key '{key}' in '{file}'. This file may have been written by a newer version of Stoke; run `stoke upgrade --binary-only` to update Stoke, or remove the key if it is a typo."
    )
}

/// Top-level Stoke CMS configuration (`config/stoke.yaml`).
/// Canonical trailing-slash policy for public URLs, links, canonicals, sitemaps, and redirects.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrailingSlashMode {
    /// Strip trailing slashes on non-root paths (`/support`, `/en`, `/en/support`). Default.
    #[default]
    Never,
    /// Append trailing slashes on non-root page paths (`/support/`, `/en/`, `/en/support/`),
    /// matching directory-index static exports (`support/index.html`) without redirects.
    Always,
}

impl TrailingSlashMode {
    /// Returns `true` when set to the default (`Never`) mode.
    #[must_use]
    pub const fn is_default(&self) -> bool {
        matches!(self, Self::Never)
    }

    /// Lowercase YAML/CLI representation (`"never"` or `"always"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Always => "always",
        }
    }
}

/// Top-level Stoke CMS configuration loaded from `config/stoke.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StokeConfig {
    /// Control Panel branding and mount prefix.
    pub brand: BrandConfig,
    /// Multi-site definitions (at least one site, exactly one default).
    #[serde(default = "default_sites")]
    pub sites: Vec<SiteConfig>,
    /// Canonical trailing-slash policy (`never` or `always`, default `never`).
    #[serde(default, skip_serializing_if = "TrailingSlashMode::is_default")]
    pub trailing_slash: TrailingSlashMode,
    /// Asset disks and cache directories.
    pub storage: StorageConfig,
    /// Media upload constraints and responsive image presets.
    pub media: MediaConfig,
    /// Optional Git versioning integration.
    pub git: GitConfig,
    /// Static / HTML response caching configuration.
    pub cache: CacheConfig,
    /// Control Panel authentication and remember-me lifetime settings.
    pub auth: AuthConfig,
    /// Model Context Protocol (MCP) server configuration.
    pub mcp: McpConfig,
    /// Built-in AI SDK policy, provider routing, budget, and media guardrails (fail-closed by default).
    pub ai: AiConfig,
}

impl Default for StokeConfig {
    fn default() -> Self {
        Self {
            brand: BrandConfig::default(),
            sites: default_sites(),
            trailing_slash: TrailingSlashMode::Never,
            storage: StorageConfig::default(),
            media: MediaConfig::default(),
            git: GitConfig::default(),
            cache: CacheConfig::default(),
            auth: AuthConfig::default(),
            mcp: McpConfig::default(),
            ai: AiConfig::default(),
        }
    }
}

/// Control Panel branding and route prefix settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BrandConfig {
    /// Display name shown in the Control Panel header and emails.
    pub name: String,
    /// Optional inline SVG or path to a custom logo.
    pub logo_svg: Option<String>,
    /// Primary accent color as `#RGB` or `#RRGGBB`.
    pub accent_hex: String,
    /// URL mount prefix for the Control Panel (must start with `/`).
    pub cp_prefix: String,
}

impl Default for BrandConfig {
    fn default() -> Self {
        Self {
            name: "Stoke".to_string(),
            logo_svg: None,
            accent_hex: "#1B1B1F".to_string(),
            cp_prefix: "/cp".to_string(),
        }
    }
}

/// Single site / locale definition within a Stoke installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteConfig {
    /// Unique machine-readable handle (e.g., `"default"`, `"en"`, `"fr"`).
    #[serde(default = "default_site_handle")]
    pub handle: String,
    /// Human-readable site display name.
    #[serde(default = "default_site_name")]
    pub name: String,
    /// BCP 47 locale tag (e.g., `"en"`, `"en-US"`, `"fr"`, `"el"`). Used for `<html lang>` and `hreflang`.
    #[serde(default = "default_site_locale")]
    pub locale: String,
    /// Optional Open Graph locale override (e.g., `"el_GR"`, `"en_US"`).
    ///
    /// When omitted, `seo_head()` falls back to `locale` formatted with underscores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub og_locale: Option<String>,
    /// URL path prefix for this site (must start with `/`).
    #[serde(default = "default_site_url_prefix")]
    pub url_prefix: String,
    /// Canonical base URL for this site.
    #[serde(default = "default_site_url")]
    pub url: String,
    /// Whether this site is the primary/default site.
    ///
    /// Defaults to `false` when deserializing individual YAML list entries so
    /// additional sites in multi-site setups do not accidentally become default.
    #[serde(default)]
    pub default: bool,
    /// Optional handle of another site to fall back to for untranslated entries.
    #[serde(default)]
    pub fallback_site: Option<String>,
}

impl Default for SiteConfig {
    fn default() -> Self {
        Self {
            handle: default_site_handle(),
            name: default_site_name(),
            locale: default_site_locale(),
            og_locale: None,
            url_prefix: default_site_url_prefix(),
            url: default_site_url(),
            default: true,
            fallback_site: None,
        }
    }
}

impl SiteConfig {
    /// Returns the Open Graph locale tag (`og_locale` when configured, falling back to `locale`).
    #[must_use]
    pub fn effective_og_locale(&self) -> &str {
        self.og_locale
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.locale.as_str())
    }
}

/// Asset storage and cache directory settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    /// Default disk handle in [`Self::disks`].
    pub default_disk: String,
    /// Optional explicit private disk handle used for visitor form file uploads (`storage_mode: private`).
    /// Must reference a private disk (`visibility: private` / private Laravel Cloud bucket).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_uploads_disk: Option<String>,
    /// Root path for public uploaded assets.
    pub asset_root: String,
    /// Directory for transformed/resized image cache artifacts.
    pub image_cache_dir: String,
    /// Directory for static HTML page cache artifacts.
    pub html_cache_dir: String,
    /// Named storage disk definitions (preserving declaration order).
    #[serde(default = "default_disks")]
    pub disks: IndexMap<String, DiskSettings>,
}

impl StorageConfig {
    /// Resolves the active local media root path from [`Self::default_disk`], [`Self::disks`],
    /// and [`Self::asset_root`].
    ///
    /// Returns `None` when the active default disk uses a non-local storage driver (such as S3).
    #[must_use]
    pub fn active_local_asset_root(&self) -> Option<&str> {
        let active_disk = self.disks.get(&self.default_disk);
        if active_disk.is_some_and(|disk| disk.driver != "local") {
            return None;
        }
        let default_asset_root = Self::default().asset_root;
        let local_root = active_disk
            .and_then(|d| d.root.as_deref())
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .filter(|&r| self.asset_root == default_asset_root || r != default_asset_root)
            .unwrap_or(self.asset_root.trim());
        (!local_root.is_empty()).then_some(local_root)
    }

    /// Resolves the local filesystem root for a named storage `disk`.
    ///
    /// When `disk` matches [`Self::default_disk`], delegates to [`Self::active_local_asset_root`]
    /// so overriding `storage.asset_root` without redefining `storage.disks` stays consistent
    /// across `stoke serve`, `LinkChecker`, `ProjectValidator`, `ContentGraph::asset_info`, and
    /// `Augmenter::resolve_asset`. Returns `None` for unknown or non-local disks.
    #[must_use]
    pub fn local_disk_root(&self, disk: &str) -> Option<&str> {
        if disk == self.default_disk {
            return self.active_local_asset_root();
        }
        let settings = self.disks.get(disk)?;
        if settings.driver != "local" {
            return None;
        }
        settings
            .root
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
    }

    /// Resolves the normalized public URL prefix (for example `"/assets"` or `"/media"`) served
    /// for the active default disk when it is a `driver: local` + `visibility: public` disk.
    ///
    /// Returns `None` when the active default disk is remote (e.g. `driver: s3`) or non-public
    /// (`visibility != "public"`).
    #[must_use]
    pub fn active_local_public_url_prefix(&self) -> Option<String> {
        let active_disk = self.disks.get(&self.default_disk);
        if active_disk.is_some_and(|disk| disk.driver != "local" || disk.visibility != "public") {
            return None;
        }
        if let Some(url) = active_disk.and_then(|disk| disk.url.as_deref()) {
            let trimmed = url.trim();
            if trimmed.starts_with('/') && !trimmed.starts_with("//") {
                let norm = crate::store::normalize_uri(trimmed);
                if norm != "/" {
                    return Some(norm);
                }
            }
        }
        Some("/assets".to_owned())
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            default_disk: "public".to_string(),
            private_uploads_disk: None,
            asset_root: "storage/app/public/assets".to_string(),
            image_cache_dir: "storage/cache/images".to_string(),
            html_cache_dir: "storage/cache/html".to_string(),
            disks: default_disks(),
        }
    }
}

/// Settings for an individual asset storage disk (`local`, `s3`, or `laravel_cloud`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiskSettings {
    /// Storage driver name (e.g., `"local"`, `"s3"`).
    pub driver: String,
    /// Local filesystem root directory (for `local` driver).
    pub root: Option<String>,
    /// Public base URL or path prefix for served assets.
    pub url: Option<String>,
    /// S3 bucket name (for `s3` driver).
    pub bucket: Option<String>,
    /// S3 region (for `s3` driver).
    pub region: Option<String>,
    /// Optional path prefix within the S3 bucket (`S3Disk::prefix` / `AWS_PREFIX`).
    pub prefix: Option<String>,
    /// Custom S3-compatible endpoint URL (e.g., R2, MinIO).
    pub endpoint: Option<String>,
    /// Whether S3 requests put the bucket in the path (`AWS_USE_PATH_STYLE_ENDPOINT`).
    pub path_style: bool,
    /// Optional S3 connection timeout in milliseconds (`S3Disk::connect_timeout`).
    pub connect_timeout_ms: Option<u64>,
    /// Optional S3 per-attempt request timeout in milliseconds (`S3Disk::timeout`).
    pub timeout_ms: Option<u64>,
    /// Optional S3 server-side encryption mode (e.g. `"AES256"` or `"aws:kms"`, `S3Disk::server_side_encryption`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_side_encryption: Option<String>,
    /// Optional AWS KMS key ID, ARN, or alias (`S3Disk::kms_key_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kms_key_id: Option<String>,
    /// Whether to enable S3 Bucket Keys for KMS encryption (`S3Disk::bucket_key_enabled`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub bucket_key_enabled: bool,
    /// Optional S3 object storage class (e.g. `"STANDARD_IA"`, `S3Disk::storage_class`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<String>,
    /// Default object visibility (`"public"` or `"private"`).
    pub visibility: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Default for DiskSettings {
    fn default() -> Self {
        Self {
            driver: "local".to_string(),
            root: None,
            url: None,
            bucket: None,
            region: None,
            prefix: None,
            endpoint: None,
            path_style: false,
            connect_timeout_ms: None,
            timeout_ms: None,
            server_side_encryption: None,
            kms_key_id: None,
            bucket_key_enabled: false,
            storage_class: None,
            visibility: "public".to_string(),
        }
    }
}

/// Image resize fit mode for [`MediaPreset`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaFit {
    /// Scale and crop to fill target dimensions.
    #[default]
    Cover,
    /// Scale to fit within target dimensions without cropping.
    Contain,
    /// Crop directly to target dimensions.
    Crop,
    /// Scale down only if larger than target dimensions.
    Inside,
}

/// Named responsive image transform preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MediaPreset {
    /// Target width in pixels.
    pub width: Option<u32>,
    /// Target height in pixels.
    pub height: Option<u32>,
    /// Resize fit behavior.
    pub fit: MediaFit,
    /// Output encoder quality (`1..=100`).
    pub quality: u8,
    /// Optional target output format (e.g., `"webp"`, `"avif"`, `"jpeg"`, `"png"`).
    pub format: Option<String>,
}

impl Default for MediaPreset {
    fn default() -> Self {
        Self {
            width: None,
            height: None,
            fit: MediaFit::Cover,
            quality: 82,
            format: None,
        }
    }
}

/// Default maximum AVIF output pixel area (`1920 * 1080 = 2,073,600` pixels).
pub const DEFAULT_MAX_AVIF_PIXELS: u64 = 2_073_600;

/// Hard upper bound on configurable `media.max_avif_pixels` (16 MP) to guard memory/CPU budgets.
pub const HARD_MAX_AVIF_PIXELS: u64 = 16_777_216;

const fn default_max_avif_pixels() -> u64 {
    DEFAULT_MAX_AVIF_PIXELS
}

/// Media upload limits, MIME allowlist, and image presets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MediaConfig {
    /// Named responsive image presets (defaults: `thumb`, `card`, `hero`, `og`).
    #[serde(default = "default_media_presets")]
    pub presets: IndexMap<String, MediaPreset>,
    /// Maximum allowed image width in pixels.
    pub max_width: u32,
    /// Maximum allowed image height in pixels.
    pub max_height: u32,
    /// Maximum allowed AVIF output pixel area (`width * height`, default `2_073_600` / 1920×1080).
    #[serde(default = "default_max_avif_pixels")]
    pub max_avif_pixels: u64,
    /// Maximum allowed upload payload size in bytes.
    pub max_upload_bytes: u64,
    /// Allowed MIME types for asset uploads.
    #[serde(default = "default_allowed_mime_types")]
    pub allowed_mime_types: Vec<String>,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            presets: default_media_presets(),
            max_width: 4096,
            max_height: 4096,
            max_avif_pixels: DEFAULT_MAX_AVIF_PIXELS,
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            allowed_mime_types: default_allowed_mime_types(),
        }
    }
}

/// Remote push mode for automated and Control Panel Git pushes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitPushMode {
    /// Push directly to `git.branch`.
    #[default]
    Direct,
    /// Push commits to `git.pr_branch` and open or update a GitHub Pull Request against `git.branch`.
    PullRequest,
}

impl GitPushMode {
    /// Canonical lowercase configuration string for this push mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::PullRequest => "pull_request",
        }
    }
}

/// Transport mechanism used to commit and push flat-file content changes (`T12.5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitTransport {
    /// Prefer local `.git` CLI when the workspace is a Git repository, falling back to the
    /// pure-HTTPS GitHub Git Data API when `.git` is absent and `git.repository` is configured.
    #[default]
    Auto,
    /// Use the local `.git` repository (`gix` reads + hardened `git` CLI writes).
    LocalCli,
    /// Commit and push directly over HTTPS via GitHub's Git Data REST API (zero `.git` / `git` CLI).
    GithubApi,
}

impl GitTransport {
    /// Canonical lowercase configuration string for this transport mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::LocalCli => "local_cli",
            Self::GithubApi => "github_api",
        }
    }
}

/// Strategy used when a push is rejected as non-fast-forward because the remote branch advanced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitConflictStrategy {
    /// Never auto-rebase; fail cleanly and surface divergence in the Control Panel.
    FailFast,
    /// Fetch and attempt a clean rebase onto remote; immediately `rebase --abort` and fail on conflict.
    #[default]
    RebaseOrFail,
    /// Fetch and attempt a clean rebase; on conflict `rebase --abort`, push to a conflict branch, and open a PR.
    RebaseThenPr,
}

impl GitConflictStrategy {
    /// Canonical lowercase configuration string for this conflict strategy.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FailFast => "fail_fast",
            Self::RebaseOrFail => "rebase_or_fail",
            Self::RebaseThenPr => "rebase_then_pr",
        }
    }
}

/// Authentication mechanism used for non-interactive remote Git operations.
///
/// Secret credentials (private keys, tokens) are NEVER stored in `config/stoke.yaml`; they are
/// loaded lazily at execution time from `.env` (`STOKE_GIT_*` secret variables).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitAuthMethod {
    /// No remote credentials configured (local commits only).
    #[default]
    None,
    /// GitHub App installation authentication (RS256 JWT -> short-lived 1h `ghs_` token).
    GithubApp,
    /// Fine-grained GitHub PAT (`github_pat_...`) or generic HTTPS Git token.
    Pat,
    /// Per-repository SSH Deploy Key with pinned `known_hosts` verification.
    SshDeployKey,
}

impl GitAuthMethod {
    /// Canonical lowercase configuration string for this authentication method.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::GithubApp => "github_app",
            Self::Pat => "pat",
            Self::SshDeployKey => "ssh_deploy_key",
        }
    }
}

/// Background queue and Statamic-style debounced batching configuration for Git automation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GitQueueConfig {
    /// Dispatch Git commit/push work to the durable `git` queue instead of blocking HTTP saves.
    pub enabled: bool,
    /// Debounce delay in seconds (`0..=3600`) coalescing burst edits into a single commit.
    pub dispatch_delay_seconds: u64,
    /// Optional single-process debounced fallback inside `stoke serve` when `QUEUE_CONNECTION=sync`.
    pub in_process_fallback: bool,
}

impl Default for GitQueueConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            dispatch_delay_seconds: DEFAULT_GIT_DISPATCH_DELAY_SECONDS,
            in_process_fallback: false,
        }
    }
}

/// Non-secret remote Git / GitHub authentication metadata (`config/stoke.yaml`).
///
/// Actual secrets live exclusively in `.env` (`STOKE_GIT_GITHUB_APP_PRIVATE_KEY*`,
/// `STOKE_GIT_TOKEN`, `STOKE_GIT_SSH_PRIVATE_KEY*`) and are never serialized to YAML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GitAuthConfig {
    /// Selected authentication method (`none` | `github_app` | `pat` | `ssh_deploy_key`).
    pub method: GitAuthMethod,
    /// GitHub App numeric ID (or `STOKE_GIT_GITHUB_APP_ID`).
    #[serde(default, deserialize_with = "deserialize_optional_id_string")]
    pub github_app_id: Option<String>,
    /// GitHub App installation numeric ID (or `STOKE_GIT_GITHUB_INSTALLATION_ID`).
    #[serde(default, deserialize_with = "deserialize_optional_id_string")]
    pub github_installation_id: Option<String>,
    /// Optional GitHub Enterprise Server REST API base URL (defaults to `https://api.github.com`).
    pub github_api_base_url: Option<String>,
    /// HTTPS username paired with `STOKE_GIT_TOKEN` in `pat` mode (default `x-access-token`).
    pub username: String,
    /// Optional `GIT_COMMITTER_NAME` override (auto-resolved for GitHub App bots when unset).
    pub bot_name: Option<String>,
    /// Optional `GIT_COMMITTER_EMAIL` override (auto-resolved for GitHub App bots when unset).
    pub bot_email: Option<String>,
    /// Optional custom `known_hosts` file path for `ssh_deploy_key` (defaults to embedded GitHub keys).
    pub ssh_known_hosts_path: Option<String>,
}

impl Default for GitAuthConfig {
    fn default() -> Self {
        Self {
            method: GitAuthMethod::None,
            github_app_id: None,
            github_installation_id: None,
            github_api_base_url: None,
            username: "x-access-token".to_string(),
            bot_name: None,
            bot_email: None,
            ssh_known_hosts_path: None,
        }
    }
}

/// Optional Git versioning, queued background sync, and GitHub push configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GitConfig {
    /// Whether Git integration is active.
    pub enabled: bool,
    /// Transport backend (`auto` | `local_cli` | `github_api`).
    pub transport: GitTransport,
    /// Optional GitHub repository slug (`owner/repo`) used by `github_api` (or `auto` fallback
    /// when no local `.git` directory exists, e.g. on Laravel Cloud).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Target publication branch for content commits and pushes.
    pub branch: String,
    /// Git remote name used for fetch and push operations (default `"origin"`).
    pub remote: String,
    /// Automatically commit content mutations when enabled.
    pub auto_commit: bool,
    /// Automatically push commits to the configured remote (opt-in, default `false`).
    pub auto_push: bool,
    /// Include the configured local media folder (and `.meta/*.yaml` sidecars) in Git status,
    /// diffs, commits, and auto-commits. Defaults to `true`; has no effect for remote disks
    /// (such as S3) or unsafe/out-of-repo media roots.
    pub track_media: bool,
    /// Commit message template supporting `{collection}`, `{action}`, `{slug}`.
    pub commit_template: String,
    /// Commit message template for debounced batch commits supporting `{count}`, `{summary}`.
    pub batch_commit_template: String,
    /// Background queue and debouncing policy.
    pub queue: GitQueueConfig,
    /// Publishing mode (`direct` vs `pull_request` for protected branches).
    pub push_mode: GitPushMode,
    /// Head branch used when `push_mode` is `pull_request`.
    pub pr_branch: String,
    /// Branch prefix used for automated conflict-recovery pull requests.
    pub pr_branch_prefix: String,
    /// Open automated pull requests as drafts when `true`.
    pub pr_draft: bool,
    /// Non-fast-forward conflict handling strategy.
    pub conflict_strategy: GitConflictStrategy,
    /// Opt-in `[skip ci]` commit trailer (default `false`; avoid with required PR status checks).
    pub commit_ci_skip: bool,
    /// Non-secret remote authentication metadata (secrets live strictly in `.env`).
    pub auth: GitAuthConfig,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            transport: GitTransport::Auto,
            repository: None,
            branch: "main".to_string(),
            remote: "origin".to_string(),
            auto_commit: false,
            auto_push: false,
            track_media: true,
            commit_template: "content({collection}): {action} {slug}".to_string(),
            batch_commit_template: "content: update {count} files ({summary})".to_string(),
            queue: GitQueueConfig::default(),
            push_mode: GitPushMode::Direct,
            pr_branch: "stoke/content".to_string(),
            pr_branch_prefix: "stoke/".to_string(),
            pr_draft: false,
            conflict_strategy: GitConflictStrategy::RebaseOrFail,
            commit_ci_skip: false,
            auth: GitAuthConfig::default(),
        }
    }
}

/// Static HTML / fragment cache settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CacheConfig {
    /// Whether response caching is enabled.
    pub enabled: bool,
    /// Default cache time-to-live in seconds.
    pub ttl_seconds: u64,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            ttl_seconds: 3600,
        }
    }
}

/// Control Panel authentication and remember-me cookie settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthConfig {
    /// Lifetime in days for "Remember this device" cookies (`1..=400`, default `30`).
    pub remember_days: u32,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            remember_days: DEFAULT_AUTH_REMEMBER_DAYS,
        }
    }
}

/// Model Context Protocol (MCP) server settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpConfig {
    /// Whether the MCP server is enabled.
    pub enabled: bool,
    /// HTTP mount path for Streamable HTTP MCP transport (must start with `/`).
    pub http_path: String,
    /// Allowed `Origin` headers for browser/HTTP MCP clients.
    #[serde(default = "default_mcp_allowed_origins")]
    pub allowed_origins: Vec<String>,
    /// When `true`, MCP agents may only create/update drafts and cannot publish live.
    pub draft_only_policy: bool,
    /// When `true`, local `stoke mcp` (`stdio`) grants the opt-in `mcp:submissions` PII scope
    /// without passing `--allow-submissions` (fail-closed `false` by default).
    #[serde(default)]
    pub allow_submissions_stdio: bool,
    /// Maximum MCP requests per minute per client/token.
    pub rate_limit_rpm: u32,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            http_path: "/mcp".to_string(),
            allowed_origins: default_mcp_allowed_origins(),
            draft_only_policy: false,
            allow_submissions_stdio: false,
            rate_limit_rpm: 120,
        }
    }
}

/// Abstract model cost/capability tier mapped onto the active provider's configured tier models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiModelTier {
    /// Lowest-cost, fastest model tier for routine classification, SEO, and alt-text tasks.
    Cheapest,
    /// Default balanced quality/cost model tier.
    #[default]
    Balanced,
    /// Highest-capability reasoning model tier.
    Smartest,
}

impl AiModelTier {
    /// Canonical lowercase configuration string for this model tier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cheapest => "cheapest",
            Self::Balanced => "balanced",
            Self::Smartest => "smartest",
        }
    }
}

/// Embedding generation and semantic search cache settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AiEmbeddingsConfig {
    /// Whether semantic embeddings are enabled (fail-closed `false` by default).
    pub enabled: bool,
    /// Target vector dimensionality (default `1536`).
    pub dimensions: u32,
    /// Cache TTL in days for individual embedding caching (`0` disables caching, default `30`).
    pub cache_ttl_days: u32,
    /// Automatically queue embedding reindexing when entries are saved (default `false`).
    pub auto_index_on_save: bool,
}

impl Default for AiEmbeddingsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dimensions: DEFAULT_AI_EMBEDDING_DIMENSIONS,
            cache_ttl_days: DEFAULT_AI_EMBEDDING_CACHE_TTL_DAYS,
            auto_index_on_save: false,
        }
    }
}

/// Multimodal AI media capability switches and attachment size caps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AiMediaConfig {
    /// Allow multimodal alt-text / caption inspection when AI is enabled (default `true`).
    pub alt_text_enabled: bool,
    /// Allow AI image generation (fail-closed `false` by default).
    pub image_generation_enabled: bool,
    /// Allow AI article audio narration synthesis (fail-closed `false` by default).
    pub audio_narration_enabled: bool,
    /// Allow AI audio transcription (fail-closed `false` by default).
    pub transcription_enabled: bool,
    /// Maximum asset size in bytes read into memory for multimodal AI attachments (default `10 MiB`).
    pub max_attachment_bytes: u64,
}

impl Default for AiMediaConfig {
    fn default() -> Self {
        Self {
            alt_text_enabled: true,
            image_generation_enabled: false,
            audio_narration_enabled: false,
            transcription_enabled: false,
            max_attachment_bytes: DEFAULT_AI_MAX_ATTACHMENT_BYTES,
        }
    }
}

/// Built-in AI SDK policy, provider selection, budget, rate-limit, and capability settings.
///
/// Defaults to fail-closed (`enabled: false`, `draft_only_policy: true`) so zero-key Stoke sites
/// boot and run without any AI credentials or runtime surprises. Never stores API keys — provider
/// credentials are loaded solely from environment variables by `laravel::config::ai::Ai::from_env`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AiConfig {
    /// Master switch enabling in-app AI capabilities (fail-closed `false` by default).
    pub enabled: bool,
    /// Optional primary provider override (e.g., `"anthropic"`, `"openai"`, `"gemini"`, `"laravel-cloud"`, `"ollama"`).
    pub provider: Option<String>,
    /// Ordered failover providers tried automatically when the primary provider fails over.
    pub fallback_providers: Vec<String>,
    /// Default model tier (`cheapest` | `balanced` | `smartest`).
    pub model_tier: AiModelTier,
    /// When `true` (default), AI content writes are held as drafts / editorial reviews and cannot publish live.
    pub draft_only_policy: bool,
    /// Maximum agent loop steps per invocation (`1..=25`, default `8`).
    pub max_steps: usize,
    /// Maximum output tokens per model request (default `4096`).
    pub max_tokens_per_request: u32,
    /// Optional daily workspace token spend ceiling across all AI operations (`None` = unlimited).
    pub daily_token_budget: Option<u64>,
    /// Maximum AI requests per minute per authenticated user (default `30`).
    pub rate_limit_rpm: u32,
    /// Embeddings & semantic search settings.
    pub embeddings: AiEmbeddingsConfig,
    /// Multimodal media capability toggles & attachment limits.
    pub media: AiMediaConfig,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: None,
            fallback_providers: Vec::new(),
            model_tier: AiModelTier::Balanced,
            draft_only_policy: true,
            max_steps: DEFAULT_AI_MAX_STEPS,
            max_tokens_per_request: DEFAULT_AI_MAX_TOKENS_PER_REQUEST,
            daily_token_budget: None,
            rate_limit_rpm: DEFAULT_AI_RATE_LIMIT_RPM,
            embeddings: AiEmbeddingsConfig::default(),
            media: AiMediaConfig::default(),
        }
    }
}

impl AiConfig {
    /// Returns [`Self::max_steps`] clamped safely to `1..=MAX_AI_MAX_STEPS`.
    #[must_use]
    pub fn effective_max_steps(&self) -> usize {
        self.max_steps.clamp(1, MAX_AI_MAX_STEPS)
    }
}

impl StokeConfig {
    /// Returns the site marked as `default: true`.
    pub fn default_site(&self) -> Option<&SiteConfig> {
        self.sites.iter().find(|site| site.default)
    }

    /// Looks up a configured site by its unique handle.
    pub fn site(&self, handle: &str) -> Option<&SiteConfig> {
        self.sites.iter().find(|site| site.handle == handle)
    }

    /// Parses configuration from a YAML 1.2 string using the process environment
    /// for `${ENV_VAR}` expansion and `STOKE_*` overrides, then validates it.
    pub fn load_from_str(yaml: &str) -> Result<Self, ConfigError> {
        Self::load_from_str_with_env(yaml, |key| std::env::var(key).ok())
    }

    /// Parses configuration from a YAML 1.2 string using an injected environment
    /// lookup function for `${ENV_VAR}` expansion and `STOKE_*` overrides, then validates it.
    pub fn load_from_str_with_env<F>(yaml: &str, env: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut config = Self::parse_from_str_expanding_env(yaml, &env)?;
        config.apply_env_overrides(env)?;
        config.validate()?;
        Ok(config)
    }

    /// Parses configuration from a YAML 1.2 string under [`config_yaml_options()`],
    /// expands `${ENV_VAR}` / `${ENV_VAR:-default}` placeholders using `env`, skips
    /// `STOKE_*` environment variable overrides, and runs semantic validation.
    pub fn load_from_str_expanding_env_only<F>(yaml: &str, env: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let config = Self::parse_from_str_expanding_env(yaml, &env)?;
        config.validate()?;
        Ok(config)
    }

    fn parse_from_str_expanding_env<F>(yaml: &str, env: &F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        if yaml.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::FileTooLarge {
                size: yaml.len(),
                max_bytes: MAX_CONFIG_BYTES,
            });
        }

        if is_effectively_empty_yaml(yaml) {
            return Ok(Self::default());
        }

        let options = config_yaml_options();
        let mut value: serde_json::Value = serde_saphyr::from_str_with_options(yaml, options)?;

        match &mut value {
            serde_json::Value::Null => Ok(Self::default()),
            serde_json::Value::Object(_) => {
                expand_env_in_value(&mut value, env)?;
                deserialize_stoke_config(value)
            }
            _ => Err(ConfigError::InvalidRootType),
        }
    }

    /// Reads a raw `config/stoke.yaml` file from disk under the [`MAX_CONFIG_BYTES`] cap.
    pub fn read_raw_file(path: impl AsRef<Path>) -> Result<String, ConfigError> {
        read_capped_file(path.as_ref(), MAX_CONFIG_BYTES)
    }

    /// Parses configuration from a YAML 1.2 string under [`config_yaml_options()`] directly into
    /// [`StokeConfig`] without expanding `${ENV_VAR}` placeholders, without applying
    /// `STOKE_*` environment overrides, and without running semantic validation on
    /// unexpanded placeholders.
    pub fn load_from_str_raw(raw: &str) -> Result<Self, ConfigError> {
        if raw.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::FileTooLarge {
                size: raw.len(),
                max_bytes: MAX_CONFIG_BYTES,
            });
        }
        if is_effectively_empty_yaml(raw) {
            return Ok(Self::default());
        }

        let options = config_yaml_options();
        let value: serde_json::Value = serde_saphyr::from_str_with_options(raw, options)?;
        match value {
            serde_json::Value::Null => Ok(Self::default()),
            serde_json::Value::Object(_) => deserialize_stoke_config(value),
            _ => Err(ConfigError::InvalidRootType),
        }
    }

    /// Loads configuration from `path` under [`config_yaml_options()`] directly into
    /// [`StokeConfig`] without expanding `${ENV_VAR}` placeholders, without applying
    /// `STOKE_*` environment overrides, and without running semantic validation on
    /// unexpanded placeholders.
    ///
    /// Preserves `${APP_URL:-http://127.0.0.1:8000}`, `${S3_BUCKET}`, and `$${LITERAL}`
    /// verbatim for safe read-modify-write config updates.
    pub fn load_from_file_raw(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let raw = Self::read_raw_file(path)?;
        Self::load_from_str_raw(&raw).map_err(|err| err.with_path(path))
    }

    /// Loads configuration from `path` using the process environment.
    pub fn load_from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::load_from_file_with_env(path, |key| std::env::var(key).ok())
    }

    /// Loads configuration from `path` using an injected environment lookup function.
    pub fn load_from_file_with_env<F>(path: impl AsRef<Path>, env: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let path = path.as_ref();
        let raw = read_capped_file(path, MAX_CONFIG_BYTES)?;
        Self::load_from_str_with_env(&raw, env).map_err(|err| err.with_path(path))
    }

    /// Loads configuration from `path`, or returns validated zero-config defaults
    /// (with `STOKE_*` environment overrides applied) if `path` does not exist.
    pub fn load_from_file_or_default(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::load_from_file_or_default_with_env(path, |key| std::env::var(key).ok())
    }

    /// Loads configuration from `path` using an injected environment lookup function,
    /// falling back to zero-config defaults (still applying `STOKE_*` overrides)
    /// when `path` does not exist.
    pub fn load_from_file_or_default_with_env<F>(
        path: impl AsRef<Path>,
        env: F,
    ) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let path = path.as_ref();
        match read_capped_file(path, MAX_CONFIG_BYTES) {
            Ok(raw) => Self::load_from_str_with_env(&raw, env).map_err(|err| err.with_path(path)),
            Err(ConfigError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                let mut config = Self::default();
                config.apply_env_overrides(env)?;
                config.validate()?;
                Ok(config)
            }
            Err(err) => Err(err),
        }
    }

    /// Applies supported `STOKE_*` environment variable overrides using `env`.
    pub fn apply_env_overrides<F>(&mut self, env: F) -> Result<(), ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(val) = env("STOKE_BRAND_NAME") {
            self.brand.name = val;
        }
        if let Some(val) = env("STOKE_BRAND_ACCENT_HEX") {
            self.brand.accent_hex = val;
        }
        if let Some(val) = env("STOKE_CP_PREFIX") {
            self.brand.cp_prefix = val;
        }

        if let Some(val) = env("STOKE_STORAGE_DISK") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                if !is_valid_disk_name(trimmed) {
                    return Err(ConfigError::InvalidEnvOverride {
                        var: "STOKE_STORAGE_DISK",
                        value: val,
                        expected: "a valid disk handle matching [a-zA-Z0-9_-]{1,64}",
                    });
                }
                if !self.storage.disks.contains_key(trimmed) {
                    if trimmed == "s3"
                        && let Some(bucket) = env("AWS_BUCKET")
                            .map(|v| v.trim().to_owned())
                            .filter(|v| !v.is_empty())
                    {
                        let region = env("AWS_DEFAULT_REGION")
                            .or_else(|| env("AWS_REGION"))
                            .map(|v| v.trim().to_owned())
                            .filter(|v| !v.is_empty());
                        let endpoint = env("AWS_ENDPOINT")
                            .or_else(|| env("AWS_ENDPOINT_URL"))
                            .map(|v| v.trim().to_owned())
                            .filter(|v| !v.is_empty());
                        let url = env("AWS_URL")
                            .map(|v| v.trim().to_owned())
                            .filter(|v| !v.is_empty());
                        let prefix = env("AWS_PREFIX")
                            .map(|v| v.trim().to_owned())
                            .filter(|v| !v.is_empty());
                        let path_style = env("AWS_USE_PATH_STYLE_ENDPOINT")
                            .as_deref()
                            .is_some_and(|v| {
                                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
                            });
                        self.storage.disks.insert(
                            "s3".to_owned(),
                            DiskSettings {
                                driver: "s3".to_owned(),
                                bucket: Some(bucket),
                                region,
                                endpoint,
                                url,
                                prefix,
                                path_style,
                                visibility: "public".to_owned(),
                                ..DiskSettings::default()
                            },
                        );
                    } else if env("LARAVEL_CLOUD_DISK_CONFIG")
                        .is_some_and(|v| !v.trim().is_empty())
                    {
                        self.storage.disks.insert(
                            trimmed.to_owned(),
                            DiskSettings {
                                driver: "laravel_cloud".to_owned(),
                                visibility: "public".to_owned(),
                                ..DiskSettings::default()
                            },
                        );
                    }
                }
                self.storage.default_disk = trimmed.to_owned();
            }
        }
        if let Some(val) = env("STOKE_FORMS_UPLOAD_DISK") {
            let trimmed = val.trim();
            if trimmed.is_empty() {
                self.storage.private_uploads_disk = None;
            } else {
                if !is_valid_disk_name(trimmed) {
                    return Err(ConfigError::InvalidEnvOverride {
                        var: "STOKE_FORMS_UPLOAD_DISK",
                        value: val,
                        expected: "a valid disk handle matching [a-zA-Z0-9_-]{1,64}",
                    });
                }
                self.storage.private_uploads_disk = Some(trimmed.to_owned());
            }
        }

        if let Some(val) = env("STOKE_GIT_ENABLED") {
            self.git.enabled = parse_env_bool("STOKE_GIT_ENABLED", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_TRANSPORT") {
            self.git.transport = parse_env_git_transport("STOKE_GIT_TRANSPORT", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_REPOSITORY") {
            let trimmed = val.trim();
            self.git.repository = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(val) = env("STOKE_GIT_BRANCH") {
            self.git.branch = val;
        }
        if let Some(val) = env("STOKE_GIT_REMOTE") {
            self.git.remote = val;
        }
        if let Some(val) = env("STOKE_GIT_AUTO_COMMIT") {
            self.git.auto_commit = parse_env_bool("STOKE_GIT_AUTO_COMMIT", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_AUTO_PUSH") {
            self.git.auto_push = parse_env_bool("STOKE_GIT_AUTO_PUSH", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_TRACK_MEDIA") {
            self.git.track_media = parse_env_bool("STOKE_GIT_TRACK_MEDIA", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_QUEUE_ENABLED") {
            self.git.queue.enabled = parse_env_bool("STOKE_GIT_QUEUE_ENABLED", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_DISPATCH_DELAY_SECONDS") {
            self.git.queue.dispatch_delay_seconds =
                parse_env_u64("STOKE_GIT_DISPATCH_DELAY_SECONDS", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_IN_PROCESS_FALLBACK") {
            self.git.queue.in_process_fallback =
                parse_env_bool("STOKE_GIT_IN_PROCESS_FALLBACK", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_PUSH_MODE") {
            self.git.push_mode = parse_env_git_push_mode("STOKE_GIT_PUSH_MODE", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_PR_BRANCH") {
            self.git.pr_branch = val;
        }
        if let Some(val) = env("STOKE_GIT_PR_BRANCH_PREFIX") {
            self.git.pr_branch_prefix = val;
        }
        if let Some(val) = env("STOKE_GIT_PR_DRAFT") {
            self.git.pr_draft = parse_env_bool("STOKE_GIT_PR_DRAFT", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_CONFLICT_STRATEGY") {
            self.git.conflict_strategy =
                parse_env_git_conflict_strategy("STOKE_GIT_CONFLICT_STRATEGY", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_COMMIT_CI_SKIP") {
            self.git.commit_ci_skip = parse_env_bool("STOKE_GIT_COMMIT_CI_SKIP", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_AUTH_METHOD") {
            self.git.auth.method = parse_env_git_auth_method("STOKE_GIT_AUTH_METHOD", &val)?;
        }
        if let Some(val) = env("STOKE_GIT_GITHUB_APP_ID") {
            let trimmed = val.trim();
            self.git.auth.github_app_id = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(val) = env("STOKE_GIT_GITHUB_INSTALLATION_ID") {
            let trimmed = val.trim();
            self.git.auth.github_installation_id =
                (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(val) = env("STOKE_GIT_GITHUB_API_BASE_URL") {
            let trimmed = val.trim();
            self.git.auth.github_api_base_url =
                (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(val) = env("STOKE_GIT_USERNAME") {
            self.git.auth.username = val;
        }
        if let Some(val) = env("STOKE_GIT_BOT_NAME") {
            let trimmed = val.trim();
            self.git.auth.bot_name = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(val) = env("STOKE_GIT_BOT_EMAIL") {
            let trimmed = val.trim();
            self.git.auth.bot_email = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(val) = env("STOKE_GIT_SSH_KNOWN_HOSTS_PATH") {
            let trimmed = val.trim();
            self.git.auth.ssh_known_hosts_path =
                (!trimmed.is_empty()).then(|| trimmed.to_string());
        }

        if let Some(val) = env("STOKE_CACHE_ENABLED") {
            self.cache.enabled = parse_env_bool("STOKE_CACHE_ENABLED", &val)?;
        }
        if let Some(val) = env("STOKE_CACHE_TTL_SECONDS") {
            self.cache.ttl_seconds = parse_env_u64("STOKE_CACHE_TTL_SECONDS", &val)?;
        }

        if let Some(val) = env("STOKE_AUTH_REMEMBER_DAYS") {
            self.auth.remember_days = parse_env_u32("STOKE_AUTH_REMEMBER_DAYS", &val)?;
        }

        if let Some(val) = env("STOKE_MCP_ENABLED") {
            self.mcp.enabled = parse_env_bool("STOKE_MCP_ENABLED", &val)?;
        }
        if let Some(val) = env("STOKE_MCP_HTTP_PATH") {
            self.mcp.http_path = val;
        }
        if let Some(val) = env("STOKE_MCP_DRAFT_ONLY") {
            self.mcp.draft_only_policy = parse_env_bool("STOKE_MCP_DRAFT_ONLY", &val)?;
        }
        if let Some(val) = env("STOKE_MCP_ALLOW_SUBMISSIONS_STDIO") {
            self.mcp.allow_submissions_stdio =
                parse_env_bool("STOKE_MCP_ALLOW_SUBMISSIONS_STDIO", &val)?;
        }
        if let Some(val) = env("STOKE_MCP_RATE_LIMIT_RPM") {
            self.mcp.rate_limit_rpm = parse_env_u32("STOKE_MCP_RATE_LIMIT_RPM", &val)?;
        }
        if let Some(val) = env("STOKE_MCP_ALLOWED_ORIGINS") {
            self.mcp.allowed_origins = val
                .split(',')
                .map(str::trim)
                .filter(|origin| !origin.is_empty())
                .map(str::to_string)
                .collect();
        }

        if let Some(val) = env("STOKE_AI_ENABLED") {
            self.ai.enabled = parse_env_bool("STOKE_AI_ENABLED", &val)?;
        }
        if let Some(val) = env("STOKE_AI_PROVIDER") {
            let trimmed = val.trim();
            self.ai.provider = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(val) = env("STOKE_AI_FALLBACK_PROVIDERS") {
            self.ai.fallback_providers = val
                .split(',')
                .map(str::trim)
                .filter(|provider| !provider.is_empty())
                .map(str::to_string)
                .collect();
        }
        if let Some(val) = env("STOKE_AI_MODEL_TIER") {
            self.ai.model_tier = parse_env_ai_model_tier("STOKE_AI_MODEL_TIER", &val)?;
        }
        if let Some(val) = env("STOKE_AI_DRAFT_ONLY") {
            self.ai.draft_only_policy = parse_env_bool("STOKE_AI_DRAFT_ONLY", &val)?;
        } else if let Some(val) = env("STOKE_AI_DRAFT_ONLY_POLICY") {
            self.ai.draft_only_policy = parse_env_bool("STOKE_AI_DRAFT_ONLY_POLICY", &val)?;
        }
        if let Some(val) = env("STOKE_AI_MAX_STEPS") {
            self.ai.max_steps = parse_env_usize("STOKE_AI_MAX_STEPS", &val)?;
        }
        if let Some(val) = env("STOKE_AI_MAX_TOKENS_PER_REQUEST") {
            self.ai.max_tokens_per_request =
                parse_env_u32("STOKE_AI_MAX_TOKENS_PER_REQUEST", &val)?;
        }
        if let Some(val) = env("STOKE_AI_DAILY_TOKEN_BUDGET") {
            let trimmed = val.trim();
            self.ai.daily_token_budget = if trimmed.is_empty() {
                None
            } else {
                Some(parse_env_u64("STOKE_AI_DAILY_TOKEN_BUDGET", trimmed)?)
            };
        }
        if let Some(val) = env("STOKE_AI_RATE_LIMIT_RPM") {
            self.ai.rate_limit_rpm = parse_env_u32("STOKE_AI_RATE_LIMIT_RPM", &val)?;
        }
        if let Some(val) = env("STOKE_AI_EMBEDDINGS_ENABLED") {
            self.ai.embeddings.enabled = parse_env_bool("STOKE_AI_EMBEDDINGS_ENABLED", &val)?;
        }
        if let Some(val) = env("STOKE_AI_EMBEDDINGS_DIMENSIONS") {
            self.ai.embeddings.dimensions = parse_env_u32("STOKE_AI_EMBEDDINGS_DIMENSIONS", &val)?;
        }
        if let Some(val) = env("STOKE_AI_EMBEDDINGS_CACHE_TTL_DAYS") {
            self.ai.embeddings.cache_ttl_days =
                parse_env_u32("STOKE_AI_EMBEDDINGS_CACHE_TTL_DAYS", &val)?;
        }
        if let Some(val) = env("STOKE_AI_EMBEDDINGS_AUTO_INDEX_ON_SAVE") {
            self.ai.embeddings.auto_index_on_save =
                parse_env_bool("STOKE_AI_EMBEDDINGS_AUTO_INDEX_ON_SAVE", &val)?;
        }
        if let Some(val) = env("STOKE_AI_ALT_TEXT_ENABLED") {
            self.ai.media.alt_text_enabled = parse_env_bool("STOKE_AI_ALT_TEXT_ENABLED", &val)?;
        }
        if let Some(val) = env("STOKE_AI_IMAGE_GENERATION_ENABLED") {
            self.ai.media.image_generation_enabled =
                parse_env_bool("STOKE_AI_IMAGE_GENERATION_ENABLED", &val)?;
        }
        if let Some(val) = env("STOKE_AI_AUDIO_NARRATION_ENABLED") {
            self.ai.media.audio_narration_enabled =
                parse_env_bool("STOKE_AI_AUDIO_NARRATION_ENABLED", &val)?;
        }
        if let Some(val) = env("STOKE_AI_TRANSCRIPTION_ENABLED") {
            self.ai.media.transcription_enabled =
                parse_env_bool("STOKE_AI_TRANSCRIPTION_ENABLED", &val)?;
        }
        if let Some(val) = env("STOKE_AI_MAX_ATTACHMENT_BYTES") {
            self.ai.media.max_attachment_bytes =
                parse_env_u64("STOKE_AI_MAX_ATTACHMENT_BYTES", &val)?;
        }

        Ok(())
    }

    /// Performs semantic validation across all configuration sections, returning the first error.
    pub fn validate(&self) -> Result<(), ConfigError> {
        match self.validate_all().into_iter().next() {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Performs semantic validation across all configuration sections without short-circuiting
    /// across independent fields (used by Laravel Precognition `Precognition-Validate-Only`).
    #[must_use]
    pub fn validate_all(&self) -> Vec<ConfigError> {
        let mut errors = Vec::new();

        if self.brand.name.trim().is_empty() {
            errors.push(ConfigError::InvalidField {
                field: "brand.name",
                message: "must not be empty".to_string(),
            });
        }

        if !is_valid_hex_color(&self.brand.accent_hex) {
            errors.push(ConfigError::InvalidHexColor {
                field: "brand.accent_hex",
                value: self.brand.accent_hex.clone(),
            });
        }

        if !is_valid_url_path_prefix(&self.brand.cp_prefix, false) {
            errors.push(ConfigError::InvalidPathPrefix {
                field: "brand.cp_prefix",
                value: self.brand.cp_prefix.clone(),
            });
        }

        if !is_valid_url_path_prefix(&self.mcp.http_path, false) {
            errors.push(ConfigError::InvalidPathPrefix {
                field: "mcp.http_path",
                value: self.mcp.http_path.clone(),
            });
        }

        if self.brand.cp_prefix == self.mcp.http_path {
            errors.push(ConfigError::InvalidField {
                field: "mcp.http_path",
                message: format!(
                    "must not collide with brand.cp_prefix ('{}')",
                    self.brand.cp_prefix
                ),
            });
        }

        if self.sites.is_empty() {
            errors.push(ConfigError::NoSitesConfigured);
        } else {
            let mut seen_handles = HashMap::with_capacity(self.sites.len());
            let mut default_count = 0usize;

            for site in &self.sites {
                if !is_valid_site_handle(&site.handle) {
                    errors.push(ConfigError::InvalidField {
                        field: "sites[].handle",
                        message: format!(
                            "site handle '{}' must be non-empty and match [a-zA-Z0-9_-]+",
                            site.handle
                        ),
                    });
                }
                if seen_handles.insert(site.handle.as_str(), site).is_some() {
                    errors.push(ConfigError::DuplicateSiteHandle {
                        handle: site.handle.clone(),
                    });
                }
                if site.name.trim().is_empty() {
                    errors.push(ConfigError::InvalidField {
                        field: "sites[].name",
                        message: format!("site '{}' name must not be empty", site.handle),
                    });
                }
                if site.locale.trim().is_empty() {
                    errors.push(ConfigError::InvalidField {
                        field: "sites[].locale",
                        message: format!("site '{}' locale must not be empty", site.handle),
                    });
                }
                if let Some(ref og_locale) = site.og_locale {
                    let trimmed = og_locale.trim();
                    let valid = !trimmed.is_empty()
                        && trimmed.len() <= 32
                        && trimmed
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                        && trimmed.chars().any(|c| c.is_ascii_alphabetic());
                    if !valid {
                        errors.push(ConfigError::InvalidField {
                            field: "sites[].og_locale",
                            message: format!(
                                "site '{}' og_locale '{}' must be a valid locale tag such as 'en_US' or 'el_GR'",
                                site.handle, og_locale
                            ),
                        });
                    }
                }
                if site.url.trim().is_empty() {
                    errors.push(ConfigError::InvalidField {
                        field: "sites[].url",
                        message: format!("site '{}' url must not be empty", site.handle),
                    });
                }
                if !is_valid_url_path_prefix(&site.url_prefix, true) {
                    errors.push(ConfigError::InvalidPathPrefix {
                        field: "sites[].url_prefix",
                        value: site.url_prefix.clone(),
                    });
                }
                if site.default {
                    default_count += 1;
                }
            }

            if default_count != 1 {
                errors.push(ConfigError::InvalidDefaultSiteCount {
                    count: default_count,
                });
            }

            let mut seen_routes = HashSet::with_capacity(self.sites.len());
            for site in &self.sites {
                let normalized_url = normalize_site_url(&site.url);
                if !seen_routes.insert((normalized_url.clone(), site.url_prefix.as_str())) {
                    errors.push(ConfigError::InvalidField {
                        field: "sites[]",
                        message: format!(
                            "duplicate site route ('{normalized_url}', '{}') for site '{}'",
                            site.url_prefix, site.handle
                        ),
                    });
                }
            }

            for site in &self.sites {
                if let Some(fallback) = &site.fallback_site {
                    if fallback == &site.handle || !seen_handles.contains_key(fallback.as_str()) {
                        errors.push(ConfigError::InvalidFallbackSite {
                            site: site.handle.clone(),
                            fallback: fallback.clone(),
                        });
                        continue;
                    }

                    // Walk fallback chain to detect multi-node cycles (e.g., a -> b -> c -> a).
                    let mut visited = HashSet::new();
                    visited.insert(site.handle.as_str());
                    let mut current = fallback.as_str();
                    while let Some(next_site) = seen_handles.get(current) {
                        if !visited.insert(current) {
                            errors.push(ConfigError::InvalidFallbackSite {
                                site: site.handle.clone(),
                                fallback: fallback.clone(),
                            });
                            break;
                        }
                        match next_site.fallback_site.as_deref() {
                            Some(next) => current = next,
                            None => break,
                        }
                    }
                }
            }
        }

        if self.storage.default_disk.trim().is_empty() {
            errors.push(ConfigError::InvalidField {
                field: "storage.default_disk",
                message: "must not be empty".to_string(),
            });
        } else if !self.storage.disks.contains_key(&self.storage.default_disk) {
            errors.push(ConfigError::InvalidField {
                field: "storage.default_disk",
                message: format!(
                    "disk '{}' is not defined in storage.disks",
                    self.storage.default_disk
                ),
            });
        }
        if let Some(ref private_disk_name) = self.storage.private_uploads_disk {
            if !is_valid_disk_name(private_disk_name) {
                errors.push(ConfigError::InvalidField {
                    field: "storage.private_uploads_disk",
                    message: format!(
                        "private uploads disk '{private_disk_name}' must match [a-zA-Z0-9_-]{{1,64}}"
                    ),
                });
            } else if let Some(disk) = self.storage.disks.get(private_disk_name)
                && !disk.visibility.eq_ignore_ascii_case("private")
            {
                errors.push(ConfigError::InvalidField {
                    field: "storage.private_uploads_disk",
                    message: format!(
                        "private uploads disk '{private_disk_name}' must have visibility 'private' (got '{}')",
                        disk.visibility
                    ),
                });
            }
        }
        for (disk_name, disk) in &self.storage.disks {
            if disk_name.trim().is_empty() {
                errors.push(ConfigError::InvalidField {
                    field: "storage.disks",
                    message: "disk name must not be empty".to_string(),
                });
            }
            match disk.driver.as_str() {
                "local" => {
                    if disk.root.as_deref().is_none_or(|r| r.trim().is_empty()) {
                        errors.push(ConfigError::InvalidField {
                            field: "storage.disks[].root",
                            message: format!(
                                "local disk '{disk_name}' must specify a non-empty root"
                            ),
                        });
                    }
                }
                "s3" => {
                    if disk.bucket.as_deref().is_none_or(|b| b.trim().is_empty()) {
                        errors.push(ConfigError::InvalidField {
                            field: "storage.disks[].bucket",
                            message: format!(
                                "s3 disk '{disk_name}' must specify a non-empty bucket"
                            ),
                        });
                    }
                    if let Some(prefix) = disk.prefix.as_deref()
                        && (prefix.contains("..")
                            || prefix.contains('\\')
                            || prefix.chars().any(char::is_control))
                    {
                        errors.push(ConfigError::InvalidField {
                            field: "storage.disks[].prefix",
                            message: format!(
                                "s3 disk '{disk_name}' prefix must not contain '..', backslashes, or control characters"
                            ),
                        });
                    }
                    const MAX_S3_TIMEOUT_MS: u64 = 3_600_000;
                    if let Some(ms) = disk.connect_timeout_ms
                        && (ms == 0 || ms > MAX_S3_TIMEOUT_MS)
                    {
                        errors.push(ConfigError::InvalidField {
                            field: "storage.disks[].connect_timeout_ms",
                            message: format!(
                                "s3 disk '{disk_name}' connect_timeout_ms must be between 1 and {MAX_S3_TIMEOUT_MS} ms"
                            ),
                        });
                    }
                    if let Some(ms) = disk.timeout_ms
                        && (ms == 0 || ms > MAX_S3_TIMEOUT_MS)
                    {
                        errors.push(ConfigError::InvalidField {
                            field: "storage.disks[].timeout_ms",
                            message: format!(
                                "s3 disk '{disk_name}' timeout_ms must be between 1 and {MAX_S3_TIMEOUT_MS} ms"
                            ),
                        });
                    }
                    for (field_name, field_val, forbid_whitespace) in [
                        (
                            "storage.disks[].server_side_encryption",
                            disk.server_side_encryption.as_deref(),
                            true,
                        ),
                        (
                            "storage.disks[].kms_key_id",
                            disk.kms_key_id.as_deref(),
                            false,
                        ),
                        (
                            "storage.disks[].storage_class",
                            disk.storage_class.as_deref(),
                            true,
                        ),
                    ] {
                        if let Some(raw) = field_val {
                            let trimmed = raw.trim();
                            if trimmed.is_empty()
                                || raw.chars().any(char::is_control)
                                || (forbid_whitespace && trimmed.chars().any(char::is_whitespace))
                            {
                                errors.push(ConfigError::InvalidField {
                                    field: field_name,
                                    message: format!(
                                        "s3 disk '{disk_name}' {field_name} must be a non-empty value without control characters{}",
                                        if forbid_whitespace {
                                            " or whitespace"
                                        } else {
                                            ""
                                        }
                                    ),
                                });
                            }
                        }
                    }
                    let sse_mode = disk
                        .server_side_encryption
                        .as_deref()
                        .map(str::trim)
                        .filter(|v| !v.is_empty());
                    let is_kms_sse = sse_mode.is_some_and(|mode| mode.starts_with("aws:kms"));
                    if disk
                        .kms_key_id
                        .as_deref()
                        .is_some_and(|v| !v.trim().is_empty())
                        && !is_kms_sse
                    {
                        errors.push(ConfigError::InvalidField {
                            field: "storage.disks[].kms_key_id",
                            message: format!(
                                "s3 disk '{disk_name}' kms_key_id requires server_side_encryption to be a KMS mode (e.g. 'aws:kms')"
                            ),
                        });
                    }
                    if disk.bucket_key_enabled && !is_kms_sse {
                        errors.push(ConfigError::InvalidField {
                            field: "storage.disks[].bucket_key_enabled",
                            message: format!(
                                "s3 disk '{disk_name}' bucket_key_enabled requires server_side_encryption to be a KMS mode (e.g. 'aws:kms')"
                            ),
                        });
                    }
                }
                "laravel_cloud" => {
                    if let Some(prefix) = disk.prefix.as_deref()
                        && (prefix.contains("..")
                            || prefix.contains('\\')
                            || prefix.chars().any(char::is_control))
                    {
                        errors.push(ConfigError::InvalidField {
                            field: "storage.disks[].prefix",
                            message: format!(
                                "laravel_cloud disk '{disk_name}' prefix must not contain '..', backslashes, or control characters"
                            ),
                        });
                    }
                }
                other => {
                    errors.push(ConfigError::InvalidField {
                        field: "storage.disks[].driver",
                        message: format!(
                            "disk '{disk_name}' has unsupported driver '{other}' (expected 'local', 's3', or 'laravel_cloud')"
                        ),
                    });
                }
            }
            if !matches!(disk.visibility.as_str(), "public" | "private") {
                errors.push(ConfigError::InvalidField {
                    field: "storage.disks[].visibility",
                    message: format!(
                        "disk '{disk_name}' has invalid visibility '{}' (expected 'public' or 'private')",
                        disk.visibility
                    ),
                });
            }
        }
        if self.storage.asset_root.trim().is_empty() {
            errors.push(ConfigError::InvalidField {
                field: "storage.asset_root",
                message: "must not be empty".to_string(),
            });
        }
        if self.storage.image_cache_dir.trim().is_empty() {
            errors.push(ConfigError::InvalidField {
                field: "storage.image_cache_dir",
                message: "must not be empty".to_string(),
            });
        }
        if self.storage.html_cache_dir.trim().is_empty() {
            errors.push(ConfigError::InvalidField {
                field: "storage.html_cache_dir",
                message: "must not be empty".to_string(),
            });
        }

        if self.media.max_width == 0 {
            errors.push(ConfigError::InvalidField {
                field: "media.max_width",
                message: "must be greater than 0".to_string(),
            });
        }
        if self.media.max_height == 0 {
            errors.push(ConfigError::InvalidField {
                field: "media.max_height",
                message: "must be greater than 0".to_string(),
            });
        }
        if self.media.max_upload_bytes == 0 {
            errors.push(ConfigError::InvalidField {
                field: "media.max_upload_bytes",
                message: "must be greater than 0".to_string(),
            });
        }

        if self.media.max_avif_pixels == 0 || self.media.max_avif_pixels > HARD_MAX_AVIF_PIXELS {
            errors.push(ConfigError::InvalidField {
                field: "media.max_avif_pixels",
                message: format!(
                    "must be between 1 and {HARD_MAX_AVIF_PIXELS} pixels (default {DEFAULT_MAX_AVIF_PIXELS})"
                ),
            });
        }

        for mime in &self.media.allowed_mime_types {
            if !is_valid_mime_type(mime) {
                errors.push(ConfigError::InvalidField {
                    field: "media.allowed_mime_types",
                    message: format!("invalid MIME type '{mime}' (expected 'type/subtype')"),
                });
            }
        }

        for (name, preset) in &self.media.presets {
            if preset.quality == 0 || preset.quality > 100 {
                errors.push(ConfigError::InvalidField {
                    field: "media.presets[].quality",
                    message: format!("preset '{name}' quality must be between 1 and 100"),
                });
            }
            if let Some(width) = preset.width {
                if width == 0 {
                    errors.push(ConfigError::InvalidField {
                        field: "media.presets[].width",
                        message: format!("preset '{name}' width must be greater than 0"),
                    });
                } else if width > self.media.max_width {
                    errors.push(ConfigError::InvalidField {
                        field: "media.presets[].width",
                        message: format!(
                            "preset '{name}' width ({width}) exceeds media.max_width ({})",
                            self.media.max_width
                        ),
                    });
                }
            }
            if let Some(height) = preset.height {
                if height == 0 {
                    errors.push(ConfigError::InvalidField {
                        field: "media.presets[].height",
                        message: format!("preset '{name}' height must be greater than 0"),
                    });
                } else if height > self.media.max_height {
                    errors.push(ConfigError::InvalidField {
                        field: "media.presets[].height",
                        message: format!(
                            "preset '{name}' height ({height}) exceeds media.max_height ({})",
                            self.media.max_height
                        ),
                    });
                }
            }
            if preset.width.is_none() && preset.height.is_none() {
                errors.push(ConfigError::InvalidField {
                    field: "media.presets[]",
                    message: format!("preset '{name}' must specify width, height, or both"),
                });
            }
            if let Some(format) = &preset.format
                && !matches!(format.as_str(), "webp" | "avif" | "jpeg" | "jpg" | "png")
            {
                errors.push(ConfigError::InvalidField {
                    field: "media.presets[].format",
                    message: format!(
                        "preset '{name}' has unsupported format '{format}' (expected webp, avif, jpeg, jpg, or png)"
                    ),
                });
            }
            if preset.format.as_deref() == Some("avif")
                && let (Some(w), Some(h)) = (preset.width, preset.height)
                && u64::from(w).saturating_mul(u64::from(h)) > self.media.max_avif_pixels
            {
                errors.push(ConfigError::InvalidField {
                    field: "media.presets[]",
                    message: format!(
                        "AVIF preset '{name}' dimensions {w}x{h} ({} pixels) exceed media.max_avif_pixels ({})",
                        u64::from(w).saturating_mul(u64::from(h)),
                        self.media.max_avif_pixels
                    ),
                });
            }
        }

        if let Some(ref repo) = self.git.repository
            && !is_valid_github_repository_slug(repo)
        {
            errors.push(ConfigError::InvalidField {
                field: "git.repository",
                message: format!(
                    "invalid GitHub repository slug '{repo}' (expected 'owner/repo' using [A-Za-z0-9._-], no '..', no leading '-', max 200 chars)"
                ),
            });
        }
        if self.git.transport == GitTransport::GithubApi {
            if self.git.enabled
                && self
                    .git
                    .repository
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty())
            {
                errors.push(ConfigError::InvalidField {
                    field: "git.repository",
                    message: "git.repository ('owner/repo') is required when git.enabled is true and git.transport is 'github_api'".to_string(),
                });
            }
            if self.git.auth.method == GitAuthMethod::SshDeployKey {
                errors.push(ConfigError::InvalidField {
                    field: "git.auth.method",
                    message: "SSH deploy keys cannot be used with `git.transport: github_api`; use `github_app` or `pat`".to_string(),
                });
            }
        }
        if !is_valid_git_branch_name(&self.git.branch) {
            errors.push(ConfigError::InvalidField {
                field: "git.branch",
                message: format!(
                    "invalid git branch '{}' (must satisfy git check-ref-format rules and not start with '-')",
                    self.git.branch
                ),
            });
        }
        if !is_valid_git_remote_name(&self.git.remote) {
            errors.push(ConfigError::InvalidField {
                field: "git.remote",
                message: format!(
                    "invalid git remote '{}' (must match [A-Za-z0-9._-]+ and not start with '-' or '.')",
                    self.git.remote
                ),
            });
        }
        if self.git.commit_template.trim().is_empty() {
            errors.push(ConfigError::InvalidField {
                field: "git.commit_template",
                message: "must not be empty".to_string(),
            });
        }
        if self.git.batch_commit_template.trim().is_empty() {
            errors.push(ConfigError::InvalidField {
                field: "git.batch_commit_template",
                message: "must not be empty".to_string(),
            });
        }
        if self.git.queue.dispatch_delay_seconds > MAX_GIT_DISPATCH_DELAY_SECONDS {
            errors.push(ConfigError::InvalidField {
                field: "git.queue.dispatch_delay_seconds",
                message: format!("must be at most {MAX_GIT_DISPATCH_DELAY_SECONDS} seconds"),
            });
        }
        if !is_valid_git_branch_name(&self.git.pr_branch) {
            errors.push(ConfigError::InvalidField {
                field: "git.pr_branch",
                message: format!(
                    "invalid pull request branch '{}' (must satisfy git check-ref-format rules and not start with '-')",
                    self.git.pr_branch
                ),
            });
        } else if self.git.push_mode == GitPushMode::PullRequest
            && self.git.pr_branch == self.git.branch
        {
            errors.push(ConfigError::InvalidField {
                field: "git.pr_branch",
                message: format!(
                    "must differ from git.branch ('{}') when git.push_mode is 'pull_request'",
                    self.git.branch
                ),
            });
        }
        if !is_valid_git_branch_prefix(&self.git.pr_branch_prefix) {
            errors.push(ConfigError::InvalidField {
                field: "git.pr_branch_prefix",
                message: format!(
                    "invalid pull request branch prefix '{}' (must satisfy git ref-name rules and not start with '-')",
                    self.git.pr_branch_prefix
                ),
            });
        }
        if let Some(ref app_id) = self.git.auth.github_app_id
            && !is_valid_numeric_id(app_id)
        {
            errors.push(ConfigError::InvalidField {
                field: "git.auth.github_app_id",
                message: format!(
                    "invalid GitHub App ID '{app_id}' (expected 1-20 ASCII digits)"
                ),
            });
        }
        if let Some(ref inst_id) = self.git.auth.github_installation_id
            && !is_valid_numeric_id(inst_id)
        {
            errors.push(ConfigError::InvalidField {
                field: "git.auth.github_installation_id",
                message: format!(
                    "invalid GitHub installation ID '{inst_id}' (expected 1-20 ASCII digits)"
                ),
            });
        }
        if let Some(ref api_url) = self.git.auth.github_api_base_url
            && !is_valid_https_api_base_url(api_url)
        {
            errors.push(ConfigError::InvalidField {
                field: "git.auth.github_api_base_url",
                message: "must be an https:// URL with a host and no embedded credentials, query, fragment, or whitespace".to_string(),
            });
        }
        if self.git.auth.username.trim().is_empty()
            || self
                .git
                .auth
                .username
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '@' | ':' | '/'))
        {
            errors.push(ConfigError::InvalidField {
                field: "git.auth.username",
                message: "must be non-empty and contain no whitespace, control characters, '@', ':', or '/'".to_string(),
            });
        }
        if let Some(ref bot_name) = self.git.auth.bot_name
            && (bot_name.trim().is_empty()
                || bot_name
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '<' | '>')))
        {
            errors.push(ConfigError::InvalidField {
                field: "git.auth.bot_name",
                message: "must be non-empty and contain no control characters or angle brackets"
                    .to_string(),
            });
        }
        if let Some(ref bot_email) = self.git.auth.bot_email
            && (bot_email.trim().is_empty()
                || !bot_email.contains('@')
                || bot_email
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>')))
        {
            errors.push(ConfigError::InvalidField {
                field: "git.auth.bot_email",
                message: "must be a valid email address without whitespace, control characters, or angle brackets".to_string(),
            });
        }
        if let Some(ref known_hosts) = self.git.auth.ssh_known_hosts_path {
            let trimmed = known_hosts.trim();
            if trimmed.is_empty()
                || known_hosts.chars().any(|c| c.is_control() || c == '"')
                || trimmed.eq_ignore_ascii_case("none")
                || trimmed == "/dev/null"
            {
                errors.push(ConfigError::InvalidField {
                    field: "git.auth.ssh_known_hosts_path",
                    message: "must be a valid file path without quotes or control characters, and must not be 'none' or '/dev/null'"
                        .to_string(),
                });
            }
        }

        if self.auth.remember_days == 0 || self.auth.remember_days > MAX_AUTH_REMEMBER_DAYS {
            errors.push(ConfigError::InvalidField {
                field: "auth.remember_days",
                message: format!("must be between 1 and {MAX_AUTH_REMEMBER_DAYS}"),
            });
        }

        if self.mcp.rate_limit_rpm == 0 {
            errors.push(ConfigError::InvalidField {
                field: "mcp.rate_limit_rpm",
                message: "must be greater than 0".to_string(),
            });
        }

        if let Some(ref provider) = self.ai.provider
            && !is_valid_ai_provider_name(provider)
        {
            errors.push(ConfigError::InvalidField {
                field: "ai.provider",
                message: format!(
                    "invalid AI provider name '{provider}' (expected non-empty [a-zA-Z0-9_-]+, not '{INTERNAL_AI_FAILOVER_PROVIDER_NAME}')"
                ),
            });
        }

        let mut seen_fallbacks = HashSet::with_capacity(self.ai.fallback_providers.len());
        for fallback in &self.ai.fallback_providers {
            if !is_valid_ai_provider_name(fallback) {
                errors.push(ConfigError::InvalidField {
                    field: "ai.fallback_providers",
                    message: format!(
                        "invalid AI fallback provider name '{fallback}' (expected non-empty [a-zA-Z0-9_-]+, not '{INTERNAL_AI_FAILOVER_PROVIDER_NAME}')"
                    ),
                });
            } else if !seen_fallbacks.insert(fallback.as_str()) {
                errors.push(ConfigError::InvalidField {
                    field: "ai.fallback_providers",
                    message: format!("duplicate AI fallback provider '{fallback}'"),
                });
            }
        }

        if self.ai.max_steps == 0 || self.ai.max_steps > MAX_AI_MAX_STEPS {
            errors.push(ConfigError::InvalidField {
                field: "ai.max_steps",
                message: format!("must be between 1 and {MAX_AI_MAX_STEPS}"),
            });
        }

        if self.ai.max_tokens_per_request == 0 {
            errors.push(ConfigError::InvalidField {
                field: "ai.max_tokens_per_request",
                message: "must be greater than 0".to_string(),
            });
        }

        if self.ai.daily_token_budget == Some(0) {
            errors.push(ConfigError::InvalidField {
                field: "ai.daily_token_budget",
                message: "must be greater than 0 when set (omit or set empty to leave unlimited)"
                    .to_string(),
            });
        }

        if self.ai.rate_limit_rpm == 0 {
            errors.push(ConfigError::InvalidField {
                field: "ai.rate_limit_rpm",
                message: "must be greater than 0".to_string(),
            });
        }

        if self.ai.embeddings.dimensions == 0 {
            errors.push(ConfigError::InvalidField {
                field: "ai.embeddings.dimensions",
                message: "must be greater than 0".to_string(),
            });
        }

        if self.ai.embeddings.cache_ttl_days > MAX_AI_EMBEDDING_CACHE_TTL_DAYS {
            errors.push(ConfigError::InvalidField {
                field: "ai.embeddings.cache_ttl_days",
                message: format!("must be at most {MAX_AI_EMBEDDING_CACHE_TTL_DAYS} days"),
            });
        }

        if self.ai.media.max_attachment_bytes == 0 {
            errors.push(ConfigError::InvalidField {
                field: "ai.media.max_attachment_bytes",
                message: "must be greater than 0".to_string(),
            });
        }

        errors
    }
}

fn default_site_handle() -> String {
    "default".to_string()
}

fn default_site_name() -> String {
    "Default".to_string()
}

fn default_site_locale() -> String {
    "en".to_string()
}

fn default_site_url_prefix() -> String {
    "/".to_string()
}

fn default_site_url() -> String {
    "http://127.0.0.1:8000".to_string()
}

fn default_sites() -> Vec<SiteConfig> {
    vec![SiteConfig::default()]
}

fn is_valid_disk_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn default_disks() -> IndexMap<String, DiskSettings> {
    let mut disks = IndexMap::new();
    disks.insert(
        "public".to_string(),
        DiskSettings {
            driver: "local".to_string(),
            root: Some("storage/app/public/assets".to_string()),
            url: Some("/assets".to_string()),
            ..DiskSettings::default()
        },
    );
    disks
}

fn default_media_presets() -> IndexMap<String, MediaPreset> {
    let mut presets = IndexMap::new();
    presets.insert(
        "thumb".to_string(),
        MediaPreset {
            width: Some(320),
            height: Some(320),
            fit: MediaFit::Cover,
            quality: 80,
            format: Some("webp".to_string()),
        },
    );
    presets.insert(
        "card".to_string(),
        MediaPreset {
            width: Some(800),
            height: Some(600),
            fit: MediaFit::Cover,
            quality: 82,
            format: Some("webp".to_string()),
        },
    );
    presets.insert(
        "hero".to_string(),
        MediaPreset {
            width: Some(1920),
            height: Some(1080),
            fit: MediaFit::Cover,
            quality: 85,
            format: Some("webp".to_string()),
        },
    );
    presets.insert(
        "og".to_string(),
        MediaPreset {
            width: Some(1200),
            height: Some(630),
            fit: MediaFit::Cover,
            quality: 85,
            format: Some("jpeg".to_string()),
        },
    );
    presets
}

fn default_allowed_mime_types() -> Vec<String> {
    vec![
        "image/jpeg".to_string(),
        "image/png".to_string(),
        "image/webp".to_string(),
        "image/avif".to_string(),
        "image/gif".to_string(),
        "application/pdf".to_string(),
    ]
}

fn default_mcp_allowed_origins() -> Vec<String> {
    vec![
        "http://127.0.0.1:8000".to_string(),
        "http://localhost:8000".to_string(),
    ]
}

fn read_capped_file(path: &Path, max_bytes: usize) -> Result<String, ConfigError> {
    let file = File::open(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    if let Ok(meta) = file.metadata()
        && meta.len() > max_bytes as u64
    {
        return Err(ConfigError::FileTooLarge {
            size: usize::try_from(meta.len()).unwrap_or(usize::MAX),
            max_bytes,
        });
    }

    let mut buffer = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buffer)
        .map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;

    if buffer.len() > max_bytes {
        return Err(ConfigError::FileTooLarge {
            size: buffer.len(),
            max_bytes,
        });
    }

    String::from_utf8(buffer).map_err(|err| ConfigError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
    })
}

/// Returns `true` when `yaml` contains only whitespace and `#` comments.
fn is_effectively_empty_yaml(yaml: &str) -> bool {
    yaml.lines().all(|line| {
        let trimmed = line.trim();
        trimmed.is_empty() || trimmed.starts_with('#')
    })
}

fn deserialize_stoke_config(value: serde_json::Value) -> Result<StokeConfig, ConfigError> {
    match serde_json::from_value::<StokeConfig>(value.clone()) {
        Ok(cfg) => Ok(cfg),
        Err(err) => {
            let detail = err.to_string();
            if let Some(key) = extract_unknown_config_key(&value, &detail) {
                Err(ConfigError::UnknownKey {
                    key,
                    path: None,
                    detail,
                })
            } else {
                Err(ConfigError::Deserialize(err))
            }
        }
    }
}

fn extract_unknown_config_key(value: &serde_json::Value, detail: &str) -> Option<String> {
    let bare = parse_serde_unknown_field_name(detail)?;
    find_unknown_config_key(value, Some(bare)).or_else(|| Some(bare.to_owned()))
}

fn parse_serde_unknown_field_name(detail: &str) -> Option<&str> {
    let rest = detail.strip_prefix("unknown field `")?;
    let end = rest.find('`')?;
    Some(&rest[..end])
}

fn collect_unknown_in_object(
    obj: &serde_json::Map<String, serde_json::Value>,
    prefix: &str,
    allowed: &[&str],
    preferred_leaf: Option<&str>,
    fallback: &mut Option<String>,
) -> Option<String> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            let dotted = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            if preferred_leaf.is_none() || preferred_leaf == Some(key.as_str()) {
                return Some(dotted);
            }
            if fallback.is_none() {
                *fallback = Some(dotted);
            }
        }
    }
    None
}

fn find_unknown_config_key(
    value: &serde_json::Value,
    preferred_leaf: Option<&str>,
) -> Option<String> {
    const ROOT_KEYS: &[&str] = &[
        "brand",
        "sites",
        "trailing_slash",
        "storage",
        "media",
        "git",
        "cache",
        "auth",
        "mcp",
        "ai",
    ];
    const BRAND_KEYS: &[&str] = &["name", "logo_svg", "accent_hex", "cp_prefix"];
    const SITE_KEYS: &[&str] = &[
        "handle",
        "name",
        "locale",
        "og_locale",
        "url_prefix",
        "url",
        "default",
        "fallback_site",
    ];
    const STORAGE_KEYS: &[&str] = &[
        "default_disk",
        "private_uploads_disk",
        "asset_root",
        "image_cache_dir",
        "html_cache_dir",
        "disks",
    ];
    const DISK_KEYS: &[&str] = &[
        "driver",
        "root",
        "url",
        "bucket",
        "region",
        "prefix",
        "endpoint",
        "path_style",
        "connect_timeout_ms",
        "timeout_ms",
        "server_side_encryption",
        "kms_key_id",
        "bucket_key_enabled",
        "storage_class",
        "visibility",
    ];
    const MEDIA_KEYS: &[&str] = &[
        "presets",
        "max_width",
        "max_height",
        "max_avif_pixels",
        "max_upload_bytes",
        "allowed_mime_types",
    ];
    const MEDIA_PRESET_KEYS: &[&str] = &["width", "height", "fit", "quality", "format"];
    const GIT_KEYS: &[&str] = &[
        "enabled",
        "transport",
        "repository",
        "branch",
        "remote",
        "auto_commit",
        "auto_push",
        "track_media",
        "commit_template",
        "batch_commit_template",
        "queue",
        "push_mode",
        "pr_branch",
        "pr_branch_prefix",
        "pr_draft",
        "conflict_strategy",
        "commit_ci_skip",
        "auth",
    ];
    const GIT_QUEUE_KEYS: &[&str] = &["enabled", "dispatch_delay_seconds", "in_process_fallback"];
    const GIT_AUTH_KEYS: &[&str] = &[
        "method",
        "github_app_id",
        "github_installation_id",
        "github_api_base_url",
        "username",
        "bot_name",
        "bot_email",
        "ssh_known_hosts_path",
    ];
    const CACHE_KEYS: &[&str] = &["enabled", "ttl_seconds"];
    const AUTH_KEYS: &[&str] = &["remember_days"];
    const MCP_KEYS: &[&str] = &[
        "enabled",
        "http_path",
        "allowed_origins",
        "draft_only_policy",
        "allow_submissions_stdio",
        "rate_limit_rpm",
    ];
    const AI_KEYS: &[&str] = &[
        "enabled",
        "provider",
        "fallback_providers",
        "model_tier",
        "draft_only_policy",
        "max_steps",
        "max_tokens_per_request",
        "daily_token_budget",
        "rate_limit_rpm",
        "embeddings",
        "media",
    ];
    const AI_EMBEDDINGS_KEYS: &[&str] = &[
        "enabled",
        "dimensions",
        "cache_ttl_days",
        "auto_index_on_save",
    ];
    const AI_MEDIA_KEYS: &[&str] = &[
        "alt_text_enabled",
        "image_generation_enabled",
        "audio_narration_enabled",
        "transcription_enabled",
        "max_attachment_bytes",
    ];

    let root = value.as_object()?;
    let mut fallback: Option<String> = None;

    if let Some(k) = collect_unknown_in_object(root, "", ROOT_KEYS, preferred_leaf, &mut fallback) {
        return Some(k);
    }
    if let Some(brand) = root.get("brand").and_then(serde_json::Value::as_object)
        && let Some(k) =
            collect_unknown_in_object(brand, "brand", BRAND_KEYS, preferred_leaf, &mut fallback)
    {
        return Some(k);
    }
    if let Some(sites) = root.get("sites").and_then(serde_json::Value::as_array) {
        for (idx, site) in sites.iter().enumerate() {
            if let Some(obj) = site.as_object()
                && let Some(k) = collect_unknown_in_object(
                    obj,
                    &format!("sites[{idx}]"),
                    SITE_KEYS,
                    preferred_leaf,
                    &mut fallback,
                )
            {
                return Some(k);
            }
        }
    }
    if let Some(storage) = root.get("storage").and_then(serde_json::Value::as_object) {
        if let Some(k) = collect_unknown_in_object(
            storage,
            "storage",
            STORAGE_KEYS,
            preferred_leaf,
            &mut fallback,
        ) {
            return Some(k);
        }
        if let Some(disks) = storage.get("disks").and_then(serde_json::Value::as_object) {
            for (disk_name, disk_val) in disks {
                if let Some(obj) = disk_val.as_object()
                    && let Some(k) = collect_unknown_in_object(
                        obj,
                        &format!("storage.disks.{disk_name}"),
                        DISK_KEYS,
                        preferred_leaf,
                        &mut fallback,
                    )
                {
                    return Some(k);
                }
            }
        }
    }
    if let Some(media) = root.get("media").and_then(serde_json::Value::as_object) {
        if let Some(k) =
            collect_unknown_in_object(media, "media", MEDIA_KEYS, preferred_leaf, &mut fallback)
        {
            return Some(k);
        }
        if let Some(presets) = media.get("presets").and_then(serde_json::Value::as_object) {
            for (preset_name, preset_val) in presets {
                if let Some(obj) = preset_val.as_object()
                    && let Some(k) = collect_unknown_in_object(
                        obj,
                        &format!("media.presets.{preset_name}"),
                        MEDIA_PRESET_KEYS,
                        preferred_leaf,
                        &mut fallback,
                    )
                {
                    return Some(k);
                }
            }
        }
    }
    if let Some(git) = root.get("git").and_then(serde_json::Value::as_object) {
        if let Some(k) =
            collect_unknown_in_object(git, "git", GIT_KEYS, preferred_leaf, &mut fallback)
        {
            return Some(k);
        }
        if let Some(queue) = git.get("queue").and_then(serde_json::Value::as_object)
            && let Some(k) = collect_unknown_in_object(
                queue,
                "git.queue",
                GIT_QUEUE_KEYS,
                preferred_leaf,
                &mut fallback,
            )
        {
            return Some(k);
        }
        if let Some(git_auth) = git.get("auth").and_then(serde_json::Value::as_object)
            && let Some(k) = collect_unknown_in_object(
                git_auth,
                "git.auth",
                GIT_AUTH_KEYS,
                preferred_leaf,
                &mut fallback,
            )
        {
            return Some(k);
        }
    }
    if let Some(cache) = root.get("cache").and_then(serde_json::Value::as_object)
        && let Some(k) =
            collect_unknown_in_object(cache, "cache", CACHE_KEYS, preferred_leaf, &mut fallback)
    {
        return Some(k);
    }
    if let Some(auth) = root.get("auth").and_then(serde_json::Value::as_object)
        && let Some(k) =
            collect_unknown_in_object(auth, "auth", AUTH_KEYS, preferred_leaf, &mut fallback)
    {
        return Some(k);
    }
    if let Some(mcp) = root.get("mcp").and_then(serde_json::Value::as_object)
        && let Some(k) =
            collect_unknown_in_object(mcp, "mcp", MCP_KEYS, preferred_leaf, &mut fallback)
    {
        return Some(k);
    }
    if let Some(ai) = root.get("ai").and_then(serde_json::Value::as_object) {
        if let Some(k) =
            collect_unknown_in_object(ai, "ai", AI_KEYS, preferred_leaf, &mut fallback)
        {
            return Some(k);
        }
        if let Some(emb) = ai.get("embeddings").and_then(serde_json::Value::as_object)
            && let Some(k) = collect_unknown_in_object(
                emb,
                "ai.embeddings",
                AI_EMBEDDINGS_KEYS,
                preferred_leaf,
                &mut fallback,
            )
        {
            return Some(k);
        }
        if let Some(ai_media) = ai.get("media").and_then(serde_json::Value::as_object)
            && let Some(k) = collect_unknown_in_object(
                ai_media,
                "ai.media",
                AI_MEDIA_KEYS,
                preferred_leaf,
                &mut fallback,
            )
        {
            return Some(k);
        }
    }
    fallback
}

fn is_valid_hex_color(value: &str) -> bool {
    let Some(hex) = value.strip_prefix('#') else {
        return false;
    };
    (hex.len() == 3 || hex.len() == 6) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_valid_url_path_prefix(value: &str, allow_root: bool) -> bool {
    if !value.starts_with('/') {
        return false;
    }
    if value == "/" {
        return allow_root;
    }
    if value.ends_with('/') {
        return false;
    }
    if value.contains("//")
        || value.contains("..")
        || value.contains('?')
        || value.contains('#')
        || value.contains('\\')
    {
        return false;
    }
    !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn is_valid_site_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_valid_ai_provider_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != INTERNAL_AI_FAILOVER_PROVIDER_NAME
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn normalize_site_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        if let Some((authority, path)) = rest.split_once('/') {
            format!(
                "{}://{}/{}",
                scheme.to_ascii_lowercase(),
                authority.to_ascii_lowercase(),
                path
            )
        } else {
            format!(
                "{}://{}",
                scheme.to_ascii_lowercase(),
                rest.to_ascii_lowercase()
            )
        }
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// Validates a Git branch name against `git check-ref-format` rules and option-injection guards.
#[must_use]
pub fn is_valid_git_branch_name(branch: &str) -> bool {
    if branch.is_empty()
        || branch.len() > 255
        || branch == "@"
        || branch.starts_with('-')
        || branch.starts_with('.')
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.ends_with('.')
        || branch.contains("..")
        || branch.contains("//")
        || branch.contains("@{")
    {
        return false;
    }
    if branch.chars().any(|c| {
        c.is_whitespace()
            || c.is_control()
            || matches!(c, '\\' | '~' | '^' | ':' | '?' | '*' | '[')
    }) {
        return false;
    }
    branch.split('/').all(|seg| {
        !seg.is_empty()
            && !seg.starts_with('.')
            && !seg.ends_with('.')
            && !seg.ends_with(".lock")
    })
}

/// Validates a Git branch prefix (such as `"stoke/"` or `"cms/content"`).
#[must_use]
pub fn is_valid_git_branch_prefix(prefix: &str) -> bool {
    if prefix.is_empty() || prefix.len() > 128 || prefix.contains("//") {
        return false;
    }
    let trimmed = prefix.strip_suffix('/').unwrap_or(prefix);
    is_valid_git_branch_name(trimmed)
}

/// Validates a GitHub `owner/repo` slug (`[A-Za-z0-9._-]+/[A-Za-z0-9._-]+`, max 200 chars,
/// no `..`, no leading `-` or `.`, no scheme/userinfo/query/fragment).
#[must_use]
pub fn is_valid_github_repository_slug(raw: &str) -> bool {
    if raw.is_empty()
        || raw.len() > 200
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        || raw.contains("://")
        || raw.contains('@')
        || raw.contains('?')
        || raw.contains('#')
        || raw.contains("..")
    {
        return false;
    }
    let Some((owner, repo)) = raw.split_once('/') else {
        return false;
    };
    if repo.contains('/') {
        return false;
    }
    let valid_part = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && !part.starts_with('.')
            && !part.ends_with('.')
            && part != "."
            && part != ".."
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    valid_part(owner) && valid_part(repo)
}

/// Validates a Git remote name (`^[A-Za-z0-9._-]+$`, not starting with `-` or `.`, no `..`).
#[must_use]
pub fn is_valid_git_remote_name(remote: &str) -> bool {
    !remote.is_empty()
        && remote.len() <= 64
        && !remote.starts_with('-')
        && !remote.starts_with('.')
        && !remote.contains("..")
        && remote
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_valid_numeric_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 20 && value.bytes().all(|b| b.is_ascii_digit())
}

fn is_valid_https_api_base_url(raw: &str) -> bool {
    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some(rest) = raw.strip_prefix("https://") else {
        return false;
    };
    if rest.is_empty() || rest.contains('?') || rest.contains('#') {
        return false;
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }

    let (host, port_str) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6_host, after_close)) = after_open.split_once(']') else {
            return false;
        };
        let Ok(v6) = ipv6_host.parse::<std::net::Ipv6Addr>() else {
            return false;
        };
        if crate::net::is_blocked_ip(std::net::IpAddr::V6(v6), false) {
            return false;
        }
        let port = if after_close.is_empty() {
            None
        } else if let Some(p) = after_close.strip_prefix(':') {
            Some(p)
        } else {
            return false;
        };
        (ipv6_host, port)
    } else if let Some((h, p)) = authority.split_once(':') {
        if p.contains(':') {
            return false;
        }
        (h, Some(p))
    } else {
        (authority, None)
    };

    if let Some(port) = port_str {
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let Ok(parsed_port) = port.parse::<u16>() else {
            return false;
        };
        if parsed_port == 0 {
            return false;
        }
    }

    if host.is_empty() {
        return false;
    }
    if let Ok(v4) = host.parse::<std::net::Ipv4Addr>() {
        return !crate::net::is_blocked_ip(std::net::IpAddr::V4(v4), false);
    }

    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty() || lower == "localhost" || lower.ends_with(".localhost") {
        return false;
    }
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
}

/// Deserializes an optional numeric identifier field that may be specified in YAML as either an
/// integer (`123456`), a string (`"123456"` or `"${STOKE_GIT_GITHUB_APP_ID}"`), an empty string,
/// or `null`.
fn deserialize_optional_id_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrU64 {
        Str(String),
        Num(u64),
    }

    match Option::<StringOrU64>::deserialize(deserializer)? {
        None => Ok(None),
        Some(StringOrU64::Num(n)) => Ok(Some(n.to_string())),
        Some(StringOrU64::Str(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
    }
}

fn parse_env_git_transport(var: &'static str, raw: &str) -> Result<GitTransport, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(GitTransport::Auto),
        "local_cli" | "local" | "cli" => Ok(GitTransport::LocalCli),
        "github_api" | "api" => Ok(GitTransport::GithubApi),
        _ => Err(ConfigError::InvalidEnvOverride {
            var,
            value: raw.to_string(),
            expected: "git transport (auto/local_cli/github_api)",
        }),
    }
}

fn parse_env_git_push_mode(var: &'static str, raw: &str) -> Result<GitPushMode, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "direct" => Ok(GitPushMode::Direct),
        "pull_request" | "pr" => Ok(GitPushMode::PullRequest),
        _ => Err(ConfigError::InvalidEnvOverride {
            var,
            value: raw.to_string(),
            expected: "git push mode (direct/pull_request)",
        }),
    }
}

fn parse_env_git_conflict_strategy(
    var: &'static str,
    raw: &str,
) -> Result<GitConflictStrategy, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "fail_fast" => Ok(GitConflictStrategy::FailFast),
        "rebase_or_fail" => Ok(GitConflictStrategy::RebaseOrFail),
        "rebase_then_pr" => Ok(GitConflictStrategy::RebaseThenPr),
        _ => Err(ConfigError::InvalidEnvOverride {
            var,
            value: raw.to_string(),
            expected: "git conflict strategy (fail_fast/rebase_or_fail/rebase_then_pr)",
        }),
    }
}

fn parse_env_git_auth_method(var: &'static str, raw: &str) -> Result<GitAuthMethod, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" => Ok(GitAuthMethod::None),
        "github_app" => Ok(GitAuthMethod::GithubApp),
        "pat" => Ok(GitAuthMethod::Pat),
        "ssh_deploy_key" => Ok(GitAuthMethod::SshDeployKey),
        _ => Err(ConfigError::InvalidEnvOverride {
            var,
            value: raw.to_string(),
            expected: "git auth method (none/github_app/pat/ssh_deploy_key)",
        }),
    }
}

fn is_valid_mime_type(mime: &str) -> bool {
    let Some((ty, sub)) = mime.split_once('/') else {
        return false;
    };
    if ty.is_empty() || sub.is_empty() || sub.contains('/') {
        return false;
    }
    let is_token = |s: &str| {
        s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#' | b'$' | b'&' | b'-' | b'^' | b'_' | b'.' | b'+'
                )
        })
    };
    is_token(ty) && is_token(sub)
}

fn parse_env_bool(var: &'static str, raw: &str) -> Result<bool, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(ConfigError::InvalidEnvOverride {
            var,
            value: raw.to_string(),
            expected: "boolean (true/false/1/0/yes/no/on/off)",
        }),
    }
}

fn parse_env_u32(var: &'static str, raw: &str) -> Result<u32, ConfigError> {
    raw.trim()
        .parse::<u32>()
        .map_err(|_| ConfigError::InvalidEnvOverride {
            var,
            value: raw.to_string(),
            expected: "unsigned 32-bit integer",
        })
}

fn parse_env_u64(var: &'static str, raw: &str) -> Result<u64, ConfigError> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| ConfigError::InvalidEnvOverride {
            var,
            value: raw.to_string(),
            expected: "unsigned 64-bit integer",
        })
}

fn parse_env_usize(var: &'static str, raw: &str) -> Result<usize, ConfigError> {
    raw.trim()
        .parse::<usize>()
        .map_err(|_| ConfigError::InvalidEnvOverride {
            var,
            value: raw.to_string(),
            expected: "non-negative integer",
        })
}

fn parse_env_ai_model_tier(var: &'static str, raw: &str) -> Result<AiModelTier, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cheapest" => Ok(AiModelTier::Cheapest),
        "balanced" => Ok(AiModelTier::Balanced),
        "smartest" => Ok(AiModelTier::Smartest),
        _ => Err(ConfigError::InvalidEnvOverride {
            var,
            value: raw.to_string(),
            expected: "AI model tier (cheapest/balanced/smartest)",
        }),
    }
}

/// Maximum nesting depth for recursive `${A:-${B:-default}}` expansion.
const MAX_ENV_EXPANSION_DEPTH: usize = 16;

/// Recursively expands `${ENV_VAR}` and `${ENV_VAR:-default}` inside YAML string values.
///
/// Running interpolation after YAML parsing guarantees that environment variable
/// values can never inject YAML structure, duplicate keys, or anchors, and that
/// YAML `#` comments are never interpolated.
fn expand_env_in_value<F>(value: &mut serde_json::Value, env: &F) -> Result<(), ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    match value {
        serde_json::Value::String(s) => {
            if s.contains("${") {
                *s = expand_env_str(s, env)?;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                expand_env_in_value(item, env)?;
            }
        }
        serde_json::Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                expand_env_in_value(v, env)?;
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
    Ok(())
}

fn expand_env_str<F>(input: &str, env: &F) -> Result<String, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    expand_env_str_depth(input, env, 0)
}

fn expand_env_str_depth<F>(input: &str, env: &F, depth: usize) -> Result<String, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    if depth > MAX_ENV_EXPANSION_DEPTH {
        return Err(ConfigError::InvalidEnvPlaceholder {
            message: format!(
                "environment placeholder nesting exceeded maximum depth ({MAX_ENV_EXPANSION_DEPTH})"
            ),
        });
    }

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'$' {
            let mut dollar_end = i;
            while dollar_end < bytes.len() && bytes[dollar_end] == b'$' {
                dollar_end += 1;
            }
            let dollar_count = dollar_end - i;

            if dollar_end < bytes.len() && bytes[dollar_end] == b'{' {
                // Every pair `$$` before `{` emits one literal `$`.
                for _ in 0..(dollar_count / 2) {
                    out.push('$');
                }
                if dollar_count.is_multiple_of(2) {
                    // Even number of `$` signs: `{` is literal (e.g., `$${LITERAL}` -> `${LITERAL}`).
                    i = dollar_end;
                    continue;
                }
                // Odd number of `$` signs: trailing `${...}` is an active placeholder
                // (e.g., `$$${VAR}` -> `$` + expanded `VAR`).
                let start = dollar_end + 1;
                let (var_name, default_val, end_idx) = parse_env_placeholder(input, start)?;
                match env(var_name) {
                    Some(val) if !val.is_empty() => out.push_str(&val),
                    Some(_) if default_val.is_none() => {
                        // Explicitly set to empty string with no `:-default` fallback.
                    }
                    _ => {
                        if let Some(default) = default_val {
                            let expanded_default = expand_env_str_depth(default, env, depth + 1)?;
                            out.push_str(&expanded_default);
                        } else {
                            return Err(ConfigError::MissingEnvVar {
                                var: var_name.to_string(),
                            });
                        }
                    }
                }
                i = end_idx + 1;
                continue;
            }

            // Dollar run not followed by `{` — emit verbatim.
            for _ in 0..dollar_count {
                out.push('$');
            }
            i = dollar_end;
            continue;
        }

        // Copy the next UTF-8 character verbatim.
        let ch = input[i..]
            .chars()
            .next()
            .expect("index is always on a valid UTF-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    Ok(out)
}

/// Parses `VAR}` or `VAR:-default}` starting immediately after `${`, tracking `{`/`}` brace depth
/// inside defaults so templates like `${GIT_COMMIT_TEMPLATE:-content({collection}): {action} {slug}}`
/// and nested `${A:-${B:-c}}` expand accurately.
///
/// Returns `(var_name, optional_default, index_of_closing_brace)`.
fn parse_env_placeholder(
    input: &str,
    start: usize,
) -> Result<(&str, Option<&str>, usize), ConfigError> {
    let bytes = input.as_bytes();
    if start >= bytes.len() {
        return Err(ConfigError::InvalidEnvPlaceholder {
            message: "unclosed '${' placeholder".to_string(),
        });
    }

    if bytes[start] == b'}' {
        return Err(ConfigError::InvalidEnvPlaceholder {
            message: "empty '${}' placeholder".to_string(),
        });
    }

    // First character of env var name must be ASCII letter or underscore.
    let first = bytes[start];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return Err(ConfigError::InvalidEnvPlaceholder {
            message: format!(
                "invalid environment variable name starting at '{}'",
                &input[start..]
            ),
        });
    }

    let mut pos = start + 1;
    while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
        pos += 1;
    }

    let var_name = &input[start..pos];

    match bytes.get(pos) {
        Some(&b'}') => Ok((var_name, None, pos)),
        Some(&b':') if bytes.get(pos + 1) == Some(&b'-') => {
            let default_start = pos + 2;
            let mut scan = default_start;
            let mut brace_depth = 1usize;
            while scan < bytes.len() {
                match bytes[scan] {
                    b'{' => brace_depth += 1,
                    b'}' => {
                        brace_depth -= 1;
                        if brace_depth == 0 {
                            return Ok((var_name, Some(&input[default_start..scan]), scan));
                        }
                    }
                    _ => {}
                }
                scan += 1;
            }
            Err(ConfigError::InvalidEnvPlaceholder {
                message: format!("unclosed '${{{var_name}:-...}}' placeholder"),
            })
        }
        None => Err(ConfigError::InvalidEnvPlaceholder {
            message: format!("unclosed '${{{var_name}}}' placeholder"),
        }),
        Some(_) => Err(ConfigError::InvalidEnvPlaceholder {
            message: format!(
                "unexpected character in placeholder near '${{{}'",
                &input[start..]
            ),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use super::*;

    fn env_from<'a>(pairs: &[(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        let map: HashMap<&str, &str> = pairs.iter().copied().collect();
        move |key: &str| map.get(key).map(|v| (*v).to_string())
    }

    fn no_env() -> impl Fn(&str) -> Option<String> {
        |_: &str| None
    }

    #[test]
    fn zero_config_defaults_from_empty_and_empty_mapping() {
        let from_empty = StokeConfig::load_from_str_with_env("", no_env()).expect("empty yaml");
        let from_comments = StokeConfig::load_from_str_with_env(
            "# Just a comment\n\n   # Another comment\n",
            no_env(),
        )
        .expect("comment-only yaml");
        let from_braces = StokeConfig::load_from_str_with_env("{}", no_env()).expect("{} yaml");

        let expected = StokeConfig::default();
        assert_eq!(from_empty, expected);
        assert_eq!(from_comments, expected);
        assert_eq!(from_braces, expected);

        assert_eq!(expected.brand.name, "Stoke");
        assert_eq!(expected.brand.accent_hex, "#1B1B1F");
        assert_eq!(expected.brand.cp_prefix, "/cp");
        assert_eq!(
            expected.default_site().map(|s| s.handle.as_str()),
            Some("default")
        );
        assert_eq!(expected.storage.default_disk, "public");
        assert_eq!(expected.media.max_width, 4096);
        assert_eq!(expected.media.max_height, 4096);
        assert_eq!(expected.media.max_upload_bytes, 25 * 1024 * 1024);
        assert_eq!(
            expected.media.presets.get("og").and_then(|p| p.width),
            Some(1200)
        );
        assert_eq!(
            expected.media.presets.get("og").and_then(|p| p.height),
            Some(630)
        );
        assert!(!expected.git.enabled);
        assert_eq!(expected.git.branch, "main");
        assert!(!expected.cache.enabled);
        assert_eq!(expected.cache.ttl_seconds, 3600);
        assert!(expected.mcp.enabled);
        assert_eq!(expected.mcp.http_path, "/mcp");
        assert_eq!(expected.mcp.rate_limit_rpm, 120);
    }

    #[test]
    fn loads_repo_canonical_stoke_yaml() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let config_path = manifest_dir
            .join("..")
            .join("..")
            .join("config")
            .join("stoke.yaml");

        let config = StokeConfig::load_from_file_with_env(&config_path, no_env())
            .expect("repo config/stoke.yaml must parse and validate cleanly");

        assert_eq!(config.brand.name, "Stoke");
        assert_eq!(config.brand.accent_hex, "#1B1B1F");
        assert_eq!(config.brand.cp_prefix, "/cp");
        assert_eq!(config.sites.len(), 1);
        assert_eq!(config.default_site().unwrap().handle, "default");
        assert_eq!(config.default_site().unwrap().url, "http://127.0.0.1:8000");
        assert!(config.storage.disks.contains_key("public"));
        assert!(config.media.presets.contains_key("thumb"));
        assert!(config.media.presets.contains_key("card"));
        assert!(config.media.presets.contains_key("hero"));
        assert!(config.media.presets.contains_key("og"));
        assert_eq!(config.media.presets["og"].width, Some(1200));
        assert_eq!(config.media.presets["og"].height, Some(630));
        assert_eq!(config.git.branch, "main");
        assert_eq!(config.cache.ttl_seconds, 3600);
        assert!(config.mcp.enabled);
        assert_eq!(config.mcp.http_path, "/mcp");
    }

    #[test]
    fn load_from_file_or_default_when_missing_applies_env_overrides() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing = tmp.path().join("does-not-exist.yaml");

        let config = StokeConfig::load_from_file_or_default_with_env(
            &missing,
            env_from(&[("STOKE_BRAND_NAME", "Zero Config CMS")]),
        )
        .expect("missing file falls back to default + env overrides");

        assert_eq!(config.brand.name, "Zero Config CMS");
        assert_eq!(config.brand.cp_prefix, "/cp");
    }

    #[test]
    fn env_var_and_fallback_interpolation_in_yaml_strings() {
        let yaml = r#"
brand:
  name: "${CUSTOM_BRAND}"
  accent_hex: "${CUSTOM_ACCENT:-#1A2B3C}"
sites:
  - handle: default
    name: "Main"
    locale: en
    url_prefix: /
    url: "${APP_URL:-https://example.test}"
    default: true
git:
  commit_template: "content({collection}): {action} {slug} [$${LITERAL}]"
"#;

        let config = StokeConfig::load_from_str_with_env(
            yaml,
            env_from(&[
                ("CUSTOM_BRAND", "Acme Editorial"),
                ("CUSTOM_ACCENT", ""), // empty triggers :-default fallback
            ]),
        )
        .expect("interpolation succeeds");

        assert_eq!(config.brand.name, "Acme Editorial");
        assert_eq!(config.brand.accent_hex, "#1A2B3C");
        assert_eq!(config.default_site().unwrap().url, "https://example.test");
        assert_eq!(
            config.git.commit_template,
            "content({collection}): {action} {slug} [${LITERAL}]"
        );
    }

    #[test]
    fn missing_required_env_var_returns_error() {
        let yaml = r#"
brand:
  name: "${UNSET_BRAND_NAME}"
"#;
        let err = StokeConfig::load_from_str_with_env(yaml, no_env())
            .expect_err("unset ${VAR} without default must fail");

        assert!(
            matches!(err, ConfigError::MissingEnvVar { ref var } if var == "UNSET_BRAND_NAME"),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn stoke_env_overrides_apply_over_yaml_values() {
        let yaml = r##"
brand:
  name: "YAML Name"
  accent_hex: "#111111"
  cp_prefix: "/yaml-cp"
git:
  enabled: false
  auto_commit: false
  branch: "yaml-branch"
cache:
  enabled: false
  ttl_seconds: 60
mcp:
  enabled: true
  http_path: "/yaml-mcp"
  draft_only_policy: false
  rate_limit_rpm: 30
  allowed_origins:
    - "http://old.example"
"##;

        let config = StokeConfig::load_from_str_with_env(
            yaml,
            env_from(&[
                ("STOKE_BRAND_NAME", "Env Brand"),
                ("STOKE_BRAND_ACCENT_HEX", "#FF5500"),
                ("STOKE_CP_PREFIX", "/admin"),
                ("STOKE_GIT_ENABLED", "true"),
                ("STOKE_GIT_AUTO_COMMIT", "1"),
                ("STOKE_GIT_BRANCH", "content-live"),
                ("STOKE_CACHE_ENABLED", "yes"),
                ("STOKE_CACHE_TTL_SECONDS", "7200"),
                ("STOKE_MCP_ENABLED", "false"),
                ("STOKE_MCP_HTTP_PATH", "/api/mcp"),
                ("STOKE_MCP_DRAFT_ONLY", "on"),
                ("STOKE_MCP_RATE_LIMIT_RPM", "240"),
                (
                    "STOKE_MCP_ALLOWED_ORIGINS",
                    " https://cms.example.com , https://studio.example.com , ",
                ),
            ]),
        )
        .expect("all env overrides should apply cleanly");

        assert_eq!(config.brand.name, "Env Brand");
        assert_eq!(config.brand.accent_hex, "#FF5500");
        assert_eq!(config.brand.cp_prefix, "/admin");
        assert!(config.git.enabled);
        assert!(config.git.auto_commit);
        assert_eq!(config.git.branch, "content-live");
        assert!(config.cache.enabled);
        assert_eq!(config.cache.ttl_seconds, 7200);
        assert!(!config.mcp.enabled);
        assert_eq!(config.mcp.http_path, "/api/mcp");
        assert!(config.mcp.draft_only_policy);
        assert_eq!(config.mcp.rate_limit_rpm, 240);
        assert_eq!(
            config.mcp.allowed_origins,
            vec![
                "https://cms.example.com".to_string(),
                "https://studio.example.com".to_string(),
            ]
        );
    }

    #[test]
    fn yaml_1_2_strict_booleans_preserve_norway_and_on_strings() {
        let yaml = r#"
brand:
  name: on
sites:
  - handle: NO
    name: yes
    locale: nb-NO
    url_prefix: /no
    url: http://127.0.0.1:8000/no
    default: true
  - handle: off
    name: NO
    locale: en
    url_prefix: /off
    fallback_site: NO
"#;

        let config = StokeConfig::load_from_str_with_env(yaml, no_env())
            .expect("YAML 1.1 boolean tokens must remain strings under strict YAML 1.2");

        assert_eq!(config.brand.name, "on");
        assert_eq!(config.sites[0].handle, "NO");
        assert_eq!(config.sites[0].name, "yes");
        assert!(config.sites[0].default);
        assert_eq!(config.sites[1].handle, "off");
        assert_eq!(config.sites[1].name, "NO");
        assert!(!config.sites[1].default);
        assert_eq!(config.sites[1].fallback_site.as_deref(), Some("NO"));
    }

    #[test]
    fn rejects_duplicate_keys() {
        let yaml = r#"
brand:
  name: "First"
  name: "Second"
"#;
        let err = StokeConfig::load_from_str_with_env(yaml, no_env())
            .expect_err("duplicate keys must be rejected");
        assert!(
            matches!(err, ConfigError::YamlParse(_)),
            "expected YamlParse error, got: {err:?}"
        );
    }

    #[test]
    fn rejects_oversized_input_before_parsing() {
        let oversized = " ".repeat(MAX_CONFIG_BYTES + 1);
        let err = StokeConfig::load_from_str_with_env(&oversized, no_env())
            .expect_err("input over 1 MiB must be rejected");

        assert!(
            matches!(
                err,
                ConfigError::FileTooLarge {
                    size,
                    max_bytes: MAX_CONFIG_BYTES
                } if size == MAX_CONFIG_BYTES + 1
            ),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn rejects_anchor_bomb_and_merge_keys() {
        let anchor_bomb = r#"
a: &a ["lol", "lol", "lol", "lol", "lol", "lol", "lol", "lol"]
b: &b [*a, *a, *a, *a, *a, *a, *a, *a]
c: &c [*b, *b, *b, *b, *b, *b, *b, *b]
d: &d [*c, *c, *c, *c, *c, *c, *c, *c]
e: &e [*d, *d, *d, *d, *d, *d, *d, *d]
"#;
        let err = StokeConfig::load_from_str_with_env(anchor_bomb, no_env())
            .expect_err("anchor bomb must be rejected by budget/alias limits");
        assert!(
            matches!(err, ConfigError::YamlParse(_)),
            "expected YamlParse for anchor bomb, got: {err:?}"
        );

        let merge_key_yaml = r#"
defaults: &defaults
  name: "Stoke"
brand:
  <<: *defaults
"#;
        let merge_err = StokeConfig::load_from_str_with_env(merge_key_yaml, no_env())
            .expect_err("YAML 1.1 merge keys must be rejected");
        assert!(
            matches!(merge_err, ConfigError::YamlParse(_)),
            "expected YamlParse for merge key, got: {merge_err:?}"
        );
    }

    #[test]
    fn semantic_validation_catches_invalid_configurations() {
        // Bad hex color
        let bad_hex =
            StokeConfig::load_from_str_with_env("brand:\n  accent_hex: 'not-a-color'\n", no_env())
                .expect_err("bad hex must fail");
        assert!(matches!(
            bad_hex,
            ConfigError::InvalidHexColor {
                field: "brand.accent_hex",
                ..
            }
        ));

        // 3-digit hex is accepted
        let short_hex =
            StokeConfig::load_from_str_with_env("brand:\n  accent_hex: '#f80'\n", no_env())
                .expect("short #RGB hex should be valid");
        assert_eq!(short_hex.brand.accent_hex, "#f80");

        // Missing leading slash on cp_prefix
        let bad_cp = StokeConfig::load_from_str_with_env("brand:\n  cp_prefix: 'cp'\n", no_env())
            .expect_err("cp_prefix without leading / must fail");
        assert!(matches!(
            bad_cp,
            ConfigError::InvalidPathPrefix {
                field: "brand.cp_prefix",
                ..
            }
        ));

        // Missing leading slash on mcp.http_path
        let bad_mcp = StokeConfig::load_from_str_with_env("mcp:\n  http_path: 'mcp'\n", no_env())
            .expect_err("mcp.http_path without leading / must fail");
        assert!(matches!(
            bad_mcp,
            ConfigError::InvalidPathPrefix {
                field: "mcp.http_path",
                ..
            }
        ));

        // Duplicate site handles
        let dup_sites = StokeConfig::load_from_str_with_env(
            r#"
sites:
  - handle: en
    default: true
  - handle: en
    default: false
"#,
            no_env(),
        )
        .expect_err("duplicate site handles must fail");
        assert!(matches!(
            dup_sites,
            ConfigError::DuplicateSiteHandle { ref handle } if handle == "en"
        ));

        // Multiple default sites
        let two_defaults = StokeConfig::load_from_str_with_env(
            r#"
sites:
  - handle: en
    default: true
  - handle: fr
    default: true
"#,
            no_env(),
        )
        .expect_err("multiple default sites must fail");
        assert!(matches!(
            two_defaults,
            ConfigError::InvalidDefaultSiteCount { count: 2 }
        ));

        // Zero sites
        let zero_sites = StokeConfig::load_from_str_with_env("sites: []\n", no_env())
            .expect_err("empty sites list must fail");
        assert!(matches!(zero_sites, ConfigError::NoSitesConfigured));

        // Zero media dimensions / MCP rate limit
        let zero_width = StokeConfig::load_from_str_with_env("media:\n  max_width: 0\n", no_env())
            .expect_err("max_width 0 must fail");
        assert!(matches!(
            zero_width,
            ConfigError::InvalidField {
                field: "media.max_width",
                ..
            }
        ));

        let zero_rpm = StokeConfig::load_from_str_with_env("mcp:\n  rate_limit_rpm: 0\n", no_env())
            .expect_err("rate_limit_rpm 0 must fail");
        assert!(matches!(
            zero_rpm,
            ConfigError::InvalidField {
                field: "mcp.rate_limit_rpm",
                ..
            }
        ));

        // Invalid boolean env override
        let bad_bool =
            StokeConfig::load_from_str_with_env("{}", env_from(&[("STOKE_GIT_ENABLED", "maybe")]))
                .expect_err("invalid bool override must fail");
        assert!(matches!(
            bad_bool,
            ConfigError::InvalidEnvOverride {
                var: "STOKE_GIT_ENABLED",
                ..
            }
        ));
    }

    #[test]
    fn denies_unknown_fields_in_top_level_and_nested_sections() {
        // Guard: every key serialized by `StokeConfig::default()` — plus fully-populated
        // `DiskSettings` fields guarded by `skip_serializing_if` — must be recognized by the
        // unknown-key walker so newly added config fields are never misclassified.
        let mut full_cfg = StokeConfig::default();
        if let Some(disk) = full_cfg.storage.disks.get_mut("public") {
            disk.server_side_encryption = Some("aws:kms".to_owned());
            disk.kms_key_id = Some("arn:aws:kms:us-east-1:123456789012:key/test".to_owned());
            disk.bucket_key_enabled = true;
            disk.storage_class = Some("STANDARD_IA".to_owned());
        }
        let default_json = serde_json::to_value(full_cfg).expect("serialize full config");
        assert_eq!(find_unknown_config_key(&default_json, None), None);

        let cases = [
            ("unknown_top_level: true\n", "unknown_top_level"),
            ("brand:\n  typo_field: 1\n", "brand.typo_field"),
            (
                "sites:\n  - handle: default\n    default: true\n    extra: 1\n",
                "sites[0].extra",
            ),
            ("storage:\n  extra_storage: 1\n", "storage.extra_storage"),
            (
                "storage:\n  disks:\n    public:\n      driver: local\n      root: storage/a\n      unknown_disk: 1\n",
                "storage.disks.public.unknown_disk",
            ),
            ("media:\n  unknown_media: 1\n", "media.unknown_media"),
            (
                "media:\n  presets:\n    thumb:\n      width: 100\n      unknown_preset: 1\n",
                "media.presets.thumb.unknown_preset",
            ),
            ("git:\n  unknown_git: true\n", "git.unknown_git"),
            (
                "git:\n  queue:\n    unknown_queue: true\n",
                "git.queue.unknown_queue",
            ),
            (
                "git:\n  auth:\n    unknown_auth_field: true\n",
                "git.auth.unknown_auth_field",
            ),
            ("cache:\n  unknown_cache: true\n", "cache.unknown_cache"),
            ("auth:\n  unknown_auth: true\n", "auth.unknown_auth"),
            ("mcp:\n  unknown_mcp: true\n", "mcp.unknown_mcp"),
            ("ai:\n  unknown_ai: true\n", "ai.unknown_ai"),
            (
                "ai:\n  embeddings:\n    unknown_emb: true\n",
                "ai.embeddings.unknown_emb",
            ),
            (
                "ai:\n  media:\n    unknown_ai_media: true\n",
                "ai.media.unknown_ai_media",
            ),
            // Multiple unknown keys across sections: `key` must align with serde's `detail`.
            (
                "git:\n  future_git: true\nbrand:\n  future_brand: true\n",
                "git.future_git",
            ),
        ];

        // `github_api_base_url` validation rejects SSRF literal IPs, bad ports, and broken brackets.
        for bad_api_url in [
            "https://169.254.169.254/latest/meta-data",
            "https://127.0.0.1/api/v3",
            "https://[::1]/api/v3",
            "https://localhost/api/v3",
            "https://api.github.com:0",
            "https://api.github.com:99999",
            "https://[bad",
        ] {
            assert!(
                !is_valid_https_api_base_url(bad_api_url),
                "expected invalid github_api_base_url: {bad_api_url}"
            );
        }
        assert!(is_valid_https_api_base_url("https://api.github.com"));
        assert!(is_valid_https_api_base_url(
            "https://github.example.com:8443/api/v3"
        ));

        for (yaml, expected_key) in cases {
            let err = StokeConfig::load_from_str_with_env(yaml, no_env())
                .expect_err("unknown field must be rejected");
            match &err {
                ConfigError::UnknownKey { key, .. } => {
                    assert_eq!(key, expected_key, "wrong dotted key for {yaml:?}");
                }
                other => panic!("expected UnknownKey error for {yaml:?}, got: {other:?}"),
            }
            let rendered = err.to_string();
            assert!(rendered.contains(expected_key), "got: {rendered}");
            assert!(rendered.contains("config/stoke.yaml"), "got: {rendered}");
            assert!(rendered.contains("newer version"), "got: {rendered}");
            assert!(
                rendered.contains("stoke upgrade --binary-only"),
                "got: {rendered}"
            );
        }

        // Loading from a real file attaches the path to the UnknownKey error.
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cfg_path = dir.path().join("config/stoke.yaml");
        std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        std::fs::write(&cfg_path, "git:\n  future_key: true\n").unwrap();
        let file_err = StokeConfig::load_from_file_with_env(&cfg_path, no_env())
            .expect_err("unknown key in file must fail");
        let msg = file_err.to_string();
        assert!(msg.contains("git.future_key"), "got: {msg}");
        assert!(msg.contains(&cfg_path.display().to_string()), "got: {msg}");
        assert!(msg.contains("stoke upgrade --binary-only"), "got: {msg}");
    }

    #[test]
    fn enforces_strict_mount_prefixes_and_rejects_cp_mcp_collision() {
        let bad_mounts = [
            "/",
            "/cp/",
            "/cp//admin",
            "/cp/../admin",
            "/cp?debug=1",
            "/cp#section",
            "/cp\\admin",
            "/cp admin",
            "/cp\u{0007}",
        ];

        for bad in bad_mounts {
            let quoted = serde_json::to_string(bad).expect("valid JSON/YAML scalar");
            let cp_yaml = format!("brand:\n  cp_prefix: {quoted}\n");
            let cp_err = StokeConfig::load_from_str_with_env(&cp_yaml, no_env())
                .expect_err("invalid cp_prefix must fail");
            assert!(
                matches!(
                    cp_err,
                    ConfigError::InvalidPathPrefix {
                        field: "brand.cp_prefix",
                        ..
                    }
                ),
                "unexpected error for cp_prefix {bad:?}: {cp_err:?}"
            );

            let mcp_yaml = format!("mcp:\n  http_path: {quoted}\n");
            let mcp_err = StokeConfig::load_from_str_with_env(&mcp_yaml, no_env())
                .expect_err("invalid mcp.http_path must fail");
            assert!(
                matches!(
                    mcp_err,
                    ConfigError::InvalidPathPrefix {
                        field: "mcp.http_path",
                        ..
                    }
                ),
                "unexpected error for mcp.http_path {bad:?}: {mcp_err:?}"
            );
        }

        // Reject cp_prefix == mcp.http_path collision.
        let collision = StokeConfig::load_from_str_with_env(
            "brand:\n  cp_prefix: /api\nmcp:\n  http_path: /api\n",
            no_env(),
        )
        .expect_err("colliding cp_prefix and mcp.http_path must fail");
        assert!(matches!(
            collision,
            ConfigError::InvalidField {
                field: "mcp.http_path",
                ..
            }
        ));

        // sites[].url_prefix allows "/" but rejects malformed prefixes.
        let root_site = StokeConfig::load_from_str_with_env(
            "sites:\n  - handle: main\n    url_prefix: '/'\n    default: true\n",
            no_env(),
        )
        .expect("root '/' must be valid for site url_prefix");
        assert_eq!(root_site.sites[0].url_prefix, "/");

        for bad_site_prefix in ["/en/", "/en//blog", "/en/..", "/en?a=1", "/en#x", "/en\\a"] {
            let yaml = format!(
                "sites:\n  - handle: en\n    url_prefix: {:?}\n    default: true\n",
                bad_site_prefix
            );
            let err = StokeConfig::load_from_str_with_env(&yaml, no_env())
                .expect_err("invalid site url_prefix must fail");
            assert!(
                matches!(
                    err,
                    ConfigError::InvalidPathPrefix {
                        field: "sites[].url_prefix",
                        ..
                    }
                ),
                "unexpected error for site url_prefix {bad_site_prefix:?}: {err:?}"
            );
        }
    }

    #[test]
    fn validates_site_handles_fields_duplicate_routes_and_fallback_cycles() {
        // Multi-node fallback cycle: a -> b -> c -> a.
        let cycle = StokeConfig::load_from_str_with_env(
            r#"
sites:
  - handle: a
    url_prefix: /a
    default: true
    fallback_site: b
  - handle: b
    url_prefix: /b
    fallback_site: c
  - handle: c
    url_prefix: /c
    fallback_site: a
"#,
            no_env(),
        )
        .expect_err("multi-node fallback cycle must fail");
        assert!(matches!(cycle, ConfigError::InvalidFallbackSite { .. }));

        // Non-cyclic chain c -> b -> a succeeds.
        let chain = StokeConfig::load_from_str_with_env(
            r#"
sites:
  - handle: a
    url_prefix: /a
    default: true
  - handle: b
    url_prefix: /b
    fallback_site: a
  - handle: c
    url_prefix: /c
    fallback_site: b
"#,
            no_env(),
        )
        .expect("acyclic fallback chain must succeed");
        assert_eq!(chain.sites.len(), 3);

        // Duplicate (normalized_url, url_prefix) route across sites.
        let dup_route = StokeConfig::load_from_str_with_env(
            r#"
sites:
  - handle: en
    url: "HTTPS://Example.COM/"
    url_prefix: /
    default: true
  - handle: en_alt
    url: "https://example.com"
    url_prefix: /
"#,
            no_env(),
        )
        .expect_err("duplicate normalized (url, url_prefix) route must fail");
        assert!(matches!(
            dup_route,
            ConfigError::InvalidField {
                field: "sites[]",
                ..
            }
        ));

        // Invalid site handle characters.
        for bad_handle in ["", "en/us", "en us", "en.us"] {
            let yaml = format!("sites:\n  - handle: {:?}\n    default: true\n", bad_handle);
            let err = StokeConfig::load_from_str_with_env(&yaml, no_env())
                .expect_err("invalid site handle must fail");
            assert!(matches!(
                err,
                ConfigError::InvalidField {
                    field: "sites[].handle",
                    ..
                }
            ));
        }

        // Empty site name, locale, and url.
        for (field_name, yaml) in [
            (
                "sites[].name",
                "sites:\n  - handle: en\n    name: '   '\n    default: true\n",
            ),
            (
                "sites[].locale",
                "sites:\n  - handle: en\n    locale: ''\n    default: true\n",
            ),
            (
                "sites[].url",
                "sites:\n  - handle: en\n    url: '  '\n    default: true\n",
            ),
        ] {
            let err = StokeConfig::load_from_str_with_env(yaml, no_env())
                .expect_err("empty site metadata must fail");
            assert!(
                matches!(err, ConfigError::InvalidField { field, .. } if field == field_name),
                "expected {field_name}, got {err:?}"
            );
        }
    }

    #[test]
    fn env_placeholder_tracks_brace_depth_nesting_escapes_and_syntax_errors() {
        let yaml = r#"
brand:
  name: "${PRIMARY_BRAND:-${SECONDARY_BRAND:-Fallback Brand}}"
git:
  commit_template: "${GIT_COMMIT_TEMPLATE:-content({collection}): {action} {slug}} $$${SUFFIX}"
"#;

        // Unset outer + unset inner uses inner default; braces inside commit template preserved;
        // `$$${SUFFIX}` expands to literal `$` + SUFFIX.
        let cfg = StokeConfig::load_from_str_with_env(yaml, env_from(&[("SUFFIX", "v1")]))
            .expect("nested placeholder and brace-balanced default must expand");
        assert_eq!(cfg.brand.name, "Fallback Brand");
        assert_eq!(
            cfg.git.commit_template,
            "content({collection}): {action} {slug} $v1"
        );

        // Inner variable set while outer unset uses inner value.
        let cfg_inner = StokeConfig::load_from_str_with_env(
            yaml,
            env_from(&[("SECONDARY_BRAND", "Inner Brand"), ("SUFFIX", "v2")]),
        )
        .expect("inner fallback variable must expand");
        assert_eq!(cfg_inner.brand.name, "Inner Brand");
        assert_eq!(
            cfg_inner.git.commit_template,
            "content({collection}): {action} {slug} $v2"
        );

        // Escaped `$$$${LITERAL}` -> `$${LITERAL}`.
        let escaped = StokeConfig::load_from_str_with_env(
            "git:\n  commit_template: '$$$${LITERAL}'\n",
            no_env(),
        )
        .expect("even dollar escape must succeed");
        assert_eq!(escaped.git.commit_template, "$${LITERAL}");

        // Malformed placeholders must fail with InvalidEnvPlaceholder.
        for bad_template in [
            "${",
            "${}",
            "${UNCLOSED",
            "${UNCLOSED:-default",
            "${UNCLOSED:-content({collection})",
            "${123INVALID}",
            "${FOO-bar}",
        ] {
            let bad_yaml = format!("brand:\n  name: {:?}\n", bad_template);
            let err = StokeConfig::load_from_str_with_env(&bad_yaml, no_env())
                .expect_err("malformed placeholder must fail");
            assert!(
                matches!(err, ConfigError::InvalidEnvPlaceholder { .. }),
                "expected InvalidEnvPlaceholder for {bad_template:?}, got: {err:?}"
            );
        }
    }

    #[test]
    fn validates_storage_disks_git_branch_media_presets_and_mime_types() {
        // Empty storage.disks must fail because default_disk is missing.
        let empty_disks = StokeConfig::load_from_str_with_env("storage:\n  disks: {}\n", no_env())
            .expect_err("empty disks map missing default_disk must fail");
        assert!(matches!(
            empty_disks,
            ConfigError::InvalidField {
                field: "storage.default_disk",
                ..
            }
        ));

        // Unsupported disk driver.
        let bad_driver = StokeConfig::load_from_str_with_env(
            "storage:\n  disks:\n    public:\n      driver: gcs\n      root: a\n",
            no_env(),
        )
        .expect_err("unsupported disk driver must fail");
        assert!(matches!(
            bad_driver,
            ConfigError::InvalidField {
                field: "storage.disks[].driver",
                ..
            }
        ));

        // `laravel_cloud` driver and `private_uploads_disk` validate cleanly and reject public private disk.
        let cloud_cfg = StokeConfig::load_from_str_with_env(
            r#"
storage:
  default_disk: cloud_media
  private_uploads_disk: cloud_private
  disks:
    cloud_media:
      driver: laravel_cloud
      visibility: public
    cloud_private:
      driver: laravel_cloud
      visibility: private
"#,
            no_env(),
        )
        .expect("laravel_cloud driver and private_uploads_disk should validate");
        assert_eq!(cloud_cfg.storage.default_disk, "cloud_media");
        assert_eq!(
            cloud_cfg.storage.private_uploads_disk.as_deref(),
            Some("cloud_private")
        );
        assert_eq!(cloud_cfg.storage.active_local_asset_root(), None);
        assert_eq!(cloud_cfg.storage.active_local_public_url_prefix(), None);

        let public_private_err = StokeConfig::load_from_str_with_env(
            r#"
storage:
  default_disk: cloud_media
  private_uploads_disk: cloud_media
  disks:
    cloud_media:
      driver: laravel_cloud
      visibility: public
"#,
            no_env(),
        )
        .expect_err("private_uploads_disk pointing to public disk must fail");
        assert!(matches!(
            public_private_err,
            ConfigError::InvalidField {
                field: "storage.private_uploads_disk",
                ..
            }
        ));

        // STOKE_STORAGE_DISK=s3 + AWS_BUCKET synthesizes remote s3 disk without editing stoke.yaml.
        let s3_env_cfg = StokeConfig::load_from_str_with_env("", |k| match k {
            "STOKE_STORAGE_DISK" => Some("s3".to_owned()),
            "AWS_BUCKET" => Some("my-bucket".to_owned()),
            "AWS_REGION" => Some("eu-central-1".to_owned()),
            "AWS_ENDPOINT_URL" => Some("https://r2.example.com".to_owned()),
            _ => None,
        })
        .expect("STOKE_STORAGE_DISK=s3 with AWS_BUCKET should succeed");
        assert_eq!(s3_env_cfg.storage.default_disk, "s3");
        assert_eq!(s3_env_cfg.storage.active_local_asset_root(), None);
        assert_eq!(
            s3_env_cfg.storage.disks["s3"].endpoint.as_deref(),
            Some("https://r2.example.com")
        );
        assert_eq!(
            s3_env_cfg.storage.disks["s3"].region.as_deref(),
            Some("eu-central-1")
        );

        // Local disk missing root.
        let missing_root = StokeConfig::load_from_str_with_env(
            "storage:\n  disks:\n    public:\n      driver: local\n",
            no_env(),
        )
        .expect_err("local disk without root must fail");
        assert!(matches!(
            missing_root,
            ConfigError::InvalidField {
                field: "storage.disks[].root",
                ..
            }
        ));

        // S3 disk missing bucket.
        let missing_bucket = StokeConfig::load_from_str_with_env(
            "storage:\n  disks:\n    public:\n      driver: s3\n",
            no_env(),
        )
        .expect_err("s3 disk without bucket must fail");
        assert!(matches!(
            missing_bucket,
            ConfigError::InvalidField {
                field: "storage.disks[].bucket",
                ..
            }
        ));

        // Invalid visibility.
        let bad_vis = StokeConfig::load_from_str_with_env(
            "storage:\n  disks:\n    public:\n      driver: s3\n      bucket: my-assets\n      visibility: internal\n",
            no_env(),
        )
        .expect_err("invalid disk visibility must fail");
        assert!(matches!(
            bad_vis,
            ConfigError::InvalidField {
                field: "storage.disks[].visibility",
                ..
            }
        ));

        // Valid S3 disk with private visibility, KMS encryption, and storage class succeeds.
        let valid_s3 = StokeConfig::load_from_str_with_env(
            "storage:\n  disks:\n    public:\n      driver: s3\n      bucket: my-assets\n      visibility: private\n      server_side_encryption: aws:kms\n      kms_key_id: alias/stoke-media\n      bucket_key_enabled: true\n      storage_class: STANDARD_IA\n",
            no_env(),
        )
        .expect("valid s3 disk should pass");
        assert_eq!(valid_s3.storage.disks["public"].driver, "s3");
        assert_eq!(
            valid_s3.storage.disks["public"]
                .server_side_encryption
                .as_deref(),
            Some("aws:kms")
        );
        assert_eq!(
            valid_s3.storage.disks["public"].kms_key_id.as_deref(),
            Some("alias/stoke-media")
        );
        assert!(valid_s3.storage.disks["public"].bucket_key_enabled);
        assert_eq!(
            valid_s3.storage.disks["public"].storage_class.as_deref(),
            Some("STANDARD_IA")
        );

        // S3 encryption / storage class validation catches invalid or contradictory settings.
        for (bad_s3_yaml, expected_field) in [
            (
                "storage:\n  disks:\n    public:\n      driver: s3\n      bucket: b\n      kms_key_id: alias/k\n",
                "storage.disks[].kms_key_id",
            ),
            (
                "storage:\n  disks:\n    public:\n      driver: s3\n      bucket: b\n      server_side_encryption: AES256\n      kms_key_id: alias/k\n",
                "storage.disks[].kms_key_id",
            ),
            (
                "storage:\n  disks:\n    public:\n      driver: s3\n      bucket: b\n      server_side_encryption: AES256\n      bucket_key_enabled: true\n",
                "storage.disks[].bucket_key_enabled",
            ),
            (
                "storage:\n  disks:\n    public:\n      driver: s3\n      bucket: b\n      server_side_encryption: \"   \"\n",
                "storage.disks[].server_side_encryption",
            ),
            (
                "storage:\n  disks:\n    public:\n      driver: s3\n      bucket: b\n      server_side_encryption: \"AES256\\nX-Bad\"\n",
                "storage.disks[].server_side_encryption",
            ),
            (
                "storage:\n  disks:\n    public:\n      driver: s3\n      bucket: b\n      storage_class: \"STANDARD IA\"\n",
                "storage.disks[].storage_class",
            ),
        ] {
            let err = StokeConfig::load_from_str_with_env(bad_s3_yaml, no_env())
                .expect_err("invalid S3 encryption/storage_class config must fail");
            assert!(
                matches!(err, ConfigError::InvalidField { field, .. } if field == expected_field),
                "expected {expected_field}, got {err:?} for:\n{bad_s3_yaml}"
            );
        }

        // Invalid git branches.
        for bad_branch in [
            "",
            "   ",
            "-main",
            "--upload-pack=x",
            "main..dev",
            "a b",
            "a\nb",
            "a\u{0007}b",
        ] {
            let quoted = serde_json::to_string(bad_branch).expect("valid JSON/YAML scalar");
            let yaml = format!("git:\n  branch: {quoted}\n");
            let err = StokeConfig::load_from_str_with_env(&yaml, no_env())
                .expect_err("invalid git branch must fail");
            assert!(
                matches!(
                    err,
                    ConfigError::InvalidField {
                        field: "git.branch",
                        ..
                    }
                ),
                "unexpected error for git.branch {bad_branch:?}: {err:?}"
            );
        }

        // Media preset exceeding max_width / max_height.
        let too_wide = StokeConfig::load_from_str_with_env(
            "media:\n  max_width: 1000\n  presets:\n    banner:\n      width: 1200\n",
            no_env(),
        )
        .expect_err("preset width > max_width must fail");
        assert!(matches!(
            too_wide,
            ConfigError::InvalidField {
                field: "media.presets[].width",
                ..
            }
        ));

        let too_tall = StokeConfig::load_from_str_with_env(
            "media:\n  max_height: 800\n  presets:\n    banner:\n      height: 900\n",
            no_env(),
        )
        .expect_err("preset height > max_height must fail");
        assert!(matches!(
            too_tall,
            ConfigError::InvalidField {
                field: "media.presets[].height",
                ..
            }
        ));

        // Unsupported media preset format.
        let bad_format = StokeConfig::load_from_str_with_env(
            "media:\n  presets:\n    banner:\n      width: 400\n      format: bmp\n",
            no_env(),
        )
        .expect_err("unsupported preset format must fail");
        assert!(matches!(
            bad_format,
            ConfigError::InvalidField {
                field: "media.presets[].format",
                ..
            }
        ));

        // Invalid MIME entries.
        for bad_mime in [
            "",
            "image",
            "image/",
            "/png",
            "image/png/extra",
            "image/png; q=1",
        ] {
            let yaml = format!("media:\n  allowed_mime_types:\n    - {:?}\n", bad_mime);
            let err = StokeConfig::load_from_str_with_env(&yaml, no_env())
                .expect_err("invalid MIME type must fail");
            assert!(
                matches!(
                    err,
                    ConfigError::InvalidField {
                        field: "media.allowed_mime_types",
                        ..
                    }
                ),
                "unexpected error for MIME {bad_mime:?}: {err:?}"
            );
        }
    }

    #[test]
    fn excludes_svg_from_default_mime_types_while_allowing_explicit_opt_in() {
        let default_cfg = StokeConfig::default();
        assert!(
            !default_cfg
                .media
                .allowed_mime_types
                .iter()
                .any(|m| m == "image/svg+xml"),
            "image/svg+xml must not be in default allowed_mime_types"
        );

        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let config_path = manifest_dir
            .join("..")
            .join("..")
            .join("config")
            .join("stoke.yaml");
        let repo_cfg = StokeConfig::load_from_file_with_env(&config_path, no_env())
            .expect("repo config/stoke.yaml must load");
        assert!(
            !repo_cfg
                .media
                .allowed_mime_types
                .iter()
                .any(|m| m == "image/svg+xml"),
            "config/stoke.yaml must not enable image/svg+xml by default"
        );

        // Explicit opt-in remains valid.
        let opt_in = StokeConfig::load_from_str_with_env(
            "media:\n  allowed_mime_types:\n    - image/jpeg\n    - image/svg+xml\n",
            no_env(),
        )
        .expect("explicit opt-in to image/svg+xml must validate as a valid MIME type");
        assert!(
            opt_in
                .media
                .allowed_mime_types
                .contains(&"image/svg+xml".to_string())
        );
    }

    #[test]
    fn auth_remember_days_defaults_overrides_and_validates_bounds() {
        let default_cfg = StokeConfig::default();
        assert_eq!(default_cfg.auth.remember_days, DEFAULT_AUTH_REMEMBER_DAYS);

        let yaml_cfg =
            StokeConfig::load_from_str_with_env("auth:\n  remember_days: 14\n", no_env())
                .expect("valid auth.remember_days");
        assert_eq!(yaml_cfg.auth.remember_days, 14);

        let env_cfg = StokeConfig::load_from_str_with_env(
            "auth:\n  remember_days: 14\n",
            env_from(&[("STOKE_AUTH_REMEMBER_DAYS", "7")]),
        )
        .expect("env override auth.remember_days");
        assert_eq!(env_cfg.auth.remember_days, 7);

        let zero_err = StokeConfig::load_from_str_with_env("auth:\n  remember_days: 0\n", no_env())
            .unwrap_err();
        assert!(matches!(
            zero_err,
            ConfigError::InvalidField {
                field: "auth.remember_days",
                ..
            }
        ));

        let high_err =
            StokeConfig::load_from_str_with_env("auth:\n  remember_days: 401\n", no_env())
                .unwrap_err();
        assert!(matches!(
            high_err,
            ConfigError::InvalidField {
                field: "auth.remember_days",
                ..
            }
        ));
    }

    #[test]
    fn ai_config_defaults_fail_closed_and_honors_yaml_and_env_overrides() {
        let default_cfg = StokeConfig::default();
        assert!(!default_cfg.ai.enabled);
        assert!(default_cfg.ai.provider.is_none());
        assert!(default_cfg.ai.fallback_providers.is_empty());
        assert_eq!(default_cfg.ai.model_tier, AiModelTier::Balanced);
        assert!(default_cfg.ai.draft_only_policy);
        assert_eq!(default_cfg.ai.max_steps, DEFAULT_AI_MAX_STEPS);
        assert_eq!(
            default_cfg.ai.max_tokens_per_request,
            DEFAULT_AI_MAX_TOKENS_PER_REQUEST
        );
        assert!(default_cfg.ai.daily_token_budget.is_none());
        assert_eq!(default_cfg.ai.rate_limit_rpm, DEFAULT_AI_RATE_LIMIT_RPM);
        assert!(!default_cfg.ai.embeddings.enabled);
        assert_eq!(
            default_cfg.ai.embeddings.dimensions,
            DEFAULT_AI_EMBEDDING_DIMENSIONS
        );
        assert_eq!(
            default_cfg.ai.embeddings.cache_ttl_days,
            DEFAULT_AI_EMBEDDING_CACHE_TTL_DAYS
        );
        assert!(!default_cfg.ai.embeddings.auto_index_on_save);
        assert!(default_cfg.ai.media.alt_text_enabled);
        assert!(!default_cfg.ai.media.image_generation_enabled);
        assert!(!default_cfg.ai.media.audio_narration_enabled);
        assert!(!default_cfg.ai.media.transcription_enabled);
        assert_eq!(
            default_cfg.ai.media.max_attachment_bytes,
            DEFAULT_AI_MAX_ATTACHMENT_BYTES
        );

        let yaml = r#"
ai:
  enabled: true
  provider: anthropic
  fallback_providers:
    - openai
    - gemini
  model_tier: smartest
  draft_only_policy: true
  max_steps: 12
  max_tokens_per_request: 8192
  daily_token_budget: 250000
  rate_limit_rpm: 60
  embeddings:
    enabled: true
    dimensions: 3072
    cache_ttl_days: 14
    auto_index_on_save: true
  media:
    alt_text_enabled: true
    image_generation_enabled: true
    audio_narration_enabled: true
    transcription_enabled: true
    max_attachment_bytes: 5242880
"#;
        let parsed = StokeConfig::load_from_str_with_env(yaml, no_env()).expect("valid ai yaml");
        assert!(parsed.ai.enabled);
        assert_eq!(parsed.ai.provider.as_deref(), Some("anthropic"));
        assert_eq!(
            parsed.ai.fallback_providers,
            vec!["openai".to_string(), "gemini".to_string()]
        );
        assert_eq!(parsed.ai.model_tier, AiModelTier::Smartest);
        assert!(parsed.ai.draft_only_policy);
        assert_eq!(parsed.ai.max_steps, 12);
        assert_eq!(parsed.ai.max_tokens_per_request, 8_192);
        assert_eq!(parsed.ai.daily_token_budget, Some(250_000));
        assert_eq!(parsed.ai.rate_limit_rpm, 60);
        assert!(parsed.ai.embeddings.enabled);
        assert_eq!(parsed.ai.embeddings.dimensions, 3_072);
        assert_eq!(parsed.ai.embeddings.cache_ttl_days, 14);
        assert!(parsed.ai.embeddings.auto_index_on_save);
        assert!(parsed.ai.media.image_generation_enabled);
        assert!(parsed.ai.media.audio_narration_enabled);
        assert!(parsed.ai.media.transcription_enabled);
        assert_eq!(parsed.ai.media.max_attachment_bytes, 5_242_880);

        // Env overrides supersede YAML values.
        let overridden = StokeConfig::load_from_str_with_env(
            yaml,
            env_from(&[
                ("STOKE_AI_ENABLED", "false"),
                ("STOKE_AI_PROVIDER", "openai"),
                ("STOKE_AI_FALLBACK_PROVIDERS", "gemini, ollama"),
                ("STOKE_AI_MODEL_TIER", "cheapest"),
                ("STOKE_AI_DRAFT_ONLY", "false"),
                ("STOKE_AI_MAX_STEPS", "5"),
                ("STOKE_AI_MAX_TOKENS_PER_REQUEST", "2048"),
                ("STOKE_AI_DAILY_TOKEN_BUDGET", "10000"),
                ("STOKE_AI_RATE_LIMIT_RPM", "15"),
                ("STOKE_AI_EMBEDDINGS_ENABLED", "false"),
                ("STOKE_AI_EMBEDDINGS_DIMENSIONS", "768"),
                ("STOKE_AI_EMBEDDINGS_CACHE_TTL_DAYS", "7"),
                ("STOKE_AI_EMBEDDINGS_AUTO_INDEX_ON_SAVE", "false"),
                ("STOKE_AI_ALT_TEXT_ENABLED", "false"),
                ("STOKE_AI_IMAGE_GENERATION_ENABLED", "false"),
                ("STOKE_AI_AUDIO_NARRATION_ENABLED", "false"),
                ("STOKE_AI_TRANSCRIPTION_ENABLED", "false"),
                ("STOKE_AI_MAX_ATTACHMENT_BYTES", "1048576"),
            ]),
        )
        .expect("env overrides valid");
        assert!(!overridden.ai.enabled);
        assert_eq!(overridden.ai.provider.as_deref(), Some("openai"));
        assert_eq!(
            overridden.ai.fallback_providers,
            vec!["gemini".to_string(), "ollama".to_string()]
        );
        assert_eq!(overridden.ai.model_tier, AiModelTier::Cheapest);
        assert!(!overridden.ai.draft_only_policy);
        assert_eq!(overridden.ai.max_steps, 5);
        assert_eq!(overridden.ai.max_tokens_per_request, 2_048);
        assert_eq!(overridden.ai.daily_token_budget, Some(10_000));
        assert_eq!(overridden.ai.rate_limit_rpm, 15);
        assert!(!overridden.ai.embeddings.enabled);
        assert_eq!(overridden.ai.embeddings.dimensions, 768);
        assert_eq!(overridden.ai.embeddings.cache_ttl_days, 7);
        assert!(!overridden.ai.embeddings.auto_index_on_save);
        assert!(!overridden.ai.media.alt_text_enabled);
        assert!(!overridden.ai.media.image_generation_enabled);
        assert!(!overridden.ai.media.audio_narration_enabled);
        assert!(!overridden.ai.media.transcription_enabled);
        assert_eq!(overridden.ai.media.max_attachment_bytes, 1_048_576);

        // Blank STOKE_AI_DAILY_TOKEN_BUDGET / STOKE_AI_PROVIDER clears YAML value.
        let cleared = StokeConfig::load_from_str_with_env(
            yaml,
            env_from(&[
                ("STOKE_AI_PROVIDER", "  "),
                ("STOKE_AI_DAILY_TOKEN_BUDGET", ""),
            ]),
        )
        .expect("blank clears optional fields");
        assert!(cleared.ai.provider.is_none());
        assert!(cleared.ai.daily_token_budget.is_none());

        // Validation catches invalid bounds and reserved names.
        for (bad_yaml, expected_field) in [
            ("ai:\n  max_steps: 0\n", "ai.max_steps"),
            ("ai:\n  max_steps: 26\n", "ai.max_steps"),
            (
                "ai:\n  max_tokens_per_request: 0\n",
                "ai.max_tokens_per_request",
            ),
            ("ai:\n  daily_token_budget: 0\n", "ai.daily_token_budget"),
            ("ai:\n  rate_limit_rpm: 0\n", "ai.rate_limit_rpm"),
            ("ai:\n  provider: stoke-default\n", "ai.provider"),
            ("ai:\n  provider: \"bad provider\"\n", "ai.provider"),
            (
                "ai:\n  fallback_providers:\n    - openai\n    - openai\n",
                "ai.fallback_providers",
            ),
            (
                "ai:\n  fallback_providers:\n    - stoke-default\n",
                "ai.fallback_providers",
            ),
            (
                "ai:\n  embeddings:\n    dimensions: 0\n",
                "ai.embeddings.dimensions",
            ),
            (
                "ai:\n  embeddings:\n    cache_ttl_days: 9999\n",
                "ai.embeddings.cache_ttl_days",
            ),
            (
                "ai:\n  media:\n    max_attachment_bytes: 0\n",
                "ai.media.max_attachment_bytes",
            ),
        ] {
            let err = StokeConfig::load_from_str_with_env(bad_yaml, no_env())
                .expect_err(&format!("expected failure for {expected_field}"));
            assert!(
                matches!(err, ConfigError::InvalidField { field, .. } if field == expected_field),
                "expected InvalidField({expected_field}), got {err:?}"
            );
        }

        let bad_tier =
            StokeConfig::load_from_str_with_env("", env_from(&[("STOKE_AI_MODEL_TIER", "ultra")]))
                .expect_err("invalid tier must fail");
        assert!(matches!(
            bad_tier,
            ConfigError::InvalidEnvOverride {
                var: "STOKE_AI_MODEL_TIER",
                ..
            }
        ));
    }

    #[test]
    fn load_from_file_raw_preserves_placeholders_and_expanding_env_only_skips_stoke_overrides() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("stoke.yaml");
        let yaml = r##"brand:
  name: Raw Brand
  accent_hex: "${BRAND_ACCENT:-#1B1B1F}"
  cp_prefix: /cp
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: "${APP_URL:-http://127.0.0.1:8000}"
    default: true
storage:
  default_disk: s3
  disks:
    s3:
      driver: s3
      bucket: "${S3_BUCKET}"
git:
  commit_template: "content({collection}): {action} {slug} [$${LITERAL}]"
"##;
        std::fs::write(&path, yaml).expect("write stoke.yaml");

        // `load_from_file_raw` preserves placeholders and escaped literals verbatim without
        // expanding env vars or failing format validation on unexpanded `${...}`.
        let raw = StokeConfig::load_from_file_raw(&path).expect("raw load succeeds");
        assert_eq!(raw.brand.accent_hex, "${BRAND_ACCENT:-#1B1B1F}");
        assert_eq!(
            raw.default_site().unwrap().url,
            "${APP_URL:-http://127.0.0.1:8000}"
        );
        assert_eq!(
            raw.storage.disks["s3"].bucket.as_deref(),
            Some("${S3_BUCKET}")
        );
        assert_eq!(
            raw.git.commit_template,
            "content({collection}): {action} {slug} [$${LITERAL}]"
        );

        // `load_from_str_expanding_env_only` expands `${...}` and validates, while ignoring
        // `STOKE_*` overrides so invalid YAML values cannot be masked by env overrides.
        let env = env_from(&[
            ("APP_URL", "https://example.com"),
            ("S3_BUCKET", "my-media-bucket"),
            ("STOKE_BRAND_NAME", "Masked Env Name"),
            ("STOKE_CACHE_ENABLED", "true"),
        ]);
        let expanded = StokeConfig::load_from_str_expanding_env_only(yaml, &env)
            .expect("expand env only succeeds");
        assert_eq!(expanded.brand.name, "Raw Brand");
        assert!(!expanded.cache.enabled);
        assert_eq!(expanded.brand.accent_hex, "#1B1B1F");
        assert_eq!(expanded.default_site().unwrap().url, "https://example.com");
        assert_eq!(
            expanded.storage.disks["s3"].bucket.as_deref(),
            Some("my-media-bucket")
        );
        assert_eq!(
            expanded.git.commit_template,
            "content({collection}): {action} {slug} [${LITERAL}]"
        );

        // Invalid `brand.name` in YAML must fail even when `STOKE_BRAND_NAME` is present.
        let invalid_yaml = yaml.replace("name: Raw Brand", "name: \"\"");
        let err = StokeConfig::load_from_str_expanding_env_only(&invalid_yaml, &env)
            .expect_err("STOKE_BRAND_NAME must not mask empty brand.name");
        assert!(matches!(
            err,
            ConfigError::InvalidField {
                field: "brand.name",
                ..
            }
        ));
    }

    #[test]
    fn git_track_media_defaults_true_supports_yaml_and_env_and_active_local_asset_root() {
        // Default config & YAML omitting `track_media` both default to `true`.
        let defaults = StokeConfig::default();
        assert!(defaults.git.track_media);
        assert_eq!(
            defaults.storage.active_local_asset_root(),
            Some("storage/app/public/assets")
        );

        let from_yaml_omitted = StokeConfig::load_from_str_with_env(
            "git:\n  enabled: true\n  auto_commit: true\n",
            env_from(&[]),
        )
        .expect("parse git config");
        assert!(from_yaml_omitted.git.track_media);

        let from_yaml_false = StokeConfig::load_from_str_with_env(
            "git:\n  enabled: true\n  track_media: false\n",
            env_from(&[]),
        )
        .expect("parse track_media false");
        assert!(!from_yaml_false.git.track_media);

        // `STOKE_GIT_TRACK_MEDIA` overrides YAML cleanly.
        let env_disabled = StokeConfig::load_from_str_with_env(
            "git:\n  track_media: true\n",
            env_from(&[("STOKE_GIT_TRACK_MEDIA", "false")]),
        )
        .expect("env override false");
        assert!(!env_disabled.git.track_media);

        let env_invalid =
            StokeConfig::load_from_str_with_env("", env_from(&[("STOKE_GIT_TRACK_MEDIA", "nope")]))
                .expect_err("invalid bool");
        assert!(matches!(
            env_invalid,
            ConfigError::InvalidEnvOverride {
                var: "STOKE_GIT_TRACK_MEDIA",
                ..
            }
        ));

        // Custom `asset_root` wins over default disk root; explicit custom disk root wins;
        // S3 returns `None`.
        let custom_asset_root = StokeConfig::load_from_str_with_env(
            "storage:\n  asset_root: media/library\n",
            env_from(&[]),
        )
        .expect("custom asset_root");
        assert_eq!(
            custom_asset_root.storage.active_local_asset_root(),
            Some("media/library")
        );
        assert_eq!(
            custom_asset_root.storage.local_disk_root("public"),
            Some("media/library")
        );
        assert_eq!(
            custom_asset_root.storage.active_local_public_url_prefix(),
            Some("/assets".to_owned())
        );

        let custom_disk_root = StokeConfig::load_from_str_with_env(
            r#"
storage:
  default_disk: uploads
  disks:
    uploads:
      driver: local
      root: storage/uploads
      url: /uploads/
"#,
            env_from(&[]),
        )
        .expect("custom disk root");
        assert_eq!(
            custom_disk_root.storage.active_local_asset_root(),
            Some("storage/uploads")
        );
        assert_eq!(
            custom_disk_root.storage.local_disk_root("uploads"),
            Some("storage/uploads")
        );
        assert_eq!(
            custom_disk_root.storage.active_local_public_url_prefix(),
            Some("/uploads".to_owned())
        );

        let private_disk_cfg = StokeConfig::load_from_str_with_env(
            r#"
storage:
  default_disk: private_local
  disks:
    private_local:
      driver: local
      root: storage/private
      url: /private
      visibility: private
"#,
            env_from(&[]),
        )
        .expect("private local disk");
        assert_eq!(
            private_disk_cfg.storage.active_local_asset_root(),
            Some("storage/private")
        );
        assert_eq!(
            private_disk_cfg.storage.active_local_public_url_prefix(),
            None
        );

        let s3_cfg = StokeConfig::load_from_str_with_env(
            r#"
storage:
  default_disk: s3
  disks:
    s3:
      driver: s3
      bucket: my-media
"#,
            env_from(&[]),
        )
        .expect("s3 config");
        assert_eq!(s3_cfg.storage.active_local_asset_root(), None);
        assert_eq!(s3_cfg.storage.local_disk_root("s3"), None);
        assert_eq!(s3_cfg.storage.active_local_public_url_prefix(), None);
    }

    #[test]
    fn git_automation_config_defaults_yaml_env_overrides_and_validation() {
        // Legacy minimal git config remains 100% backward-compatible with safe defaults.
        let legacy = StokeConfig::load_from_str_with_env(
            r#"
git:
  enabled: true
  auto_commit: true
  branch: main
  commit_template: "content({collection}): {action} {slug}"
"#,
            no_env(),
        )
        .expect("legacy git yaml must load cleanly");
        assert!(legacy.git.enabled);
        assert!(legacy.git.auto_commit);
        assert!(!legacy.git.auto_push);
        assert_eq!(legacy.git.remote, "origin");
        assert!(legacy.git.queue.enabled);
        assert_eq!(
            legacy.git.queue.dispatch_delay_seconds,
            DEFAULT_GIT_DISPATCH_DELAY_SECONDS
        );
        assert!(!legacy.git.queue.in_process_fallback);
        assert_eq!(legacy.git.push_mode, GitPushMode::Direct);
        assert_eq!(legacy.git.pr_branch, "stoke/content");
        assert_eq!(legacy.git.pr_branch_prefix, "stoke/");
        assert!(!legacy.git.pr_draft);
        assert_eq!(
            legacy.git.conflict_strategy,
            GitConflictStrategy::RebaseOrFail
        );
        assert!(!legacy.git.commit_ci_skip);
        assert_eq!(legacy.git.auth.method, GitAuthMethod::None);
        assert_eq!(legacy.git.auth.username, "x-access-token");

        // Full YAML config with numeric & string GitHub IDs parses cleanly.
        let full = StokeConfig::load_from_str_with_env(
            r#"
git:
  enabled: true
  branch: production
  remote: upstream
  auto_commit: true
  auto_push: true
  track_media: false
  commit_template: "cms({collection}): {action} {slug}"
  batch_commit_template: "cms: sync {count} files ({summary})"
  queue:
    enabled: true
    dispatch_delay_seconds: 120
    in_process_fallback: true
  push_mode: pull_request
  pr_branch: cms/content
  pr_branch_prefix: cms/
  pr_draft: true
  conflict_strategy: rebase_then_pr
  commit_ci_skip: true
  auth:
    method: github_app
    github_app_id: 987654
    github_installation_id: "12345678"
    github_api_base_url: https://github.example.com/api/v3
    username: x-access-token
    bot_name: "Stoke Publisher"
    bot_email: "stoke-bot@example.com"
    ssh_known_hosts_path: /etc/stoke/known_hosts
"#,
            no_env(),
        )
        .expect("full git automation yaml must parse cleanly");
        assert_eq!(full.git.remote, "upstream");
        assert!(full.git.auto_push);
        assert_eq!(full.git.queue.dispatch_delay_seconds, 120);
        assert!(full.git.queue.in_process_fallback);
        assert_eq!(full.git.push_mode, GitPushMode::PullRequest);
        assert_eq!(full.git.pr_branch, "cms/content");
        assert_eq!(full.git.pr_branch_prefix, "cms/");
        assert!(full.git.pr_draft);
        assert_eq!(
            full.git.conflict_strategy,
            GitConflictStrategy::RebaseThenPr
        );
        assert!(full.git.commit_ci_skip);
        assert_eq!(full.git.auth.method, GitAuthMethod::GithubApp);
        assert_eq!(full.git.auth.github_app_id.as_deref(), Some("987654"));
        assert_eq!(
            full.git.auth.github_installation_id.as_deref(),
            Some("12345678")
        );
        assert_eq!(
            full.git.auth.github_api_base_url.as_deref(),
            Some("https://github.example.com/api/v3")
        );

        // Environment overrides take precedence over YAML.
        let overridden = StokeConfig::load_from_str_with_env(
            "",
            env_from(&[
                ("STOKE_GIT_ENABLED", "true"),
                ("STOKE_GIT_REMOTE", "github"),
                ("STOKE_GIT_AUTO_PUSH", "true"),
                ("STOKE_GIT_QUEUE_ENABLED", "false"),
                ("STOKE_GIT_DISPATCH_DELAY_SECONDS", "30"),
                ("STOKE_GIT_PUSH_MODE", "pull_request"),
                ("STOKE_GIT_PR_DRAFT", "true"),
                ("STOKE_GIT_CONFLICT_STRATEGY", "fail_fast"),
                ("STOKE_GIT_COMMIT_CI_SKIP", "true"),
                ("STOKE_GIT_AUTH_METHOD", "pat"),
                ("STOKE_GIT_GITHUB_APP_ID", "42"),
                ("STOKE_GIT_GITHUB_INSTALLATION_ID", "99"),
                ("STOKE_GIT_USERNAME", "oauth2"),
            ]),
        )
        .expect("env overrides must succeed");
        assert!(overridden.git.enabled);
        assert_eq!(overridden.git.remote, "github");
        assert!(overridden.git.auto_push);
        assert!(!overridden.git.queue.enabled);
        assert_eq!(overridden.git.queue.dispatch_delay_seconds, 30);
        assert_eq!(overridden.git.push_mode, GitPushMode::PullRequest);
        assert!(overridden.git.pr_draft);
        assert_eq!(
            overridden.git.conflict_strategy,
            GitConflictStrategy::FailFast
        );
        assert!(overridden.git.commit_ci_skip);
        assert_eq!(overridden.git.auth.method, GitAuthMethod::Pat);
        assert_eq!(overridden.git.auth.github_app_id.as_deref(), Some("42"));
        assert_eq!(
            overridden.git.auth.github_installation_id.as_deref(),
            Some("99")
        );
        assert_eq!(overridden.git.auth.username, "oauth2");

        // Validation guards reject option injection, invalid refs, excessive delays, and bad URLs.
        for (label, yaml, expected_field) in [
            (
                "dash remote",
                "git:\n  remote: -origin\n",
                "git.remote",
            ),
            (
                "slash remote",
                "git:\n  remote: origin/evil\n",
                "git.remote",
            ),
            (
                "lock branch",
                "git:\n  branch: main.lock\n",
                "git.branch",
            ),
            (
                "reflog branch",
                "git:\n  branch: main@{1}\n",
                "git.branch",
            ),
            (
                "excessive delay",
                "git:\n  queue:\n    dispatch_delay_seconds: 3601\n",
                "git.queue.dispatch_delay_seconds",
            ),
            (
                "bad pr branch",
                "git:\n  pr_branch: -bad\n",
                "git.pr_branch",
            ),
            (
                "pr branch equals target branch in pull_request mode",
                "git:\n  branch: main\n  push_mode: pull_request\n  pr_branch: main\n",
                "git.pr_branch",
            ),
            (
                "bad pr prefix",
                "git:\n  pr_branch_prefix: stoke//bad\n",
                "git.pr_branch_prefix",
            ),
            (
                "non-numeric app id",
                "git:\n  auth:\n    github_app_id: abc\n",
                "git.auth.github_app_id",
            ),
            (
                "http api url",
                "git:\n  auth:\n    github_api_base_url: http://api.github.com\n",
                "git.auth.github_api_base_url",
            ),
            (
                "userinfo api url",
                "git:\n  auth:\n    github_api_base_url: https://user:pass@api.github.com\n",
                "git.auth.github_api_base_url",
            ),
            (
                "username with at-sign",
                "git:\n  auth:\n    username: user@host\n",
                "git.auth.username",
            ),
            (
                "bot email without at",
                "git:\n  auth:\n    bot_email: not-an-email\n",
                "git.auth.bot_email",
            ),
            (
                "known_hosts disabled via none",
                "git:\n  auth:\n    ssh_known_hosts_path: none\n",
                "git.auth.ssh_known_hosts_path",
            ),
            (
                "known_hosts disabled via /dev/null",
                "git:\n  auth:\n    ssh_known_hosts_path: /dev/null\n",
                "git.auth.ssh_known_hosts_path",
            ),
            (
                "known_hosts with double quote",
                "git:\n  auth:\n    ssh_known_hosts_path: '/tmp/bad\"hosts'\n",
                "git.auth.ssh_known_hosts_path",
            ),
        ] {
            let err = StokeConfig::load_from_str_with_env(yaml, no_env())
                .expect_err(&format!("{label} must fail validation"));
            assert!(
                matches!(err, ConfigError::InvalidField { field, .. } if field == expected_field),
                "unexpected error for {label}: {err:?}"
            );
        }

        // Invalid enum env overrides return InvalidEnvOverride.
        let bad_mode =
            StokeConfig::load_from_str_with_env("", env_from(&[("STOKE_GIT_PUSH_MODE", "force")]))
                .expect_err("invalid push mode must fail");
        assert!(matches!(
            bad_mode,
            ConfigError::InvalidEnvOverride {
                var: "STOKE_GIT_PUSH_MODE",
                ..
            }
        ));
    }

    #[test]
    fn site_og_locale_parses_validates_and_falls_back_to_locale() {
        let yaml = r#"
sites:
  - handle: el
    name: Ελληνικά
    locale: el
    og_locale: el_GR
    url_prefix: /
    url: https://syllaboom.example
    default: true
  - handle: en
    name: English
    locale: en
    url_prefix: /en
    url: https://syllaboom.example
    fallback_site: el
"#;
        let cfg = StokeConfig::load_from_str_with_env(yaml, no_env()).unwrap();
        assert_eq!(cfg.sites[0].locale, "el");
        assert_eq!(cfg.sites[0].og_locale.as_deref(), Some("el_GR"));
        assert_eq!(cfg.sites[0].effective_og_locale(), "el_GR");
        assert_eq!(cfg.sites[1].og_locale, None);
        assert_eq!(cfg.sites[1].effective_og_locale(), "en");

        let bad_yaml = r#"
sites:
  - handle: el
    name: Ελληνικά
    locale: el
    og_locale: "el GR"
    url_prefix: /
    url: https://syllaboom.example
    default: true
"#;
        let err = StokeConfig::load_from_str_with_env(bad_yaml, no_env()).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidField {
                field: "sites[].og_locale",
                ..
            }
        ));
    }

    #[test]
    fn git_transport_and_repository_validate_round_trip_and_fail_closed() {
        let yaml = r#"
git:
  enabled: true
  transport: github_api
  repository: fieldnotes/journal
  branch: main
  auth:
    method: github_app
    github_app_id: "12345"
    github_installation_id: "67890"
"#;
        let cfg = StokeConfig::load_from_str_with_env(yaml, no_env())
            .expect("valid github_api config");
        assert_eq!(cfg.git.transport, GitTransport::GithubApi);
        assert_eq!(cfg.git.repository.as_deref(), Some("fieldnotes/journal"));

        // Env overrides work cleanly.
        let env_cfg = StokeConfig::load_from_str_with_env("", |k| match k {
            "STOKE_GIT_ENABLED" => Some("true".to_owned()),
            "STOKE_GIT_TRANSPORT" => Some("github_api".to_owned()),
            "STOKE_GIT_REPOSITORY" => Some("acme/site.web".to_owned()),
            "STOKE_GIT_AUTH_METHOD" => Some("pat".to_owned()),
            _ => None,
        })
        .expect("env overrides should produce valid github_api config");
        assert_eq!(env_cfg.git.transport, GitTransport::GithubApi);
        assert_eq!(env_cfg.git.repository.as_deref(), Some("acme/site.web"));

        // Enabled `github_api` without `repository` fails closed.
        let missing_repo = StokeConfig::load_from_str_with_env(
            "git:\n  enabled: true\n  transport: github_api\n",
            no_env(),
        )
        .expect_err("github_api requires repository when enabled");
        assert!(matches!(
            missing_repo,
            ConfigError::InvalidField {
                field: "git.repository",
                ..
            }
        ));

        // `github_api` + `ssh_deploy_key` fails closed.
        let ssh_err = StokeConfig::load_from_str_with_env(
            "git:\n  enabled: true\n  transport: github_api\n  repository: acme/site\n  auth:\n    method: ssh_deploy_key\n",
            no_env(),
        )
        .expect_err("ssh_deploy_key must be rejected under github_api");
        assert!(matches!(
            ssh_err,
            ConfigError::InvalidField {
                field: "git.auth.method",
                ..
            }
        ));

        // Malformed / injection repository slugs fail closed.
        for bad in [
            "noslash",
            "a/b/c",
            "../evil/repo",
            "owner/..repo",
            "-owner/repo",
            "owner/-repo",
            "https://github.com/owner/repo",
            "user@github.com/owner/repo",
            "owner/repo?foo=1",
            "owner/repo#frag",
            "owner/repo with space",
        ] {
            let err = StokeConfig::load_from_str_with_env(
                &format!("git:\n  repository: \"{bad}\"\n"),
                no_env(),
            )
            .expect_err("malformed repository slug must fail closed");
            assert!(
                matches!(
                    err,
                    ConfigError::InvalidField {
                        field: "git.repository",
                        ..
                    }
                ),
                "unexpected error for {bad:?}: {err:?}"
            );
        }
    }
}
