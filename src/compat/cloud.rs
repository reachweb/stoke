//! Laravel Cloud & environment bridging adapters (`T12.1`).
//!
//! Centralizes all `laravel-rust` environment-to-config bridges (SQLite `DB_DATABASE`,
//! PostgreSQL split `DB_*` variables, S3 / `LaravelCloudDisk` storage topology resolution,
//! private form-upload disk enforcement, and remote media CSP origins) so `src/app.rs`,
//! `src/state.rs`, and `StokeSecurityHeaders` share one single source of truth.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use laravel::config::database::{
    ConnectionConfig as DbConnectionConfig, PostgresOptions, Source as DbSource, SslMode,
};
use laravel::config::filesystems::{DiskConfig, Filesystems, S3Disk};
use laravel::config::{Config, Env};
use laravel::foundation::ServiceProvider;
use stoke_core::config::StokeConfig;
use url::Url;

/// Resolved media asset storage target selected at boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaStorageTarget {
    /// Local host filesystem disk served via `LocalFsDisk` (`storage/app/public/assets` by default).
    Local {
        disk_name: String,
        root_rel: String,
        url_prefix: String,
        is_public: bool,
    },
    /// Remote object storage disk (`LaravelCloudDisk` or `S3Disk`) accessed via `LaravelStorageDisk`.
    Remote {
        disk_name: String,
        driver: String,
        public_url: Option<String>,
        is_public: bool,
    },
}

impl MediaStorageTarget {
    /// Returns the active disk handle name.
    #[must_use]
    pub fn disk_name(&self) -> &str {
        match self {
            Self::Local { disk_name, .. } | Self::Remote { disk_name, .. } => disk_name,
        }
    }

    /// Returns `true` when media lives on a remote object store (Laravel Cloud R2 or S3).
    #[must_use]
    pub const fn is_remote(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }

    /// Returns `true` when the active media disk allows anonymous public reads/transforms.
    #[must_use]
    pub const fn is_public(&self) -> bool {
        match self {
            Self::Local { is_public, .. } | Self::Remote { is_public, .. } => *is_public,
        }
    }
}

/// Resolved storage target for private visitor form file uploads (`storage_mode: private`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivateUploadsTarget {
    /// Local private directory (default `storage/app/private/form-uploads`) using `0o600` files.
    Local { root_rel: String },
    /// Remote private object-storage disk (`LaravelCloudDisk` without `public_url`, or private S3).
    Remote {
        disk_name: String,
        key_prefix: String,
    },
    /// Fail-closed state on ephemeral Laravel Cloud when no private Object Storage bucket is attached.
    UnavailableOnEphemeralCloud,
}

impl PrivateUploadsTarget {
    /// Returns `true` when private form uploads target a remote object store.
    #[must_use]
    pub const fn is_remote(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }
}

/// Unified boot-time storage topology shared by `AppState`, `StokeSecurityHeaders`, and
/// `FormUploadService` (eliminates fragmented storage detection across modules).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedStorageTopology {
    /// Media asset library storage target (`LocalFsDisk` vs `LaravelStorageDisk`).
    pub media: MediaStorageTarget,
    /// Convenience boolean matching `media.is_remote()`.
    pub media_is_remote: bool,
    /// Convenience boolean matching `media.is_public()`.
    pub media_is_public: bool,
    /// Effective raw URL prefix (e.g. `"/assets"` or `"https://cdn.example.com"`).
    pub raw_url_prefix: String,
    /// Validated `http://` / `https://` origins for remote media buckets, wired into CP CSP
    /// `img-src` and `media-src`.
    pub media_csp_origins: Vec<String>,
    /// Private visitor form uploads storage target.
    pub private_uploads: PrivateUploadsTarget,
    /// Convenience boolean matching `private_uploads.is_remote()`.
    pub private_uploads_is_remote: bool,
}

impl ResolvedStorageTopology {
    /// Resolves storage topology solely from [`StokeConfig`] (used by standalone constructors
    /// and unit tests running outside a booted `laravel::Application`).
    #[must_use]
    pub fn from_stoke_config_only(stoke_config: &StokeConfig) -> Self {
        let default_disk = stoke_config.storage.default_disk.clone();
        let active_settings = stoke_config.storage.disks.get(&default_disk);
        let is_public = active_settings.is_none_or(|d| d.visibility.eq_ignore_ascii_case("public"));

        let media = if let Some(local_root_rel) = stoke_config.storage.active_local_asset_root() {
            let url_prefix = active_settings
                .and_then(|d| trim_non_empty(d.url.as_deref()))
                .unwrap_or_else(|| "/assets".to_owned());
            MediaStorageTarget::Local {
                disk_name: default_disk,
                root_rel: local_root_rel.to_owned(),
                url_prefix,
                is_public,
            }
        } else {
            let driver = active_settings
                .map(|d| d.driver.clone())
                .unwrap_or_else(|| "s3".to_owned());
            let public_url = active_settings.and_then(|d| trim_non_empty(d.url.as_deref()));
            MediaStorageTarget::Remote {
                disk_name: default_disk,
                driver,
                public_url,
                is_public,
            }
        };

        let raw_url_prefix = match &media {
            MediaStorageTarget::Local { url_prefix, .. } => url_prefix.clone(),
            MediaStorageTarget::Remote { public_url, .. } => public_url
                .as_deref()
                .map(|u| u.trim_end_matches('/').to_owned())
                .unwrap_or_else(|| "/assets".to_owned()),
        };

        let mut media_csp_origins = Vec::new();
        if let MediaStorageTarget::Remote {
            public_url: Some(ref url),
            ..
        } = media
            && let Some(origin) = extract_clean_csp_origin(url)
        {
            media_csp_origins.push(origin);
        }

        let private_uploads = if let Some(ref priv_disk) = stoke_config.storage.private_uploads_disk
        {
            match stoke_config.storage.disks.get(priv_disk) {
                Some(settings) if settings.driver == "local" => PrivateUploadsTarget::Local {
                    root_rel: trim_non_empty(settings.root.as_deref())
                        .unwrap_or_else(|| "storage/app/private/form-uploads".to_owned()),
                },
                Some(_) | None => PrivateUploadsTarget::Remote {
                    disk_name: priv_disk.clone(),
                    key_prefix: "_private/form-uploads/".to_owned(),
                },
            }
        } else {
            PrivateUploadsTarget::Local {
                root_rel: "storage/app/private/form-uploads".to_owned(),
            }
        };

        let media_is_remote = media.is_remote();
        let media_is_public = media.is_public();
        let private_uploads_is_remote = private_uploads.is_remote();

        Self {
            media,
            media_is_remote,
            media_is_public,
            raw_url_prefix,
            media_csp_origins,
            private_uploads,
            private_uploads_is_remote,
        }
    }

    /// Resolves the full boot-time storage topology by combining `laravel-rust`'s `Config::filesystems`
    /// (including `LARAVEL_CLOUD_DISK_CONFIG` buckets and `S3Disk::from_env`) with `config/stoke.yaml`.
    ///
    /// Fails closed on misconfigured explicit disk overrides (such as pointing
    /// `STOKE_FORMS_UPLOAD_DISK` / `storage.private_uploads_disk` at a public bucket).
    pub fn resolve(
        config: &Config,
        env: &Env,
        stoke_config: &StokeConfig,
    ) -> Result<Self, String> {
        Self::resolve_with_root(&config.app.base_path, config, env, stoke_config)
    }

    /// Resolves the full boot-time storage topology anchored at explicit workspace `root_dir`
    /// (used to verify absolute, relative, and symlinked local private upload root isolation).
    pub fn resolve_with_root(
        root_dir: &Path,
        config: &Config,
        env: &Env,
        stoke_config: &StokeConfig,
    ) -> Result<Self, String> {
        let media = resolve_media_target(config, env, stoke_config)?;
        let private_uploads = resolve_private_uploads_target(config, env, stoke_config)?;

        let has_explicit_private_disk =
            trim_non_empty(env.get::<String>("STOKE_FORMS_UPLOAD_DISK").as_deref())
                .or_else(|| trim_non_empty(stoke_config.storage.private_uploads_disk.as_deref()))
                .is_some();

        // Fail closed: private visitor PII uploads must NEVER share a disk or underlying bucket
        // with a public media target (prevents anonymous `/img/*` or bucket-level exposure), and
        // local private uploads must never live inside `public/` or overlap public local media.
        let mut private_uploads = private_uploads;
        match &private_uploads {
            PrivateUploadsTarget::Remote {
                disk_name: priv_disk_name,
                ..
            } if media.is_public() => {
                let media_disk_name = media.disk_name();
                if priv_disk_name == media_disk_name
                    || disks_share_remote_bucket(
                        config.filesystems.disks.get(media_disk_name),
                        config.filesystems.disks.get(priv_disk_name),
                    )
                {
                    return Err(format!(
                        "private form uploads disk '{priv_disk_name}' cannot share a public media bucket ('{media_disk_name}'); attach a separate private bucket instead"
                    ));
                }
            }
            PrivateUploadsTarget::Local { root_rel: priv_root } => {
                if let Err(err) =
                    validate_local_private_uploads_isolation(root_dir, priv_root, &media)
                {
                    if has_explicit_private_disk {
                        return Err(err);
                    }
                    // When no explicit `private_uploads_disk` was configured and the workspace's
                    // public local media root overlaps the default private uploads folder (e.g.
                    // `root: storage`), fail closed on private form uploads instead of aborting
                    // unrelated sites or exposing PII under the public media root.
                    tracing::warn!(
                        target: "stoke::storage",
                        reason = %err,
                        "disabling private form uploads because public local media overlaps default private uploads root"
                    );
                    private_uploads = PrivateUploadsTarget::UnavailableOnEphemeralCloud;
                }
            }
            _ => {}
        }

        let raw_url_prefix = match &media {
            MediaStorageTarget::Local { url_prefix, .. } => url_prefix.clone(),
            MediaStorageTarget::Remote { public_url, .. } => public_url
                .as_deref()
                .map(|u| u.trim_end_matches('/').to_owned())
                .unwrap_or_else(|| "/assets".to_owned()),
        };

        let mut media_csp_origins = Vec::new();
        let mut push_origin = |raw_url: &str| {
            if let Some(origin) = extract_clean_csp_origin(raw_url)
                && !media_csp_origins.contains(&origin)
            {
                media_csp_origins.push(origin);
            }
        };

        if let MediaStorageTarget::Remote {
            public_url: Some(ref url),
            is_public: true,
            ..
        } = media
        {
            push_origin(url);
        }
        for (disk_name, settings) in &stoke_config.storage.disks {
            if settings.driver != "local" && settings.visibility.eq_ignore_ascii_case("public") {
                if let Some(ref url) = settings.url {
                    push_origin(url);
                } else if settings.driver == "laravel_cloud"
                    && let Some(DiskConfig::LaravelCloud(cloud)) =
                        config.filesystems.disks.get(disk_name)
                    && let Some(ref url) = cloud.public_url
                {
                    push_origin(url);
                }
            }
        }

        let media_is_remote = media.is_remote();
        let media_is_public = media.is_public();
        let private_uploads_is_remote = private_uploads.is_remote();

        Ok(Self {
            media,
            media_is_remote,
            media_is_public,
            raw_url_prefix,
            media_csp_origins,
            private_uploads,
            private_uploads_is_remote,
        })
    }
}

fn resolve_media_target(
    config: &Config,
    env: &Env,
    stoke_config: &StokeConfig,
) -> Result<MediaStorageTarget, String> {
    let default_disk = &stoke_config.storage.default_disk;
    let active_settings = stoke_config.storage.disks.get(default_disk);

    // 1. Explicit non-local disk configured in `config/stoke.yaml` (or via `STOKE_STORAGE_DISK`).
    if let Some(settings) = active_settings
        && settings.driver != "local"
    {
        match settings.driver.as_str() {
            "s3" => {
                let fs_disk = config.filesystems.disks.get(default_disk);
                let fs_public_url = match fs_disk {
                    Some(DiskConfig::S3(s3)) => trim_non_empty(s3.public_url.as_deref()),
                    Some(DiskConfig::LaravelCloud(cloud)) => {
                        trim_non_empty(cloud.public_url.as_deref())
                    }
                    _ => None,
                };
                let public_url = trim_non_empty(settings.url.as_deref()).or(fs_public_url);
                let is_public = settings.visibility.eq_ignore_ascii_case("public");
                return Ok(MediaStorageTarget::Remote {
                    disk_name: default_disk.clone(),
                    driver: "s3".to_owned(),
                    public_url,
                    is_public,
                });
            }
            "laravel_cloud" => {
                let Some(DiskConfig::LaravelCloud(cloud)) = config.filesystems.disks.get(default_disk)
                else {
                    return Err(format!(
                        "storage disk '{default_disk}' has driver 'laravel_cloud', but no matching Laravel Cloud bucket was found in LARAVEL_CLOUD_DISK_CONFIG"
                    ));
                };
                let cloud_public_url = trim_non_empty(cloud.public_url.as_deref());
                let public_url = cloud_public_url
                    .clone()
                    .or_else(|| trim_non_empty(settings.url.as_deref()));
                let is_public =
                    cloud_public_url.is_some() && settings.visibility.eq_ignore_ascii_case("public");
                return Ok(MediaStorageTarget::Remote {
                    disk_name: default_disk.clone(),
                    driver: "laravel_cloud".to_owned(),
                    public_url,
                    is_public,
                });
            }
            other => {
                return Err(format!(
                    "unsupported storage driver '{other}' for default disk '{default_disk}'"
                ));
            }
        }
    }

    // 2. Explicit `STOKE_MEDIA_DISK` override selecting a Laravel Cloud or S3 disk without editing `config/stoke.yaml`.
    if let Some(explicit_media_disk) = trim_non_empty(env.get::<String>("STOKE_MEDIA_DISK").as_deref())
    {
        match config.filesystems.disks.get(&explicit_media_disk) {
            Some(DiskConfig::LaravelCloud(cloud)) => {
                let public_url = trim_non_empty(cloud.public_url.as_deref());
                let is_public = public_url.is_some();
                return Ok(MediaStorageTarget::Remote {
                    disk_name: explicit_media_disk,
                    driver: "laravel_cloud".to_owned(),
                    public_url,
                    is_public,
                });
            }
            Some(DiskConfig::S3(s3)) if !s3.bucket.trim().is_empty() => {
                let is_public = stoke_config
                    .storage
                    .disks
                    .get(&explicit_media_disk)
                    .is_none_or(|d| d.visibility.eq_ignore_ascii_case("public"));
                return Ok(MediaStorageTarget::Remote {
                    disk_name: explicit_media_disk,
                    driver: "s3".to_owned(),
                    public_url: is_public
                        .then(|| trim_non_empty(s3.public_url.as_deref()))
                        .flatten(),
                    is_public,
                });
            }
            _ => {
                return Err(format!(
                    "STOKE_MEDIA_DISK='{explicit_media_disk}' does not match any configured Laravel Cloud or S3 bucket"
                ));
            }
        }
    }

    // 3. Zero-config Laravel Cloud Object Storage auto-detection via `LARAVEL_CLOUD_DISK_CONFIG`.
    let cloud_disks: Vec<(&String, &laravel::config::filesystems::LaravelCloudDisk)> = config
        .filesystems
        .disks
        .iter()
        .filter_map(|(name, cfg)| match cfg {
            DiskConfig::LaravelCloud(cloud) => Some((name, cloud)),
            _ => None,
        })
        .collect();

    if !cloud_disks.is_empty() {
        let selected = cloud_disks
            .iter()
            .find(|(name, cloud)| {
                name.as_str() == config.filesystems.default
                    && trim_non_empty(cloud.public_url.as_deref()).is_some()
            })
            .or_else(|| {
                cloud_disks
                    .iter()
                    .find(|(_, cloud)| trim_non_empty(cloud.public_url.as_deref()).is_some())
            })
            .or_else(|| {
                cloud_disks
                    .iter()
                    .find(|(name, _)| name.as_str() == config.filesystems.default)
            })
            .or_else(|| cloud_disks.first());

        if let Some((disk_name, cloud)) = selected {
            let public_url = trim_non_empty(cloud.public_url.as_deref());
            let is_public = public_url.is_some();
            return Ok(MediaStorageTarget::Remote {
                disk_name: (*disk_name).clone(),
                driver: "laravel_cloud".to_owned(),
                public_url,
                is_public,
            });
        }
    }

    // 4. Ambient `FILESYSTEM_DISK=s3` with `AWS_BUCKET` set.
    if config.filesystems.default == "s3"
        && let Some(DiskConfig::S3(s3)) = config.filesystems.disks.get("s3")
        && !s3.bucket.trim().is_empty()
    {
        let is_public = stoke_config
            .storage
            .disks
            .get("s3")
            .is_none_or(|d| d.visibility.eq_ignore_ascii_case("public"));
        return Ok(MediaStorageTarget::Remote {
            disk_name: "s3".to_owned(),
            driver: "s3".to_owned(),
            public_url: is_public
                .then(|| trim_non_empty(s3.public_url.as_deref()))
                .flatten(),
            is_public,
        });
    }

    // 5. Local filesystem fallback (`storage/app/public/assets`).
    let local_root_rel = stoke_config
        .storage
        .active_local_asset_root()
        .unwrap_or("storage/app/public/assets")
        .to_owned();
    let url_prefix = active_settings
        .and_then(|d| trim_non_empty(d.url.as_deref()))
        .unwrap_or_else(|| "/assets".to_owned());
    let is_public = active_settings.is_none_or(|d| d.visibility.eq_ignore_ascii_case("public"));
    Ok(MediaStorageTarget::Local {
        disk_name: default_disk.clone(),
        root_rel: local_root_rel,
        url_prefix,
        is_public,
    })
}

fn resolve_private_uploads_target(
    config: &Config,
    env: &Env,
    stoke_config: &StokeConfig,
) -> Result<PrivateUploadsTarget, String> {
    const PRIVATE_UPLOAD_PREFIX: &str = "_private/form-uploads/";

    let explicit_disk = trim_non_empty(env.get::<String>("STOKE_FORMS_UPLOAD_DISK").as_deref())
        .or_else(|| trim_non_empty(stoke_config.storage.private_uploads_disk.as_deref()));

    // 1. Explicit private uploads disk override — fail closed if missing or public!
    if let Some(disk_name) = explicit_disk {
        let yaml_disk = stoke_config.storage.disks.get(&disk_name);
        let fs_disk = config.filesystems.disks.get(&disk_name);

        if yaml_disk.is_none() && fs_disk.is_none() {
            return Err(format!(
                "private form uploads disk '{disk_name}' is not defined in storage.disks or Laravel filesystems"
            ));
        }

        if let Some(settings) = yaml_disk
            && !settings.visibility.eq_ignore_ascii_case("private")
        {
            return Err(format!(
                "private form uploads disk '{disk_name}' has visibility '{}'; private visitor uploads require visibility 'private'",
                settings.visibility
            ));
        }

        match fs_disk {
            Some(DiskConfig::LaravelCloud(cloud)) => {
                if trim_non_empty(cloud.public_url.as_deref()).is_some() {
                    return Err(format!(
                        "private form uploads disk '{disk_name}' is a public Laravel Cloud bucket (public_url is set); attach a private Object Storage bucket instead"
                    ));
                }
                return Ok(PrivateUploadsTarget::Remote {
                    disk_name,
                    key_prefix: PRIVATE_UPLOAD_PREFIX.to_owned(),
                });
            }
            Some(DiskConfig::S3(s3)) => {
                if s3.bucket.trim().is_empty() {
                    return Err(format!(
                        "private form uploads S3 disk '{disk_name}' has no bucket configured"
                    ));
                }
                if trim_non_empty(s3.public_url.as_deref()).is_some() {
                    return Err(format!(
                        "private form uploads disk '{disk_name}' configures a public_url; private visitor uploads require a private bucket without a public URL"
                    ));
                }
                if yaml_disk.is_some_and(|d| d.url.as_deref().is_some_and(|u| !u.trim().is_empty()))
                {
                    return Err(format!(
                        "private form uploads disk '{disk_name}' configures a public url; private visitor uploads require a private bucket"
                    ));
                }
                return Ok(PrivateUploadsTarget::Remote {
                    disk_name,
                    key_prefix: PRIVATE_UPLOAD_PREFIX.to_owned(),
                });
            }
            Some(DiskConfig::Local(local)) => {
                if local.public {
                    return Err(format!(
                        "private form uploads disk '{disk_name}' is a public local disk; private visitor uploads require a private disk"
                    ));
                }
                if config.app.laravel_cloud {
                    return Err(format!(
                        "private form uploads disk '{disk_name}' uses ephemeral local storage on Laravel Cloud; attach a private Object Storage bucket instead"
                    ));
                }
                let root_rel = yaml_disk
                    .and_then(|d| trim_non_empty(d.root.as_deref()))
                    .unwrap_or_else(|| local.root.to_string_lossy().into_owned());
                return Ok(PrivateUploadsTarget::Local { root_rel });
            }
            Some(DiskConfig::ReadThrough(_)) => {
                return Err(format!(
                    "private form uploads disk '{disk_name}' uses read-through storage which is not permitted for private PII uploads"
                ));
            }
            None => {
                // Defined solely in `stoke_config.storage.disks` (already checked `visibility == "private"` above).
                let settings = yaml_disk.expect("checked yaml_disk.is_some() || fs_disk.is_some()");
                if settings.driver == "local" {
                    if config.app.laravel_cloud {
                        return Err(format!(
                            "private form uploads disk '{disk_name}' uses ephemeral local storage on Laravel Cloud; attach a private Object Storage bucket instead"
                        ));
                    }
                    let root_rel = trim_non_empty(settings.root.as_deref())
                        .unwrap_or_else(|| "storage/app/private/form-uploads".to_owned());
                    return Ok(PrivateUploadsTarget::Local { root_rel });
                }
                return Err(format!(
                    "private form uploads remote disk '{disk_name}' is not registered in Laravel filesystems"
                ));
            }
        }
    }

    // 2. Auto-detect a private Laravel Cloud Object Storage bucket (`public_url` unset/blank).
    let mut private_cloud_disk = config
        .filesystems
        .disks
        .iter()
        .filter_map(|(name, cfg)| match cfg {
            DiskConfig::LaravelCloud(cloud)
                if trim_non_empty(cloud.public_url.as_deref()).is_none() =>
            {
                Some(name)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    private_cloud_disk.sort();

    if !private_cloud_disk.is_empty() {
        let selected = private_cloud_disk
            .iter()
            .copied()
            .find(|name| name.as_str() == config.filesystems.default)
            .unwrap_or(private_cloud_disk[0]);
        return Ok(PrivateUploadsTarget::Remote {
            disk_name: selected.clone(),
            key_prefix: PRIVATE_UPLOAD_PREFIX.to_owned(),
        });
    }

    // 3. Non-cloud environments default to private local disk (`0o600` permissions).
    if !config.app.laravel_cloud {
        return Ok(PrivateUploadsTarget::Local {
            root_rel: "storage/app/private/form-uploads".to_owned(),
        });
    }

    // 4. Ephemeral Laravel Cloud with no private bucket attached: fail closed at upload time
    //    (never leak PII into a public bucket or ephemeral pod filesystem).
    Ok(PrivateUploadsTarget::UnavailableOnEphemeralCloud)
}

/// Extracts a safe `http://host[:port]` or `https://host[:port]` CSP origin from a configured
/// media base URL (allowing a path prefix such as `https://cdn.example.com/media` while rejecting
/// credentials, query strings, fragments, whitespace, and CSP delimiter characters).
#[must_use]
pub fn extract_clean_csp_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | ',' | '\'' | '"'))
    {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme();
    if !matches!(scheme, "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    if host.contains('*') || !host.is_ascii() {
        return None;
    }
    let default_port = if scheme == "https" { 443 } else { 80 };
    let origin = match parsed.port() {
        Some(port) if port != default_port => format!("{scheme}://{host}:{port}"),
        _ => format!("{scheme}://{host}"),
    };
    if origin
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | ',' | '\'' | '"'))
    {
        return None;
    }
    Some(origin)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NormalizedS3Endpoint {
    /// Standard AWS S3 endpoint (`None` or `https://s3[.<region>].amazonaws.com[/...]`).
    AwsDefault,
    /// Normalized custom S3-compatible endpoint (`scheme://host[:non_default_port][/path]`).
    Custom(String),
}

fn normalize_s3_endpoint(raw: Option<&str>) -> NormalizedS3Endpoint {
    let Some(trimmed) = trim_non_empty(raw) else {
        return NormalizedS3Endpoint::AwsDefault;
    };
    if let Ok(parsed) = Url::parse(&trimmed)
        && let Some(host) = parsed.host_str()
    {
        let scheme = parsed.scheme().to_ascii_lowercase();
        let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "https" => Some(443),
            "http" => Some(80),
            _ => None,
        };
        let port_suffix = match parsed.port() {
            Some(p) if Some(p) != default_port => format!(":{p}"),
            _ => String::new(),
        };
        let path = parsed.path().trim_end_matches('/');
        if port_suffix.is_empty()
            && path.is_empty()
            && (host_lower == "s3.amazonaws.com"
                || (host_lower.starts_with("s3.") && host_lower.ends_with(".amazonaws.com"))
                || (host_lower.starts_with("s3-") && host_lower.ends_with(".amazonaws.com"))
                || host_lower.contains(".s3.") && host_lower.ends_with(".amazonaws.com"))
        {
            return NormalizedS3Endpoint::AwsDefault;
        }
        return NormalizedS3Endpoint::Custom(format!("{scheme}://{host_lower}{port_suffix}{path}"));
    }
    NormalizedS3Endpoint::Custom(trimmed.trim_end_matches('/').to_ascii_lowercase())
}

fn reject_invalid_private_root_syntax(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err(format!("invalid local storage root '{raw}'"));
    }
    let slash_norm = trimmed.replace('\\', "/");
    if slash_norm.split('/').any(|seg| seg == "..") {
        return Err(format!(
            "local private form uploads root '{raw}' must not contain '..' path traversal"
        ));
    }
    if Path::new(trimmed)
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!(
            "local private form uploads root '{raw}' must not contain '..' path traversal"
        ));
    }
    Ok(())
}

/// Resolves `raw` relative to `base_dir`, collapsing `.`/`..` lexically and canonicalizing the
/// longest existing ancestor so symlinks are followed even when leaf directories do not yet exist.
fn resolve_canonical_or_lexical(base_dir: &Path, raw: &str) -> PathBuf {
    let abs_base = if base_dir.as_os_str().is_empty() {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else if base_dir.is_absolute() {
        base_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(base_dir)
    };

    let candidate = Path::new(raw.trim());
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        abs_base.join(candidate)
    };

    // Collapse `.` and `..` lexically first so ancestor canonicalization handles `..` in
    // non-private media roots cleanly too.
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }

    // Walk up to the longest existing ancestor and canonicalize it (following any symlinks),
    // then re-append the non-existent tail components.
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = normalized.as_path();
    while !cursor.exists() {
        let Some(name) = cursor.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            break;
        };
        cursor = parent;
    }

    let mut resolved = std::fs::canonicalize(cursor).unwrap_or_else(|_| cursor.to_path_buf());
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    resolved
}

fn normalized_path_tokens(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|comp| match comp {
            std::path::Component::Prefix(p) => {
                Some(p.as_os_str().to_string_lossy().to_ascii_lowercase())
            }
            std::path::Component::RootDir => Some("/".to_owned()),
            std::path::Component::Normal(seg) => {
                Some(seg.to_string_lossy().to_ascii_lowercase())
            }
            std::path::Component::CurDir | std::path::Component::ParentDir => None,
        })
        .collect()
}

fn canonical_paths_overlap(a: &Path, b: &Path) -> bool {
    let ta = normalized_path_tokens(a);
    let tb = normalized_path_tokens(b);
    let min_len = ta.len().min(tb.len());
    // Require at least one normal segment beyond a root `/` token unless both paths are identical.
    min_len > 0 && ta[..min_len] == tb[..min_len] && (min_len > 1 || ta.len() == tb.len())
}

fn validate_local_private_uploads_isolation(
    root_dir: &Path,
    priv_root: &str,
    media: &MediaStorageTarget,
) -> Result<(), String> {
    reject_invalid_private_root_syntax(priv_root)?;

    let resolved_workspace = resolve_canonical_or_lexical(root_dir, ".");
    let resolved_priv = resolve_canonical_or_lexical(root_dir, priv_root);
    if normalized_path_tokens(&resolved_priv) == normalized_path_tokens(&resolved_workspace) {
        return Err(format!(
            "local private form uploads root '{priv_root}' cannot be the workspace root"
        ));
    }

    let resolved_public = resolve_canonical_or_lexical(root_dir, "public");
    if canonical_paths_overlap(&resolved_priv, &resolved_public) {
        return Err(format!(
            "private form uploads root '{priv_root}' cannot reside inside or overlap 'public/' (which is served anonymously)"
        ));
    }

    if let MediaStorageTarget::Local {
        root_rel: media_root,
        is_public: true,
        ..
    } = media
    {
        let resolved_media = resolve_canonical_or_lexical(root_dir, media_root);
        if canonical_paths_overlap(&resolved_priv, &resolved_media) {
            return Err(format!(
                "private form uploads root '{priv_root}' cannot overlap public local media root '{media_root}'"
            ));
        }
    }

    Ok(())
}

fn disks_share_remote_bucket(a: Option<&DiskConfig>, b: Option<&DiskConfig>) -> bool {
    let bucket_and_endpoint = |cfg: &DiskConfig| -> Option<(String, NormalizedS3Endpoint)> {
        match cfg {
            DiskConfig::S3(s3) => Some((
                s3.bucket.trim().to_owned(),
                normalize_s3_endpoint(s3.endpoint.as_deref()),
            )),
            DiskConfig::LaravelCloud(cloud) => Some((
                cloud.bucket.trim().to_owned(),
                normalize_s3_endpoint(Some(cloud.endpoint.as_str())),
            )),
            _ => None,
        }
    };
    let (Some(a), Some(b)) = (a.and_then(bucket_and_endpoint), b.and_then(bucket_and_endpoint))
    else {
        return false;
    };
    !a.0.is_empty() && a.0 == b.0 && a.1 == b.1
}

/// Resolves the full storage topology (plus the synthesized [`Filesystems`] config)
/// for standalone CLI `--path <DIR>` workspaces using an already-isolated workspace environment
/// map (target `<DIR>/.env` overlaid with true inherited process env, excluding host CWD `.env`).
pub fn resolve_workspace_storage_config(
    root_dir: &Path,
    merged_env: &HashMap<String, String>,
    stoke_config: &StokeConfig,
) -> Result<(ResolvedStorageTopology, Filesystems, bool), String> {
    let env = Env::from_iter(merged_env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let mut config = Config::from_env(&env);
    config.app.base_path = root_dir.to_path_buf();
    sync_stoke_disks_to_laravel_filesystems(&mut config, &env, stoke_config);
    let topology =
        ResolvedStorageTopology::resolve_with_root(root_dir, &config, &env, stoke_config)?;
    Ok((topology, config.filesystems, config.app.laravel_cloud))
}

struct IsolatedStorageProvider {
    root: PathBuf,
    filesystems: Filesystems,
}

impl ServiceProvider for IsolatedStorageProvider {
    fn config(&self, config: &mut Config, _env: &Env) {
        config.app.base_path = self.root.clone();
        config.app.env = laravel::config::app::Environment::Local;
        config.database.connections.clear();
        config.filesystems = self.filesystems.clone();
    }
}

/// Builds a lightweight isolated [`laravel::context::Context`] configured strictly with an
/// external `--path <DIR>` workspace's `filesystems` (and zero host DB pools or host `.env`
/// drivers like custom `MAIL_MAILER=smtp`) so remote storage CLI commands targeting another
/// workspace never resolve disks against host CWD's buckets or panic on host `.env` settings.
pub async fn build_isolated_storage_context(
    root: &Path,
    filesystems: Filesystems,
) -> Option<laravel::context::Context> {
    let provider = IsolatedStorageProvider {
        root: root.to_path_buf(),
        filesystems,
    };
    let app = laravel::Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "local")]))
        .with_providers(move |providers| {
            providers.add(provider);
        })
        .try_create()
        .ok()?;
    app.scope(async || laravel::context::Context::current()).await
}

pub(crate) fn trim_non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

fn is_private_in_memory_sqlite(source: &DbSource) -> bool {
    match source {
        DbSource::Sqlite(opts) => opts.in_memory && !opts.shared_cache,
        DbSource::Url(raw) => {
            let trimmed = raw.trim();
            let lower = trimmed.to_ascii_lowercase();
            let (base, query) = lower.split_once('?').unwrap_or((lower.as_str(), ""));
            let query_pairs: Vec<&str> = query.split('&').map(str::trim).collect();
            let is_memory = matches!(
                base,
                "sqlite::memory:" | "sqlite://:memory:" | "sqlite:file::memory:" | ":memory:"
            ) || (base.starts_with("sqlite:") && query_pairs.contains(&"mode=memory"));
            let shared_cache = query_pairs.contains(&"cache=shared");
            is_memory && !shared_cache
        }
        _ => false,
    }
}

fn clamp_private_in_memory_sqlite_pools(config: &mut Config) {
    for conn in config.database.connections.values_mut() {
        if is_private_in_memory_sqlite(&conn.source) && conn.max_connections > 1 {
            conn.max_connections = 1;
        }
    }
}

/// Bridges Laravel-style `DB_CONNECTION=sqlite` + `DB_DATABASE=storage/stoke.sqlite` `.env`
/// configuration into `laravel-rust`'s `Config::database` when `DATABASE_URL` is not explicitly set,
/// and clamps `max_connections = 1` on private in-memory SQLite pools so concurrent checkouts
/// never open a second empty database.
pub fn ensure_sqlite_connection_from_db_database(
    config: &mut Config,
    env: &Env,
    root_dir: &Path,
) -> Option<PathBuf> {
    clamp_private_in_memory_sqlite_pools(config);

    if config.database.default != "sqlite" || config.database.connections.contains_key("sqlite") {
        return None;
    }

    let db_database = env
        .get::<String>("DB_DATABASE")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())?;

    if db_database == ":memory:" {
        let mut conn = DbConnectionConfig::new("sqlite::memory:");
        conn.max_connections = 1;
        config.database.add_connection("sqlite", conn);
        return None;
    }

    if db_database.starts_with("sqlite:") {
        config
            .database
            .add_connection("sqlite", DbConnectionConfig::new(db_database));
        clamp_private_in_memory_sqlite_pools(config);
        return None;
    }

    let resolved = if Path::new(&db_database).is_absolute() {
        PathBuf::from(&db_database)
    } else {
        root_dir.join(&db_database)
    };
    let parent_dir = resolved.parent().map(Path::to_path_buf);
    let url = if db_database.contains('?') {
        format!("sqlite://{}", resolved.display())
    } else {
        format!("sqlite://{}?mode=rwc", resolved.display())
    };
    config
        .database
        .add_connection("sqlite", DbConnectionConfig::new(url));
    parent_dir
}

fn parse_postgres_ssl_mode(raw: &str) -> Result<SslMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "disable" => Ok(SslMode::Disable),
        "prefer" => Ok(SslMode::Prefer),
        "require" => Ok(SslMode::Require),
        "verify-ca" | "verify_ca" => Ok(SslMode::VerifyCa),
        "verify-full" | "verify_full" => Ok(SslMode::VerifyFull),
        other => Err(format!(
            "invalid DB_SSLMODE '{other}' (expected disable, prefer, require, verify-ca, or verify-full)"
        )),
    }
}

/// Bridges Laravel / Laravel Cloud split PostgreSQL environment variables (`DB_CONNECTION=pgsql`
/// or `postgres` with `DB_HOST`, `DB_PORT`, `DB_DATABASE`, `DB_USERNAME`, `DB_PASSWORD`,
/// `DB_SSLMODE`, and `STOKE_DB_STATEMENT_CACHE_CAPACITY` / `DB_STATEMENT_CACHE_CAPACITY`) into
/// `laravel-rust`'s `Config::database` whenever `DATABASE_URL` did not already define the default
/// connection.
///
/// Explicit `DATABASE_URL` always takes precedence over split `DB_*` variables.
pub fn ensure_postgres_connection_from_db_vars(
    config: &mut Config,
    env: &Env,
) -> Result<(), String> {
    let default_name = config.database.default.clone();
    if !matches!(default_name.as_str(), "postgres" | "pgsql") {
        return Ok(());
    }

    let statement_cache_capacity = match trim_non_empty(
        env.get::<String>("STOKE_DB_STATEMENT_CACHE_CAPACITY")
            .or_else(|| env.get::<String>("DB_STATEMENT_CACHE_CAPACITY"))
            .as_deref(),
    ) {
        Some(raw) => {
            let parsed = raw.parse::<usize>().map_err(|_| {
                format!(
                    "invalid DB_STATEMENT_CACHE_CAPACITY / STOKE_DB_STATEMENT_CACHE_CAPACITY '{raw}' (expected non-negative integer)"
                )
            })?;
            Some(parsed)
        }
        None => None,
    };

    // If `DATABASE_URL` (or an explicit custom connection) already registered the default
    // connection, honor it without clobbering (applying `statement_cache_capacity` to both typed
    // `PostgresOptions` and `postgres://` / `postgresql://` URL connections).
    if let Some(existing) = config.database.connections.get_mut(&default_name) {
        if let Some(cap) = statement_cache_capacity {
            match existing.source {
                DbSource::Postgres(ref mut pg_opts) => {
                    pg_opts.statement_cache_capacity = cap;
                }
                DbSource::Url(ref mut raw_url) => {
                    if let Ok(mut parsed) = Url::parse(raw_url.trim())
                        && matches!(parsed.scheme(), "postgres" | "postgresql")
                    {
                        let kept_pairs: Vec<(String, String)> = parsed
                            .query_pairs()
                            .filter(|(k, _)| !k.eq_ignore_ascii_case("statement_cache_capacity"))
                            .map(|(k, v)| (k.into_owned(), v.into_owned()))
                            .collect();
                        {
                            let mut qp = parsed.query_pairs_mut();
                            qp.clear();
                            for (k, v) in kept_pairs {
                                qp.append_pair(&k, &v);
                            }
                            qp.append_pair("statement_cache_capacity", &cap.to_string());
                        }
                        *raw_url = parsed.to_string();
                    }
                }
                _ => {}
            }
        }
        return Ok(());
    }

    let Some(host) = trim_non_empty(env.get::<String>("DB_HOST").as_deref()) else {
        return Ok(());
    };

    let port = match trim_non_empty(env.get::<String>("DB_PORT").as_deref()) {
        Some(raw) => {
            let parsed = raw.parse::<u16>().map_err(|_| {
                format!("invalid DB_PORT '{raw}' (expected TCP port 1..=65535)")
            })?;
            if parsed == 0 {
                return Err("invalid DB_PORT '0' (expected TCP port 1..=65535)".to_owned());
            }
            parsed
        }
        None => 5432,
    };

    let root_cert = trim_non_empty(env.get::<String>("DB_SSLROOTCERT").as_deref());
    let root_cert_is_system = root_cert
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case("system"));

    let ssl_mode = match trim_non_empty(env.get::<String>("DB_SSLMODE").as_deref()) {
        Some(raw) => {
            let parsed = parse_postgres_ssl_mode(&raw)?;
            if root_cert_is_system && parsed != SslMode::VerifyFull {
                return Err(
                    "DB_SSLROOTCERT=system requires DB_SSLMODE=verify-full".to_owned()
                );
            }
            parsed
        }
        None if root_cert.is_some() => SslMode::VerifyFull,
        None if config.app.laravel_cloud => SslMode::Require,
        None => SslMode::Prefer,
    };

    let mut opts = PostgresOptions::new().port(port).ssl_mode(ssl_mode);
    if host.starts_with('/') {
        opts = opts.socket(host);
    } else {
        let clean_host = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(&host)
            .to_owned();
        opts = opts.host(clean_host);
    }

    if let Some(username) = trim_non_empty(env.get::<String>("DB_USERNAME").as_deref()) {
        opts = opts.username(username);
    }
    if let Some(password) = env.get::<String>("DB_PASSWORD").filter(|p| !p.is_empty()) {
        opts = opts.password(password);
    }
    if let Some(database) = trim_non_empty(env.get::<String>("DB_DATABASE").as_deref()) {
        opts = opts.database(database);
    }
    if let Some(cert) = root_cert
        && !root_cert_is_system
    {
        opts = opts.ssl_root_cert(cert);
    }
    if let Some(app_name) = trim_non_empty(env.get::<String>("DB_APPLICATION_NAME").as_deref()) {
        opts = opts.application_name(app_name);
    }
    if let Some(cap) = statement_cache_capacity {
        opts = opts.statement_cache_capacity(cap);
    }

    config
        .database
        .add_connection(default_name, DbConnectionConfig::postgres(opts));
    config.database.apply_env(env);
    Ok(())
}

/// Registers any S3 disks declared in `config/stoke.yaml` into `laravel-rust`'s
/// `Config::filesystems`, delegating ambient `AWS_*` defaults and credentials to
/// [`S3Disk::from_env`] (plus `AWS_REGION` and `AWS_ENDPOINT_URL` fallbacks) and overlaying
/// per-disk settings (`bucket`, `region`, `prefix`, `endpoint`, `path_style`, `public_url`,
/// `connect_timeout`, `timeout`, `server_side_encryption`, `kms_key_id`, `bucket_key_enabled`,
/// `storage_class`).
pub fn sync_stoke_disks_to_laravel_filesystems(
    config: &mut Config,
    env: &Env,
    stoke_config: &StokeConfig,
) {
    let mut env_base = S3Disk::from_env(env);
    let fallback_region = trim_non_empty(env.get::<String>("AWS_DEFAULT_REGION").as_deref())
        .or_else(|| trim_non_empty(env.get::<String>("AWS_REGION").as_deref()))
        .unwrap_or_else(|| "us-east-1".to_owned());
    env_base.region = fallback_region;
    env_base.prefix = env_base.prefix.trim().to_owned();
    env_base.endpoint = trim_non_empty(env_base.endpoint.as_deref())
        .or_else(|| trim_non_empty(env.get::<String>("AWS_ENDPOINT_URL").as_deref()));
    env_base.public_url = trim_non_empty(env_base.public_url.as_deref());
    if let Some(creds) = env_base.credentials.as_mut() {
        if creds.access_key.trim().is_empty() || creds.secret_key.trim().is_empty() {
            env_base.credentials = None;
        } else {
            creds.session_token = trim_non_empty(creds.session_token.as_deref());
        }
    }

    // Apply `AWS_REGION` / `AWS_ENDPOINT_URL` fallbacks and blank-credential cleanup to the
    // ambient `s3` disk as well, without clobbering a Laravel Cloud bucket that replaced `s3`.
    if let Some(DiskConfig::S3(ambient_s3)) = config.filesystems.disks.get_mut("s3") {
        if trim_non_empty(env.get::<String>("AWS_DEFAULT_REGION").as_deref()).is_none()
            && let Some(region) = trim_non_empty(env.get::<String>("AWS_REGION").as_deref())
        {
            ambient_s3.region = region;
        }
        if ambient_s3.endpoint.is_none()
            && let Some(endpoint) = trim_non_empty(env.get::<String>("AWS_ENDPOINT_URL").as_deref())
        {
            ambient_s3.endpoint = Some(endpoint);
        }
        if let Some(creds) = ambient_s3.credentials.as_mut() {
            if creds.access_key.trim().is_empty() || creds.secret_key.trim().is_empty() {
                ambient_s3.credentials = None;
            } else {
                creds.session_token = trim_non_empty(creds.session_token.as_deref());
            }
        }
    }

    let env_connect_timeout_ms = env
        .get::<u64>("AWS_CONNECT_TIMEOUT_MS")
        .or_else(|| env.get::<u64>("STOKE_S3_CONNECT_TIMEOUT_MS"))
        .filter(|&ms| ms > 0);
    let env_timeout_ms = env
        .get::<u64>("AWS_TIMEOUT_MS")
        .or_else(|| env.get::<u64>("STOKE_S3_TIMEOUT_MS"))
        .filter(|&ms| ms > 0);

    for (disk_name, settings) in &stoke_config.storage.disks {
        if settings.driver != "s3" {
            continue;
        }
        let Some(bucket) = trim_non_empty(settings.bucket.as_deref()) else {
            continue;
        };

        let mut s3 = env_base.clone();
        // Prevent ambient `AWS_URL` / `AWS_PREFIX` from bleeding onto separately named S3 buckets
        // or onto `visibility: private` S3 disks.
        if disk_name != "s3" {
            s3.public_url = None;
            s3.prefix = String::new();
        }
        if settings.visibility.eq_ignore_ascii_case("private") {
            s3.public_url = None;
        }
        s3.bucket = bucket;
        if let Some(region) = trim_non_empty(settings.region.as_deref()) {
            s3.region = region;
        }
        if let Some(prefix) = trim_non_empty(settings.prefix.as_deref()) {
            s3 = s3.prefix(prefix);
        }
        if let Some(endpoint) = trim_non_empty(settings.endpoint.as_deref()) {
            s3 = s3.endpoint(endpoint);
        }
        if settings.path_style {
            s3 = s3.path_style();
        }
        if let Some(public_url) = trim_non_empty(settings.url.as_deref()) {
            s3 = s3.public_url(public_url);
        }

        const MAX_S3_TIMEOUT_MS: u64 = 3_600_000;

        if let Some(ms) = settings
            .connect_timeout_ms
            .or(env_connect_timeout_ms)
            .filter(|&ms| ms > 0)
        {
            s3.connect_timeout = Some(Duration::from_millis(ms.min(MAX_S3_TIMEOUT_MS)).into());
        }

        if let Some(ms) = settings.timeout_ms.or(env_timeout_ms).filter(|&ms| ms > 0) {
            s3.timeout = Some(Duration::from_millis(ms.min(MAX_S3_TIMEOUT_MS)).into());
        }

        if let Some(sse) = trim_non_empty(settings.server_side_encryption.as_deref()) {
            s3.server_side_encryption = Some(sse);
        }
        if let Some(kms) = trim_non_empty(settings.kms_key_id.as_deref()) {
            s3.kms_key_id = Some(kms);
        }
        if settings.bucket_key_enabled {
            s3.bucket_key_enabled = true;
        }
        if let Some(storage_class) = trim_non_empty(settings.storage_class.as_deref()) {
            s3.storage_class = Some(storage_class);
        }

        config.filesystems.add_disk(disk_name.clone(), s3);
        if disk_name == &stoke_config.storage.default_disk {
            config.filesystems.default = disk_name.clone();
        }
    }
}
