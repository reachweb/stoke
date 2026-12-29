//! Fail-closed GitHub Releases binary self-updater for `stoke upgrade`.
//!
//! Fetches release metadata from GitHub Releases (`reachweb/stoke`), compares versions with
//! `semver`, verifies the target tarball's SHA-256 digest against `SHA256SUMS.txt` in constant
//! time, extracts strictly `stoke-{tag}-{target}/stoke` using a pure-Rust ustar/PAX `.tar.gz`
//! reader, smoke-tests `<staged> --version` before swapping, and atomically replaces the current
//! executable via same-filesystem temp file + `rename`.

use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use flate2::read::GzDecoder;
use futures_util::StreamExt as _;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use tempfile::{Builder as TempFileBuilder, NamedTempFile};
use tokio::process::Command;
use url::Url;

/// Default GitHub REST API base URL.
pub const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";

/// Canonical GitHub repository slug publishing prebuilt Stoke releases.
pub const GITHUB_REPO: &str = "reachweb/stoke";

/// Environment variable overriding the GitHub Releases API base URL (enterprise mirrors / tests).
pub const RELEASE_API_BASE_ENV: &str = "STOKE_RELEASE_API_BASE";

/// Environment variables passed across re-exec so the newly installed binary reports the
/// completed binary upgrade inside one unified report / `--json` payload and never loops.
pub const REEXEC_FROM_ENV: &str = "STOKE_UPGRADE_REEXEC_FROM";
pub const REEXEC_TO_ENV: &str = "STOKE_UPGRADE_REEXEC_TO";
pub const REEXEC_TAG_ENV: &str = "STOKE_UPGRADE_REEXEC_TAG";
pub const REEXEC_ASSET_ENV: &str = "STOKE_UPGRADE_REEXEC_ASSET";
pub const REEXEC_SHA256_ENV: &str = "STOKE_UPGRADE_REEXEC_SHA256";
pub const REEXEC_URL_ENV: &str = "STOKE_UPGRADE_REEXEC_URL";

/// Release target triples published by `.github/workflows/release.yml`.
pub const SUPPORTED_RELEASE_TARGETS: &[&str] = &[
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin",
];

/// Maximum bytes read from `SHA256SUMS.txt` (1 MiB).
const MAX_CHECKSUMS_BYTES: u64 = 1024 * 1024;

/// Maximum bytes accepted for a downloaded release tarball (256 MiB).
const MAX_TARBALL_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum bytes accepted for the extracted `stoke` binary (256 MiB).
const MAX_BINARY_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum cumulative decompressed bytes read from a `.tar.gz` archive across all headers,
/// metadata, extracted binary, and skipped entries (512 MiB decompression-bomb cap).
pub const MAX_TAR_DECOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;

/// Trusted GitHub release download hosts permitted when using the default GitHub Releases API.
const TRUSTED_GITHUB_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "codeload.github.com",
];

/// Maximum bytes accepted for a single PAX or GNU LongName tar metadata entry (64 KiB).
const MAX_TAR_META_BYTES: usize = 64 * 1024;

/// HTTP connect timeout for GitHub Releases metadata and downloads.
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// HTTP request timeout for release metadata calls.
const HTTP_METADATA_TIMEOUT: Duration = Duration::from_secs(30);

/// HTTP request timeout for binary tarball downloads.
const HTTP_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);

/// Timeout enforced on the pre-swap `<staged> --version` smoke check.
const SMOKE_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// Status of the binary self-update step in [`BinaryUpgradeReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BinaryUpgradeStatus {
    /// Skipped because `--site-only` was passed.
    Skipped,
    /// Installed binary is already at or newer than the latest release.
    UpToDate,
    /// A newer release is available (reported under `--dry-run` / `--check`).
    UpdateAvailable,
    /// Binary was downloaded, verified, smoke-tested, and atomically replaced.
    Updated,
}

/// Structured summary of the binary self-update phase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryUpgradeReport {
    /// Outcome status for the binary step.
    pub status: BinaryUpgradeStatus,
    /// Version of the binary that initiated the upgrade (or the current binary if unchanged).
    pub current_version: String,
    /// Target/latest version resolved from GitHub Releases (when checked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
    /// Git tag name (e.g. `v0.3.0`) resolved from GitHub Releases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    /// Release HTML page URL when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    /// Build target triple (e.g. `aarch64-apple-darwin`).
    pub target: String,
    /// Tarball filename verified and extracted (e.g. `stoke-v0.3.0-aarch64-apple-darwin.tar.gz`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_name: Option<String>,
    /// Verified lowercase hex SHA-256 digest of the downloaded tarball.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Path to the updated executable on disk (when replaced).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_path: Option<String>,
    /// Whether this report was carried across a re-exec from an older binary.
    #[serde(default)]
    pub reexeced: bool,
    /// Optional advisory message (e.g. skipped reason or downgrade note).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Configuration for running [`check_or_update_binary`].
#[derive(Debug, Clone)]
pub struct BinaryUpgradeOptions {
    /// Current running Stoke semantic version string (e.g. `0.3.0`).
    pub current_version: String,
    /// Target triple to download (e.g. `aarch64-apple-darwin`).
    pub target: String,
    /// Optional pinned release version/tag (`--version`).
    pub requested_version: Option<String>,
    /// Allow prerelease GitHub Releases when `requested_version` is `None`.
    pub include_prerelease: bool,
    /// Check only — never download or replace the binary.
    pub dry_run: bool,
    /// Permit installing an older pinned `--version` (allowed only for `--binary-only` so a newer
    /// in-memory binary never runs migrations against a downgraded executable).
    pub allow_downgrade: bool,
    /// GitHub API base URL (defaults to `STOKE_RELEASE_API_BASE` or `https://api.github.com`).
    pub api_base: String,
    /// Path to the executable to replace (defaults to `std::env::current_exe()`).
    pub executable_path: PathBuf,
}

impl BinaryUpgradeOptions {
    /// Builds default production options from the compiled binary metadata and environment.
    pub fn from_runtime(
        requested_version: Option<String>,
        include_prerelease: bool,
        dry_run: bool,
        allow_downgrade: bool,
    ) -> Result<Self, String> {
        let exe = std::env::current_exe()
            .map_err(|err| format!("failed to locate current `stoke` executable: {err}"))?;
        let api_base = std::env::var(RELEASE_API_BASE_ENV)
            .ok()
            .map(|v| v.trim().trim_end_matches('/').to_owned())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_GITHUB_API_BASE.to_owned());

        Ok(Self {
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            target: super::BUILD_TARGET.to_owned(),
            requested_version,
            include_prerelease,
            dry_run,
            allow_downgrade,
            api_base,
            executable_path: exe,
        })
    }
}

/// Result of [`check_or_update_binary`].
#[derive(Debug, Clone)]
pub struct BinaryUpgradeOutcome {
    /// Structured summary suitable for CLI / JSON output.
    pub report: BinaryUpgradeReport,
    /// `true` when the binary on disk was replaced with a newer release and should be re-execed
    /// to run the site workspace upgrade steps with the newly installed binary.
    pub should_reexec: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

/// Restores a [`BinaryUpgradeReport`] carried across process re-exec via `STOKE_UPGRADE_REEXEC_*`.
#[must_use]
pub fn binary_report_from_reexec_env() -> Option<BinaryUpgradeReport> {
    let from = std::env::var(REEXEC_FROM_ENV).ok()?;
    let from = from.trim();
    if from.is_empty() {
        return None;
    }
    let to = std::env::var(REEXEC_TO_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
    let release_tag = std::env::var(REEXEC_TAG_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty());
    let asset_name = std::env::var(REEXEC_ASSET_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty());
    let sha256 = std::env::var(REEXEC_SHA256_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty());
    let release_url = std::env::var(REEXEC_URL_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty());
    let executable_path = std::env::current_exe()
        .ok()
        .map(|p| p.display().to_string());

    Some(BinaryUpgradeReport {
        status: BinaryUpgradeStatus::Updated,
        current_version: from.to_owned(),
        target_version: Some(to),
        release_tag,
        release_url,
        target: super::BUILD_TARGET.to_owned(),
        asset_name,
        sha256,
        executable_path,
        reexeced: true,
        note: None,
    })
}

/// Checks GitHub Releases and (unless `dry_run` or already up to date) downloads, verifies,
/// smoke-tests, and atomically replaces the `stoke` executable.
pub async fn check_or_update_binary(
    opts: &BinaryUpgradeOptions,
) -> Result<BinaryUpgradeOutcome, String> {
    let current = parse_semver_version(&opts.current_version)
        .map_err(|err| format!("invalid current Stoke version '{}': {err}", opts.current_version))?;

    let api_base_url = validate_api_base_url(&opts.api_base)?;
    let allow_loopback_http = api_base_url.scheme() == "http" && is_loopback_url(&api_base_url);

    let client = build_http_client(&api_base_url, allow_loopback_http)?;
    let release = fetch_target_release(
        &client,
        &api_base_url,
        opts.requested_version.as_deref(),
        opts.include_prerelease,
    )
    .await?;

    let target_ver = parse_semver_version(&release.tag_name).map_err(|err| {
        format!(
            "release tag '{}' is not a valid semantic version: {err}",
            release.tag_name
        )
    })?;

    if opts.requested_version.is_none()
        && !opts.include_prerelease
        && target_ver.pre.is_empty()
        && !release.draft
        && !release.prerelease
        && !is_loopback_url(&api_base_url)
    {
        crate::console::update_check::record_observed_latest_release(
            api_base_url.as_str().trim_end_matches('/'),
            &target_ver,
        );
    }

    let is_explicit_version = opts.requested_version.is_some();
    if is_explicit_version && target_ver < current && !opts.allow_downgrade {
        return Err(format!(
            "requested version v{target_ver} is older than installed Stoke v{current}; running site upgrades from a newer binary against a downgraded executable is unsafe. Pass `--binary-only` to downgrade only the CLI binary."
        ));
    }
    let needs_update = if is_explicit_version {
        target_ver != current
    } else {
        target_ver > current
    };

    if !needs_update {
        return Ok(BinaryUpgradeOutcome {
            report: BinaryUpgradeReport {
                status: BinaryUpgradeStatus::UpToDate,
                current_version: current.to_string(),
                target_version: Some(target_ver.to_string()),
                release_tag: Some(release.tag_name),
                release_url: release.html_url,
                target: opts.target.clone(),
                asset_name: None,
                sha256: None,
                executable_path: Some(opts.executable_path.display().to_string()),
                reexeced: false,
                note: None,
            },
            should_reexec: false,
        });
    }

    if !SUPPORTED_RELEASE_TARGETS.contains(&opts.target.as_str()) {
        return Err(format!(
            "no prebuilt release archive is published for target '{}' (supported targets: {}). Build from source or re-run with `--site-only`.",
            opts.target,
            SUPPORTED_RELEASE_TARGETS.join(", ")
        ));
    }

    let expected_asset_name = format!("stoke-{}-{}.tar.gz", release.tag_name, opts.target);
    let tarball_asset = release
        .assets
        .iter()
        .find(|a| a.name == expected_asset_name)
        .ok_or_else(|| {
            format!(
                "release '{}' does not contain expected asset '{expected_asset_name}' (try building from source or passing `--site-only`)",
                release.tag_name
            )
        })?;
    let checksums_asset = release
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS.txt")
        .ok_or_else(|| {
            format!(
                "release '{}' is missing required 'SHA256SUMS.txt' checksum manifest; refusing unverified binary upgrade",
                release.tag_name
            )
        })?;

    let tarball_url = validate_release_download_url(
        &tarball_asset.browser_download_url,
        &api_base_url,
        allow_loopback_http,
    )?;
    let checksums_url = validate_release_download_url(
        &checksums_asset.browser_download_url,
        &api_base_url,
        allow_loopback_http,
    )?;

    if opts.dry_run {
        return Ok(BinaryUpgradeOutcome {
            report: BinaryUpgradeReport {
                status: BinaryUpgradeStatus::UpdateAvailable,
                current_version: current.to_string(),
                target_version: Some(target_ver.to_string()),
                release_tag: Some(release.tag_name),
                release_url: release.html_url,
                target: opts.target.clone(),
                asset_name: Some(expected_asset_name),
                sha256: None,
                executable_path: Some(opts.executable_path.display().to_string()),
                reexeced: false,
                note: None,
            },
            should_reexec: false,
        });
    }

    // Resolve target executable path and verify write access to its parent directory BEFORE
    // downloading a large release tarball.
    let target_exe = fs::canonicalize(&opts.executable_path)
        .unwrap_or_else(|_| opts.executable_path.clone());
    let exe_parent = target_exe.parent().ok_or_else(|| {
        format!(
            "cannot determine parent directory for executable '{}'",
            target_exe.display()
        )
    })?;
    let staged_probe = TempFileBuilder::new()
        .prefix(".stoke-upgrade-probe-")
        .tempfile_in(exe_parent)
        .map_err(|err| format_install_permission_error(&target_exe, &err))?;
    drop(staged_probe);

    // 1. Download and parse SHA256SUMS.txt (fail-closed).
    let checksums_body =
        download_text_bounded(&client, &checksums_url, MAX_CHECKSUMS_BYTES).await?;
    let expected_sha256_bytes = parse_sha256sums(&checksums_body, &expected_asset_name)?;
    let expected_sha256_hex = hex::encode(expected_sha256_bytes);

    // 2. Stream release tarball to a temporary file while computing its SHA-256 digest.
    let mut tarball_tmp = NamedTempFile::new()
        .map_err(|err| format!("failed to create temporary download file: {err}"))?;
    let actual_sha256_bytes =
        download_file_with_sha256(&client, &tarball_url, tarball_tmp.as_file_mut(), MAX_TARBALL_BYTES)
            .await?;

    if !bool::from(actual_sha256_bytes.ct_eq(&expected_sha256_bytes)) {
        return Err(format!(
            "SHA-256 checksum mismatch for '{expected_asset_name}': expected {expected_sha256_hex}, got {}; refusing to install binary",
            hex::encode(actual_sha256_bytes)
        ));
    }

    // 3. Extract strictly `stoke-{tag}-{target}/stoke` into a staged temp file next to target_exe
    //    on a blocking worker thread so gzip decompression never stalls Tokio workers.
    let staged_bin = TempFileBuilder::new()
        .prefix(".stoke-upgrade-")
        .tempfile_in(exe_parent)
        .map_err(|err| format_install_permission_error(&target_exe, &err))?;

    let expected_archive_prefix = format!("stoke-{}-{}", release.tag_name, opts.target);
    let tarball_path_owned = tarball_tmp.path().to_path_buf();
    let staged_bin = tokio::task::spawn_blocking(move || -> Result<NamedTempFile, String> {
        let mut staged = staged_bin;
        extract_binary_from_tar_gz(
            &tarball_path_owned,
            &expected_archive_prefix,
            staged.as_file_mut(),
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            staged
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o755))
                .map_err(|err| format!("failed to mark staged binary executable: {err}"))?;
        }
        staged
            .as_file()
            .sync_all()
            .map_err(|err| format!("failed to fsync staged binary: {err}"))?;
        Ok(staged)
    })
    .await
    .map_err(|err| format!("archive extraction task failed: {err}"))??;

    // Close the writable FD before executing to avoid `ETXTBSY` on Linux while preserving
    // automatic cleanup on any failure via `TempPath`.
    let staged_temp_path = staged_bin.into_temp_path();

    // 4. Pre-swap smoke test: run `<staged> --version` and confirm clean execution + version match.
    smoke_test_staged_binary(&staged_temp_path, &target_ver).await?;

    // 5. Atomic same-filesystem replacement.
    staged_temp_path
        .persist(&target_exe)
        .map_err(|err| format_install_permission_error(&target_exe, &err.error))?;

    let is_upgrade = target_ver > current;
    let note = if !is_upgrade {
        Some(format!(
            "Installed pinned version v{target_ver} (older than v{current}); skipping automatic re-exec."
        ))
    } else {
        None
    };

    Ok(BinaryUpgradeOutcome {
        report: BinaryUpgradeReport {
            status: BinaryUpgradeStatus::Updated,
            current_version: current.to_string(),
            target_version: Some(target_ver.to_string()),
            release_tag: Some(release.tag_name),
            release_url: release.html_url,
            target: opts.target.clone(),
            asset_name: Some(expected_asset_name),
            sha256: Some(expected_sha256_hex),
            executable_path: Some(target_exe.display().to_string()),
            reexeced: false,
            note,
        },
        should_reexec: is_upgrade,
    })
}

/// Spawns the newly installed `stoke` binary with `upgrade --site-only` and forwards its exit code
/// so site migrations, Agent Skills, and validation execute using the upgraded release.
pub async fn reexec_site_upgrade(
    exe_path: &Path,
    site_args: &[String],
    binary_report: &BinaryUpgradeReport,
) -> Result<u8, String> {
    let mut cmd = Command::new(exe_path);
    cmd.arg("upgrade")
        .arg("--site-only")
        .args(site_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .env(REEXEC_FROM_ENV, &binary_report.current_version);

    if let Some(ref to) = binary_report.target_version {
        cmd.env(REEXEC_TO_ENV, to);
    }
    if let Some(ref tag) = binary_report.release_tag {
        cmd.env(REEXEC_TAG_ENV, tag);
    }
    if let Some(ref asset) = binary_report.asset_name {
        cmd.env(REEXEC_ASSET_ENV, asset);
    }
    if let Some(ref sha) = binary_report.sha256 {
        cmd.env(REEXEC_SHA256_ENV, sha);
    }
    if let Some(ref url) = binary_report.release_url {
        cmd.env(REEXEC_URL_ENV, url);
    }

    let status = cmd.status().await.map_err(|err| {
        format!(
            "binary was upgraded at '{}' but failed to re-exec site upgrade: {err}. Run `stoke upgrade --site-only` manually.",
            exe_path.display()
        )
    })?;

    Ok(status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1))
}

fn format_install_permission_error(target_exe: &Path, err: &std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        format!(
            "cannot replace '{}' (permission denied). Re-run with elevated permissions (e.g. `sudo`), install `stoke` in a user-writable directory, or pass `--site-only`.",
            target_exe.display()
        )
    } else {
        format!(
            "failed to replace executable '{}': {err}",
            target_exe.display()
        )
    }
}

fn build_http_client(api_base: &Url, allow_loopback_http: bool) -> Result<reqwest::Client, String> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }

    let api_base_owned = api_base.clone();
    let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many HTTP redirects while downloading release");
        }
        let next = attempt.url();
        let allowed = is_trusted_release_url(next, &api_base_owned, allow_loopback_http);
        if allowed {
            attempt.follow()
        } else {
            let scheme = next.scheme().to_owned();
            let host = next.host_str().unwrap_or("<missing>").to_owned();
            attempt.error(format!(
                "refusing redirect to untrusted release URL ({scheme}://{host})"
            ))
        }
    });

    let mut builder = reqwest::Client::builder()
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .timeout(HTTP_DOWNLOAD_TIMEOUT)
        .user_agent(format!("stoke-cli/{}", env!("CARGO_PKG_VERSION")))
        .redirect(redirect_policy);
    if allow_loopback_http {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|err| format!("failed to build HTTP client for release check: {err}"))
}

pub(crate) fn parse_semver_version(raw: &str) -> Result<Version, semver::Error> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    Version::parse(stripped)
}

pub(crate) fn is_loopback_url(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if unbracketed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    unbracketed
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

pub(crate) fn validate_api_base_url(raw: &str) -> Result<Url, String> {
    let parsed =
        Url::parse(raw.trim()).map_err(|err| format!("invalid release API URL '{raw}': {err}"))?;
    if parsed.host_str().is_none() {
        return Err(format!("release API URL '{raw}' must include a host"));
    }
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if is_loopback_url(&parsed) => Ok(parsed),
        scheme => Err(format!(
            "refusing insecure release API URL scheme '{scheme}' (HTTPS is required outside localhost)"
        )),
    }
}

fn is_trusted_github_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    TRUSTED_GITHUB_HOSTS.iter().any(|&h| h == lower)
        || lower
            .strip_suffix(".githubusercontent.com")
            .is_some_and(|prefix| !prefix.is_empty() && !prefix.ends_with('.'))
}

pub(crate) fn is_trusted_release_url(url: &Url, api_base: &Url, allow_loopback_http: bool) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => {
            if is_trusted_github_host(host) {
                return true;
            }
            api_base.host_str().is_some_and(|base_host| {
                !base_host.eq_ignore_ascii_case("api.github.com")
                    && host.eq_ignore_ascii_case(base_host)
            })
        }
        "http" => allow_loopback_http && is_loopback_url(url),
        _ => false,
    }
}

fn validate_release_download_url(
    raw: &str,
    api_base: &Url,
    allow_loopback_http: bool,
) -> Result<Url, String> {
    let parsed = Url::parse(raw.trim())
        .map_err(|err| format!("invalid release asset URL '{raw}': {err}"))?;
    if !is_trusted_release_url(&parsed, api_base, allow_loopback_http) {
        return Err(format!(
            "refusing untrusted release asset URL (scheme='{}', host='{}'): {raw}",
            parsed.scheme(),
            parsed.host_str().unwrap_or("<missing>")
        ));
    }
    Ok(parsed)
}

pub(crate) fn apply_github_api_headers(
    mut req: reqwest::RequestBuilder,
    api_base: &Url,
) -> reqwest::RequestBuilder {
    req = req
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    // Only send GitHub auth tokens to official `api.github.com` over HTTPS.
    if api_base.scheme() == "https"
        && api_base
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("api.github.com"))
        && let Some(token) = std::env::var("GITHUB_TOKEN")
            .ok()
            .or_else(|| std::env::var("GH_TOKEN").ok())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    {
        req = req.bearer_auth(token);
    }
    req
}

async fn fetch_target_release(
    client: &reqwest::Client,
    api_base: &Url,
    requested_version: Option<&str>,
    include_prerelease: bool,
) -> Result<GitHubRelease, String> {
    let base = api_base.as_str().trim_end_matches('/');

    if let Some(raw_ver) = requested_version {
        let parsed = parse_semver_version(raw_ver)
            .map_err(|err| format!("invalid --version '{raw_ver}': {err}"))?;
        let tag = format!("v{parsed}");
        let url = format!("{base}/repos/{GITHUB_REPO}/releases/tags/{tag}");
        let resp = apply_github_api_headers(client.get(&url).timeout(HTTP_METADATA_TIMEOUT), api_base)
            .send()
            .await
            .map_err(|err| format!("failed to fetch Stoke release '{tag}': {err}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(format!(
                "Stoke release '{tag}' was not found on GitHub Releases"
            ));
        }
        if !resp.status().is_success() {
            return Err(format!(
                "GitHub Releases API returned HTTP {} while querying '{tag}'",
                resp.status()
            ));
        }
        let release: GitHubRelease = resp
            .json()
            .await
            .map_err(|err| format!("failed to parse GitHub Release JSON for '{tag}': {err}"))?;
        if release.draft {
            return Err(format!("Stoke release '{tag}' is still a draft"));
        }
        return Ok(release);
    }

    if !include_prerelease {
        let url = format!("{base}/repos/{GITHUB_REPO}/releases/latest");
        let resp = apply_github_api_headers(client.get(&url).timeout(HTTP_METADATA_TIMEOUT), api_base)
            .send()
            .await
            .map_err(|err| format!("failed to check latest Stoke release: {err}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(
                "no published stable Stoke releases found on GitHub Releases (try `--prerelease` or `--site-only`)"
                    .to_owned(),
            );
        }
        if !resp.status().is_success() {
            return Err(format!(
                "GitHub Releases API returned HTTP {} while checking latest release",
                resp.status()
            ));
        }
        let release: GitHubRelease = resp
            .json()
            .await
            .map_err(|err| format!("failed to parse latest GitHub Release JSON: {err}"))?;
        if release.draft {
            return Err("latest GitHub release is marked as draft".to_owned());
        }
        return Ok(release);
    }

    let url = format!("{base}/repos/{GITHUB_REPO}/releases?per_page=20");
    let resp = apply_github_api_headers(client.get(&url).timeout(HTTP_METADATA_TIMEOUT), api_base)
        .send()
        .await
        .map_err(|err| format!("failed to list Stoke releases: {err}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "GitHub Releases API returned HTTP {} while listing releases",
            resp.status()
        ));
    }
    let releases: Vec<GitHubRelease> = resp
        .json()
        .await
        .map_err(|err| format!("failed to parse GitHub Releases list JSON: {err}"))?;

    let mut best: Option<(Version, GitHubRelease)> = None;
    for release in releases {
        if release.draft {
            continue;
        }
        if !include_prerelease && release.prerelease {
            continue;
        }
        let Ok(ver) = parse_semver_version(&release.tag_name) else {
            continue;
        };
        if best.as_ref().is_none_or(|(best_ver, _)| ver > *best_ver) {
            best = Some((ver, release));
        }
    }

    best.map(|(_, r)| r).ok_or_else(|| {
        "no valid non-draft Stoke releases found on GitHub Releases".to_owned()
    })
}

async fn download_text_bounded(
    client: &reqwest::Client,
    url: &Url,
    max_bytes: u64,
) -> Result<String, String> {
    let resp = client
        .get(url.clone())
        .timeout(HTTP_METADATA_TIMEOUT)
        .send()
        .await
        .map_err(|err| format!("failed to download '{}': {err}", url.path()))?;
    if !resp.status().is_success() {
        return Err(format!(
            "download '{}' failed with HTTP {}",
            url.path(),
            resp.status()
        ));
    }
    if let Some(len) = resp.content_length()
        && len > max_bytes
    {
        return Err(format!(
            "download '{}' exceeds maximum allowed size ({len} > {max_bytes} bytes)",
            url.path()
        ));
    }

    let mut bytes = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk =
            chunk_res.map_err(|err| format!("failed while reading '{}': {err}", url.path()))?;
        if (bytes.len() as u64).saturating_add(chunk.len() as u64) > max_bytes {
            return Err(format!(
                "download '{}' exceeded maximum allowed size ({max_bytes} bytes)",
                url.path()
            ));
        }
        bytes.extend_from_slice(&chunk);
    }

    String::from_utf8(bytes)
        .map_err(|err| format!("downloaded '{}' is not valid UTF-8: {err}", url.path()))
}

async fn download_file_with_sha256(
    client: &reqwest::Client,
    url: &Url,
    dest: &mut File,
    max_bytes: u64,
) -> Result<[u8; 32], String> {
    let resp = client
        .get(url.clone())
        .timeout(HTTP_DOWNLOAD_TIMEOUT)
        .send()
        .await
        .map_err(|err| format!("failed to download release archive '{}': {err}", url.path()))?;
    if !resp.status().is_success() {
        return Err(format!(
            "release archive download failed with HTTP {}",
            resp.status()
        ));
    }
    if let Some(len) = resp.content_length()
        && len > max_bytes
    {
        return Err(format!(
            "release archive exceeds maximum allowed size ({len} > {max_bytes} bytes)"
        ));
    }

    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut stream = resp.bytes_stream();

    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res
            .map_err(|err| format!("failed while streaming release archive: {err}"))?;
        total = total.saturating_add(chunk.len() as u64);
        if total > max_bytes {
            return Err(format!(
                "release archive exceeded maximum allowed size ({max_bytes} bytes)"
            ));
        }
        hasher.update(&chunk);
        dest.write_all(&chunk)
            .map_err(|err| format!("failed to write temporary release archive: {err}"))?;
    }
    dest.flush()
        .map_err(|err| format!("failed to flush temporary release archive: {err}"))?;

    if total == 0 {
        return Err("downloaded release archive is empty".to_owned());
    }

    let digest: [u8; 32] = hasher.finalize().into();
    Ok(digest)
}

/// Parses a `SHA256SUMS.txt` manifest and returns the 32-byte digest for `target_filename`.
///
/// Fails closed if the asset entry is absent, malformed, or appears multiple times with
/// conflicting checksums.
pub fn parse_sha256sums(contents: &str, target_filename: &str) -> Result<[u8; 32], String> {
    let mut matched: Option<[u8; 32]> = None;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((digest_str, rest)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let filename = rest
            .trim_start()
            .trim_start_matches('*')
            .trim_start_matches("./");
        if filename != target_filename {
            continue;
        }
        if digest_str.len() != 64 {
            return Err(format!(
                "malformed SHA-256 digest length for '{target_filename}' in SHA256SUMS.txt"
            ));
        }
        let decoded = hex::decode(digest_str).map_err(|err| {
            format!("invalid hex SHA-256 digest for '{target_filename}' in SHA256SUMS.txt: {err}")
        })?;
        let arr: [u8; 32] = decoded.try_into().map_err(|_| {
            format!("invalid SHA-256 digest length for '{target_filename}' in SHA256SUMS.txt")
        })?;
        if let Some(prev) = matched
            && !bool::from(prev.ct_eq(&arr))
        {
            return Err(format!(
                "conflicting SHA-256 entries for '{target_filename}' in SHA256SUMS.txt"
            ));
        }
        matched = Some(arr);
    }

    matched.ok_or_else(|| {
        format!("SHA256SUMS.txt does not contain a checksum entry for '{target_filename}'")
    })
}

/// Reader wrapper enforcing a cumulative decompressed byte budget across the entire `.tar.gz`
/// stream so crafted archives with oversized skipped entries cannot cause a decompression-bomb DoS.
struct BudgetedReader<R> {
    inner: R,
    remaining: u64,
    limit: u64,
}

impl<R> BudgetedReader<R> {
    fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            remaining: limit,
            limit,
        }
    }

    fn remaining(&self) -> u64 {
        self.remaining
    }
}

impl<R: Read> Read for BudgetedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let mut probe = [0u8; 1];
            match self.inner.read(&mut probe)? {
                0 => return Ok(0),
                _ => {
                    return Err(std::io::Error::other(format!(
                        "release archive exceeded maximum decompressed size ({} bytes)",
                        self.limit
                    )));
                }
            }
        }
        let max_to_read = usize::try_from(self.remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = self.inner.read(&mut buf[..max_to_read])?;
        self.remaining = self.remaining.saturating_sub(n as u64);
        Ok(n)
    }
}

/// Extracts strictly the `stoke` regular executable from a `.tar.gz` archive (matching
/// `<expected_prefix>/stoke` or bare `stoke`) into `dest`.
///
/// Enforces POSIX tar header checksum verification, rejects path traversal/symlinks/hardlinks,
/// supports PAX extended headers (`typeflag == b'x'`) and GNU LongName (`typeflag == b'L'`),
/// bounds extracted binary size to [`MAX_BINARY_BYTES`], and enforces a cumulative decompressed
/// stream budget of [`MAX_TAR_DECOMPRESSED_BYTES`].
pub fn extract_binary_from_tar_gz(
    tar_gz_path: &Path,
    expected_prefix: &str,
    dest: &mut File,
) -> Result<u64, String> {
    extract_binary_from_tar_gz_with_budget(
        tar_gz_path,
        expected_prefix,
        dest,
        MAX_TAR_DECOMPRESSED_BYTES,
    )
}

/// Same as [`extract_binary_from_tar_gz`] with an explicit cumulative decompressed byte budget.
pub fn extract_binary_from_tar_gz_with_budget(
    tar_gz_path: &Path,
    expected_prefix: &str,
    dest: &mut File,
    max_decompressed_bytes: u64,
) -> Result<u64, String> {
    let file = File::open(tar_gz_path)
        .map_err(|err| format!("failed to open downloaded archive: {err}"))?;
    let mut decoder = BudgetedReader::new(
        GzDecoder::new(BufReader::new(file)),
        max_decompressed_bytes,
    );

    let expected_nested = format!("{expected_prefix}/stoke");
    let mut extracted_bytes: Option<u64> = None;
    let mut pending_pax_path: Option<String> = None;
    let mut pending_pax_size: Option<u64> = None;
    let mut pending_gnu_longname: Option<String> = None;
    let mut header = [0u8; 512];

    loop {
        if !read_tar_block(&mut decoder, &mut header)? {
            break;
        }
        if header.iter().all(|&b| b == 0) {
            // End-of-archive zero block.
            break;
        }

        verify_tar_header_checksum(&header)?;

        let typeflag = header[156];
        let raw_size = parse_tar_octal(&header[124..136])?;

        // Metadata entries (`x`, `g`, `L`) MUST strictly use their own `raw_size` and never
        // consume `pending_pax_size` intended for the subsequent file entry.
        if typeflag == b'x' {
            let meta = read_bounded_tar_entry(&mut decoder, raw_size, MAX_TAR_META_BYTES)?;
            skip_tar_padding(&mut decoder, raw_size)?;
            let (pax_path, pax_size) = parse_pax_records(&meta)?;
            if pax_path.is_some() {
                pending_pax_path = pax_path;
            }
            if pax_size.is_some() {
                pending_pax_size = pax_size;
            }
            continue;
        }

        if typeflag == b'g' {
            // Global PAX header — skip safely without consuming per-file PAX overrides.
            if raw_size > decoder.remaining() {
                return Err(format!(
                    "global PAX header size ({raw_size}) exceeds remaining archive budget"
                ));
            }
            skip_tar_bytes(&mut decoder, raw_size)?;
            skip_tar_padding(&mut decoder, raw_size)?;
            continue;
        }

        if typeflag == b'L' {
            let meta = read_bounded_tar_entry(&mut decoder, raw_size, MAX_TAR_META_BYTES)?;
            skip_tar_padding(&mut decoder, raw_size)?;
            let trimmed = meta
                .split(|&b| b == 0)
                .next()
                .unwrap_or(&meta);
            let long_path = std::str::from_utf8(trimmed)
                .map_err(|err| format!("tar GNU long name is not valid UTF-8: {err}"))?;
            pending_gnu_longname = Some(long_path.to_owned());
            continue;
        }

        let entry_size = pending_pax_size.take().unwrap_or(raw_size);
        let raw_path = if let Some(p) = pending_pax_path.take() {
            let _ = pending_gnu_longname.take();
            p
        } else if let Some(p) = pending_gnu_longname.take() {
            p
        } else {
            extract_ustar_path(&header)?
        };

        let clean_path = sanitize_tar_entry_path(&raw_path)?;
        let is_target_path = clean_path == expected_nested || clean_path == "stoke";

        if is_target_path {
            if !matches!(typeflag, b'0' | b'\0') {
                return Err(format!(
                    "refusing non-regular tar entry '{clean_path}' (typeflag={typeflag:?})"
                ));
            }
            if extracted_bytes.is_some() {
                return Err(format!(
                    "archive contains duplicate '{clean_path}' binary entries"
                ));
            }
            if entry_size == 0 {
                return Err(format!("binary entry '{clean_path}' in archive is empty"));
            }
            if entry_size > MAX_BINARY_BYTES {
                return Err(format!(
                    "binary entry '{clean_path}' exceeds maximum allowed size ({entry_size} > {MAX_BINARY_BYTES} bytes)"
                ));
            }
            if entry_size > decoder.remaining() {
                return Err(format!(
                    "binary entry '{clean_path}' exceeds remaining archive decompressed budget ({max_decompressed_bytes} bytes)"
                ));
            }

            let mut limited = (&mut decoder).take(entry_size);
            let copied = std::io::copy(&mut limited, dest)
                .map_err(|err| format!("failed to extract '{clean_path}' from archive: {err}"))?;
            if copied != entry_size {
                return Err(format!(
                    "truncated release archive while extracting '{clean_path}' (expected {entry_size} bytes, got {copied})"
                ));
            }
            dest.flush()
                .map_err(|err| format!("failed to flush extracted binary: {err}"))?;
            skip_tar_padding(&mut decoder, entry_size)?;
            extracted_bytes = Some(copied);
        } else {
            if entry_size > decoder.remaining() {
                return Err(format!(
                    "archive entry '{clean_path}' ({entry_size} bytes) exceeds maximum decompressed budget ({max_decompressed_bytes} bytes)"
                ));
            }
            skip_tar_bytes(&mut decoder, entry_size)?;
            skip_tar_padding(&mut decoder, entry_size)?;
        }
    }

    extracted_bytes.ok_or_else(|| {
        format!(
            "release archive does not contain expected binary '{expected_nested}'"
        )
    })
}

fn read_tar_block<R: Read>(reader: &mut R, buf: &mut [u8; 512]) -> Result<bool, String> {
    let mut read_total = 0usize;
    while read_total < buf.len() {
        let n = reader
            .read(&mut buf[read_total..])
            .map_err(|err| format!("failed to read tar header: {err}"))?;
        if n == 0 {
            if read_total == 0 {
                return Ok(false);
            }
            return Err("unexpected EOF inside tar header block".to_owned());
        }
        read_total += n;
    }
    Ok(true)
}

fn verify_tar_header_checksum(header: &[u8; 512]) -> Result<(), String> {
    let expected = parse_tar_octal(&header[148..156])?;
    let mut unsigned_sum: u64 = 0;
    let mut signed_sum: i64 = 0;
    for (idx, &byte) in header.iter().enumerate() {
        let val = if (148..156).contains(&idx) {
            b' '
        } else {
            byte
        };
        unsigned_sum += u64::from(val);
        signed_sum += i64::from(val as i8);
    }
    if expected == unsigned_sum || i64::try_from(expected).is_ok_and(|e| e == signed_sum) {
        Ok(())
    } else {
        Err(format!(
            "invalid tar header checksum (expected {expected}, computed {unsigned_sum})"
        ))
    }
}

fn parse_tar_octal(field: &[u8]) -> Result<u64, String> {
    // Support GNU base-256 binary size encoding (high bit set on first byte).
    if let Some(&first) = field.first()
        && first & 0x80 != 0
    {
        if first & 0x40 != 0 {
            return Err("negative tar binary size field is not supported".to_owned());
        }
        let mut value: u64 = u64::from(first & 0x7f);
        for &b in &field[1..] {
            value = value
                .checked_mul(256)
                .and_then(|v| v.checked_add(u64::from(b)))
                .ok_or_else(|| "tar binary numeric field overflow".to_owned())?;
        }
        return Ok(value);
    }

    let trimmed = std::str::from_utf8(field)
        .map_err(|err| format!("non-UTF-8 tar numeric field: {err}"))?
        .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if trimmed.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(trimmed, 8)
        .map_err(|err| format!("invalid tar octal value '{trimmed}': {err}"))
}

fn extract_ustar_path(header: &[u8; 512]) -> Result<String, String> {
    let name_bytes = header[0..100].split(|&b| b == 0).next().unwrap_or(&[]);
    let name = std::str::from_utf8(name_bytes)
        .map_err(|err| format!("tar entry name is not valid UTF-8: {err}"))?;
    let is_ustar = &header[257..262] == b"ustar";
    if !is_ustar {
        return Ok(name.to_owned());
    }
    let prefix_bytes = header[345..500].split(|&b| b == 0).next().unwrap_or(&[]);
    let prefix = std::str::from_utf8(prefix_bytes)
        .map_err(|err| format!("tar entry prefix is not valid UTF-8: {err}"))?;
    if prefix.is_empty() {
        Ok(name.to_owned())
    } else {
        Ok(format!("{prefix}/{name}"))
    }
}

fn sanitize_tar_entry_path(raw: &str) -> Result<String, String> {
    if raw.contains('\0') || raw.contains('\\') {
        return Err(format!("refusing unsafe tar entry path '{raw}'"));
    }
    let stripped = raw.trim_start_matches("./");
    if stripped.starts_with('/') {
        return Err(format!("refusing absolute tar entry path '{raw}'"));
    }
    let mut parts = Vec::new();
    for seg in stripped.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!("refusing path traversal in tar entry '{raw}'"));
        }
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

fn read_bounded_tar_entry<R: Read>(
    reader: &mut R,
    size: u64,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let size_usize = usize::try_from(size)
        .map_err(|_| format!("tar metadata entry size ({size}) exceeds limit"))?;
    if size_usize > max_bytes {
        return Err(format!(
            "tar metadata entry exceeds maximum allowed size ({size_usize} > {max_bytes} bytes)"
        ));
    }
    let mut buf = vec![0u8; size_usize];
    reader
        .read_exact(&mut buf)
        .map_err(|err| format!("failed to read tar metadata entry: {err}"))?;
    Ok(buf)
}

fn parse_pax_records(data: &[u8]) -> Result<(Option<String>, Option<u64>), String> {
    let mut path = None;
    let mut size = None;
    let mut offset = 0usize;

    while offset < data.len() {
        let rest = &data[offset..];
        let Some(space_pos) = rest.iter().position(|&b| b == b' ') else {
            return Err("malformed PAX header record (missing length delimiter)".to_owned());
        };
        let len_str = std::str::from_utf8(&rest[..space_pos])
            .map_err(|err| format!("invalid PAX record length: {err}"))?;
        let record_len: usize = len_str
            .parse()
            .map_err(|err| format!("invalid PAX record length '{len_str}': {err}"))?;
        if record_len == 0 || record_len > rest.len() || record_len <= space_pos + 1 {
            return Err("malformed PAX header record length".to_owned());
        }
        let body = &rest[(space_pos + 1)..record_len];
        let body = body.strip_suffix(b"\n").unwrap_or(body);
        if let Ok(kv) = std::str::from_utf8(body)
            && let Some((key, val)) = kv.split_once('=')
        {
            match key {
                "path" => path = Some(val.to_owned()),
                "size" => {
                    let parsed = val
                        .parse::<u64>()
                        .map_err(|err| format!("invalid PAX size '{val}': {err}"))?;
                    size = Some(parsed);
                }
                _ => {}
            }
        }
        offset += record_len;
    }

    Ok((path, size))
}

fn skip_tar_bytes<R: Read>(reader: &mut R, mut remaining: u64) -> Result<(), String> {
    let mut sink = [0u8; 8192];
    while remaining > 0 {
        let to_read = usize::try_from(remaining.min(sink.len() as u64)).unwrap_or(sink.len());
        let n = reader
            .read(&mut sink[..to_read])
            .map_err(|err| format!("failed to advance tar stream: {err}"))?;
        if n == 0 {
            return Err("unexpected EOF while skipping tar entry".to_owned());
        }
        remaining -= n as u64;
    }
    Ok(())
}

fn skip_tar_padding<R: Read>(reader: &mut R, size: u64) -> Result<(), String> {
    let rem = size % 512;
    if rem != 0 {
        skip_tar_bytes(reader, 512 - rem)?;
    }
    Ok(())
}

/// Verifies that `--version` output strictly matches `expected` (rejecting substring matches like
/// `Stoke 10.3.0` or `Stoke 0.3.0-rc.1` when expecting `0.3.0`).
fn version_banner_matches(stdout: &str, expected: &Version) -> bool {
    let trimmed = stdout.trim();
    if trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
        return false;
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    match parts.as_slice() {
        [ver_token] => parse_semver_version(ver_token).is_ok_and(|v| v == *expected),
        [prefix, ver_token] if prefix.eq_ignore_ascii_case("stoke") => {
            parse_semver_version(ver_token).is_ok_and(|v| v == *expected)
        }
        _ => false,
    }
}

async fn smoke_test_staged_binary(staged_path: &Path, expected_version: &Version) -> Result<(), String> {
    let output = tokio::time::timeout(
        SMOKE_CHECK_TIMEOUT,
        Command::new(staged_path)
            .env_clear()
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output(),
    )
    .await
    .map_err(|_| {
        format!(
            "staged binary failed `--version` smoke check (timed out after {}s)",
            SMOKE_CHECK_TIMEOUT.as_secs()
        )
    })?
    .map_err(|err| format!("staged binary failed to execute `--version` smoke check: {err}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "staged binary exited with {} during `--version` smoke check: {}",
            output.status,
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !version_banner_matches(&stdout, expected_version) {
        return Err(format!(
            "staged binary `--version` output '{stdout}' did not match expected version '{expected_version}'"
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    /// Builds a minimal POSIX ustar `.tar.gz` archive containing `(path, typeflag, bytes)` entries.
    pub(crate) fn build_test_tar_gz(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut tar_bytes = Vec::new();
        for &(name, typeflag, data) in entries {
            let mut header = [0u8; 512];
            let name_b = name.as_bytes();
            assert!(name_b.len() <= 100, "test entry name too long");
            header[..name_b.len()].copy_from_slice(name_b);
            header[100..108].copy_from_slice(b"0000755\0");
            header[108..116].copy_from_slice(b"0000000\0");
            header[116..124].copy_from_slice(b"0000000\0");
            let size_oct = format!("{:011o}\0", data.len());
            header[124..136].copy_from_slice(size_oct.as_bytes());
            header[136..148].copy_from_slice(b"00000000000\0");
            header[148..156].copy_from_slice(b"        ");
            header[156] = typeflag;
            header[257..263].copy_from_slice(b"ustar\0");
            header[263..265].copy_from_slice(b"00");

            let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
            let cksum_oct = format!("{checksum:06o}\0 ");
            header[148..156].copy_from_slice(cksum_oct.as_bytes());

            tar_bytes.extend_from_slice(&header);
            tar_bytes.extend_from_slice(data);
            let rem = data.len() % 512;
            if rem != 0 {
                tar_bytes.resize(tar_bytes.len() + (512 - rem), 0);
            }
        }
        // Two 512-byte zero EOF blocks.
        tar_bytes.resize(tar_bytes.len() + 1024, 0);

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar_bytes).expect("gzip write");
        encoder.finish().expect("gzip finish")
    }

    #[test]
    fn parse_sha256sums_handles_gnu_and_bsd_formats_and_fails_closed() {
        let digest = "a".repeat(64);
        let manifest = format!(
            "{digest}  stoke-v0.4.0-aarch64-apple-darwin.tar.gz\n\
             {} *./stoke-v0.4.0-x86_64-unknown-linux-gnu.tar.gz\n",
            "b".repeat(64)
        );

        let parsed =
            parse_sha256sums(&manifest, "stoke-v0.4.0-aarch64-apple-darwin.tar.gz").expect("match");
        assert_eq!(hex::encode(parsed), digest);

        let parsed_star = parse_sha256sums(&manifest, "stoke-v0.4.0-x86_64-unknown-linux-gnu.tar.gz")
            .expect("match star");
        assert_eq!(hex::encode(parsed_star), "b".repeat(64));

        assert!(parse_sha256sums(&manifest, "missing.tar.gz").is_err());

        // Conflicting duplicates fail closed.
        let conflict = format!(
            "{}  foo.tar.gz\n{}  foo.tar.gz\n",
            "a".repeat(64),
            "c".repeat(64)
        );
        assert!(parse_sha256sums(&conflict, "foo.tar.gz").is_err());
    }

    #[test]
    fn validate_urls_enforce_https_and_trusted_hosts() {
        let gh_api = validate_api_base_url("https://api.github.com").expect("gh api");
        let loopback_api = validate_api_base_url("http://127.0.0.1:9999").expect("loopback api");
        let mirror_api =
            validate_api_base_url("https://releases.corp.example").expect("mirror api");
        assert!(validate_api_base_url("http://localhost:9999").is_ok());
        assert!(validate_api_base_url("http://evil.example.com").is_err());

        // Trusted GitHub release download hosts succeed over HTTPS.
        assert!(
            validate_release_download_url(
                "https://github.com/reachweb/stoke/releases/download/v0.4.0/a.tar.gz",
                &gh_api,
                false
            )
            .is_ok()
        );
        assert!(
            validate_release_download_url(
                "https://objects.githubusercontent.com/github-production-release-asset/a.tar.gz",
                &gh_api,
                false
            )
            .is_ok()
        );
        assert!(
            validate_release_download_url(
                "https://release-assets.githubusercontent.com/a.tar.gz",
                &gh_api,
                false
            )
            .is_ok()
        );

        // Untrusted HTTPS hosts, spoofed suffixes, private IPs, userinfo, and plaintext HTTP fail closed.
        for bad in [
            "https://evil.example.com/a.tar.gz",
            "https://169.254.169.254/latest/meta-data",
            "https://notgithub.com/a.tar.gz",
            "https://evilgithubusercontent.com/a.tar.gz",
            "https://user:pass@github.com/a.tar.gz",
            "http://github.com/a.tar.gz",
            "http://127.0.0.1:9999/a.tar.gz",
        ] {
            assert!(
                validate_release_download_url(bad, &gh_api, false).is_err(),
                "expected untrusted URL to be rejected: {bad}"
            );
        }

        // Custom HTTPS mirror allows its own host and GitHub hosts, but blocks third-party hosts.
        assert!(
            validate_release_download_url(
                "https://releases.corp.example/stoke/a.tar.gz",
                &mirror_api,
                false
            )
            .is_ok()
        );
        assert!(
            validate_release_download_url("https://evil.example.com/a.tar.gz", &mirror_api, false)
                .is_err()
        );

        // Loopback test server permits loopback HTTP, while still rejecting non-loopback hosts.
        assert!(
            validate_release_download_url("http://127.0.0.1:9999/a.tar.gz", &loopback_api, true)
                .is_ok()
        );
        assert!(
            validate_release_download_url("http://evil.example.com/a.tar.gz", &loopback_api, true)
                .is_err()
        );
        assert!(
            validate_release_download_url("https://evil.example.com/a.tar.gz", &loopback_api, true)
                .is_err()
        );
    }

    #[test]
    fn version_banner_matches_rejects_substrings_and_prerelease_mismatches() {
        let expected = Version::parse("0.3.0").unwrap();
        assert!(version_banner_matches("Stoke 0.3.0", &expected));
        assert!(version_banner_matches("stoke v0.3.0\n", &expected));
        assert!(version_banner_matches("0.3.0", &expected));

        assert!(!version_banner_matches("Stoke 10.3.0", &expected));
        assert!(!version_banner_matches("Stoke 0.3.0-rc.1", &expected));
        assert!(!version_banner_matches("error: 0.3.0", &expected));
        assert!(!version_banner_matches("Stoke 0.3.0\nextra", &expected));
        assert!(!version_banner_matches("", &expected));
    }

    #[test]
    fn extract_binary_handles_pax_size_before_gnu_longname_and_blocks_decompression_bombs() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let payload = b"#!/bin/sh\necho Stoke 0.4.0\n";
        let pax_rec = format!("{} size={}\n", 0, payload.len());
        let pax_len = pax_rec.len() - 1
            + format!("{}", pax_rec.len() - 1 + format!("{}", pax_rec.len()).len()).len();
        let pax_body = format!("{pax_len} size={}\n", payload.len());
        assert_eq!(pax_body.len(), pax_len);

        let long_name = b"stoke-v0.4.0-aarch64-apple-darwin/stoke\0";
        // Build archive: PAX (`x`) sets `size`, followed by GNU LongName (`L`) setting path,
        // followed by regular file header with octal size 0 (must use PAX size!).
        let mut tar_bytes = Vec::new();
        let push_entry = |buf: &mut Vec<u8>, name: &str, typeflag: u8, size_field: usize, data: &[u8]| {
            let mut header = [0u8; 512];
            header[..name.len()].copy_from_slice(name.as_bytes());
            header[100..108].copy_from_slice(b"0000755\0");
            header[108..116].copy_from_slice(b"0000000\0");
            header[116..124].copy_from_slice(b"0000000\0");
            let size_oct = format!("{size_field:011o}\0");
            header[124..136].copy_from_slice(size_oct.as_bytes());
            header[136..148].copy_from_slice(b"00000000000\0");
            header[148..156].copy_from_slice(b"        ");
            header[156] = typeflag;
            header[257..263].copy_from_slice(b"ustar\0");
            header[263..265].copy_from_slice(b"00");
            let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
            header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
            buf.extend_from_slice(&header);
            buf.extend_from_slice(data);
            let rem = data.len() % 512;
            if rem != 0 {
                buf.resize(buf.len() + (512 - rem), 0);
            }
        };
        push_entry(&mut tar_bytes, "PaxHeader/stoke", b'x', pax_body.len(), pax_body.as_bytes());
        push_entry(&mut tar_bytes, "././@LongLink", b'L', long_name.len(), long_name);
        push_entry(&mut tar_bytes, "truncated", b'0', 0, payload);
        tar_bytes.resize(tar_bytes.len() + 1024, 0);

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        let pax_tar_gz = encoder.finish().unwrap();

        let pax_path = dir.path().join("pax.tar.gz");
        fs::write(&pax_path, pax_tar_gz).unwrap();
        let out_path = dir.path().join("pax_out");
        let mut out_file = File::create(&out_path).unwrap();
        let extracted = extract_binary_from_tar_gz(
            &pax_path,
            "stoke-v0.4.0-aarch64-apple-darwin",
            &mut out_file,
        )
        .expect("PAX size + GNU LongName extraction must succeed");
        assert_eq!(extracted, payload.len() as u64);
        assert_eq!(fs::read(&out_path).unwrap(), payload);

        // Decompression bomb in a skipped non-target entry must fail closed against the budget.
        let big_zeros = vec![0u8; 128 * 1024];
        let bomb_tar = build_test_tar_gz(&[
            ("stoke-v0.4.0-aarch64-apple-darwin/README.md", b'0', &big_zeros),
            ("stoke-v0.4.0-aarch64-apple-darwin/stoke", b'0', payload),
        ]);
        let bomb_path = dir.path().join("bomb.tar.gz");
        fs::write(&bomb_path, bomb_tar).unwrap();
        let mut bomb_sink = File::create(dir.path().join("bomb_out")).unwrap();
        let err = extract_binary_from_tar_gz_with_budget(
            &bomb_path,
            "stoke-v0.4.0-aarch64-apple-darwin",
            &mut bomb_sink,
            64 * 1024,
        )
        .expect_err("oversized skipped entry must exceed decompressed budget");
        assert!(err.contains("budget") || err.contains("decompressed"), "err: {err}");
    }

    #[test]
    fn extract_binary_from_tar_gz_extracts_target_and_rejects_traversal_and_symlinks() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let tar_path = dir.path().join("release.tar.gz");
        let archive = build_test_tar_gz(&[
            ("stoke-v0.4.0-aarch64-apple-darwin/README.md", b'0', b"# readme\n"),
            (
                "stoke-v0.4.0-aarch64-apple-darwin/stoke",
                b'0',
                b"#!/bin/sh\necho Stoke 0.4.0\n",
            ),
        ]);
        fs::write(&tar_path, archive).expect("write tar.gz");

        let out_path = dir.path().join("extracted");
        let mut out_file = File::create(&out_path).expect("create out");
        let bytes = extract_binary_from_tar_gz(
            &tar_path,
            "stoke-v0.4.0-aarch64-apple-darwin",
            &mut out_file,
        )
        .expect("extract");
        assert_eq!(bytes, 27);
        assert_eq!(
            fs::read_to_string(&out_path).unwrap(),
            "#!/bin/sh\necho Stoke 0.4.0\n"
        );

        // Path traversal must fail closed.
        let evil_path = dir.path().join("evil.tar.gz");
        fs::write(
            &evil_path,
            build_test_tar_gz(&[("../stoke", b'0', b"evil")]),
        )
        .unwrap();
        let mut sink = File::create(dir.path().join("out2")).unwrap();
        assert!(
            extract_binary_from_tar_gz(&evil_path, "stoke-v0.4.0-aarch64-apple-darwin", &mut sink)
                .is_err()
        );

        // Symlink disguised as binary must fail closed.
        let sym_path = dir.path().join("sym.tar.gz");
        fs::write(
            &sym_path,
            build_test_tar_gz(&[("stoke-v0.4.0-aarch64-apple-darwin/stoke", b'2', b"")]),
        )
        .unwrap();
        let mut sink3 = File::create(dir.path().join("out3")).unwrap();
        assert!(
            extract_binary_from_tar_gz(&sym_path, "stoke-v0.4.0-aarch64-apple-darwin", &mut sink3)
                .is_err()
        );
    }

    #[test]
    fn pax_and_base256_parsers_reject_integer_overflow_and_negative_sizes_without_panicking() {
        // Second PAX record with `usize::MAX` length must fail cleanly instead of overflowing `offset + record_len`.
        let crafted_pax = format!("11 a=1\n{} path=stoke\n", usize::MAX);
        let err = parse_pax_records(crafted_pax.as_bytes())
            .expect_err("usize::MAX PAX record length must fail cleanly");
        assert!(err.contains("PAX"), "err: {err}");

        // 96-bit GNU base-256 size exceeding u64::MAX must fail with overflow (not silently truncate).
        let mut overflow_field = [0u8; 12];
        overflow_field[0] = 0x80; // base-256 positive marker
        overflow_field[3] = 0x01; // 2^64 (does not fit in u64)
        let err = parse_tar_octal(&overflow_field)
            .expect_err("base-256 size >= 2^64 must overflow");
        assert!(err.contains("overflow"), "err: {err}");

        // Valid 64-bit GNU base-256 size succeeds (`u64::MAX` in lower 8 bytes).
        let mut max_u64_field = [0u8; 12];
        max_u64_field[0] = 0x80;
        max_u64_field[4..12].fill(0xff);
        assert_eq!(parse_tar_octal(&max_u64_field).unwrap(), u64::MAX);

        // Negative GNU base-256 sizes (bit 6 set, e.g. 0xc0 or 0xff) are rejected.
        let mut neg_field = [0u8; 12];
        neg_field[0] = 0xc0;
        let err = parse_tar_octal(&neg_field).expect_err("negative base-256 must fail");
        assert!(err.contains("negative"), "err: {err}");
    }
}
