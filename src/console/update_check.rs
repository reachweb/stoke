//! Non-blocking, cached CLI update notifier.
//!
//! Queries GitHub Releases (`reachweb/stoke`) at most once every 24 hours on interactive TTY
//! terminals, caches the latest stable semantic version in `$XDG_CACHE_HOME/stoke/update-check.json`
//! (falling back to `$HOME/.cache/stoke/update-check.json`), and prints a non-blocking suggestion
//! on `stderr` when a newer release is available.
//!
//! Design invariants:
//! - **Never blocks or fails commands:** network and cache errors fail open silently and record a
//!   1-hour failure backoff so offline terminals do not pay repeated timeouts.
//! - **Strict machine-output hygiene:** disabled automatically when `stderr` is not a TTY, in CI
//!   environments (`CI`, `GITHUB_ACTIONS`, etc.), when `STOKE_NO_UPDATE_NOTIFIER=1` is set, or for
//!   `--json`, `-q`/`--quiet`, `-n`/`--no-interaction`, `stoke --version`, `stoke mcp`,
//!   `stoke __git-cred`, `stoke upgrade`, `stoke key:generate`, and daemon/worker commands.
//! - **Zero untrusted terminal output:** only parsed `semver::Version` values are formatted.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt as _;
use semver::Version;
use serde::{Deserialize, Serialize};
use tempfile::Builder as TempFileBuilder;

use crate::console::upgrade::binary::{
    DEFAULT_GITHUB_API_BASE, GITHUB_REPO, RELEASE_API_BASE_ENV, apply_github_api_headers,
    is_loopback_url, is_trusted_release_url, parse_semver_version, validate_api_base_url,
};

/// Environment variable that disables the CLI update notifier when set to a truthy value
/// (e.g. `STOKE_NO_UPDATE_NOTIFIER=1` or `STOKE_NO_UPDATE_NOTIFIER=true`).
pub const NO_UPDATE_NOTIFIER_ENV: &str = "STOKE_NO_UPDATE_NOTIFIER";

/// Cache TTL for a successful release check (24 hours).
pub const UPDATE_CACHE_TTL_SECS: i64 = 24 * 60 * 60;

/// Retry backoff after a failed release check (1 hour) so offline invocations do not re-hit
/// network timeouts on every command.
pub const UPDATE_FAILURE_BACKOFF_SECS: i64 = 60 * 60;

/// Maximum forward clock skew accepted on cached timestamps before forcing a refresh.
const FUTURE_CLOCK_SKEW_TOLERANCE_SECS: i64 = 60 * 60;

/// TCP/TLS connect timeout for background release checks.
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_millis(1_000);

/// Total HTTP timeout for background release checks.
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_millis(1_400);

/// Maximum total elapsed time from process start that `finish_and_print` will wait for a
/// background check before exiting silently.
const MAX_POST_COMMAND_WAIT: Duration = Duration::from_millis(1_600);

/// Maximum size accepted when reading `update-check.json` (16 KiB).
const MAX_CACHE_FILE_BYTES: u64 = 16 * 1024;

/// Maximum size accepted when reading GitHub's `/releases/latest` JSON payload (256 KiB).
const MAX_RELEASE_JSON_BYTES: u64 = 256 * 1024;

/// CI environment variables that automatically suppress interactive update notices.
const CI_ENV_VARS: &[&str] = &[
    "CI",
    "CONTINUOUS_INTEGRATION",
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "BUILDKITE",
    "CIRCLECI",
    "JENKINS_URL",
    "TF_BUILD",
];

/// Scheduling mode chosen for a CLI invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateCheckMode {
    /// Do not read cache, perform network I/O, or emit any notice.
    Disabled,
    /// Instant cache-only notice (no network request), used for bare `stoke`, `--help`, `help`, `list`.
    CacheOnly,
    /// Print cached notice immediately before starting a long-running interactive command (`serve`,
    /// `dev`) and silently refresh a stale cache in a detached background thread.
    BeforeLongRunning,
    /// Refresh stale cache concurrently while the command executes and print any notice to
    /// `stderr` after the command exits successfully.
    AfterCommand,
}

/// Tailor the upgrade suggestion to the command and workspace context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateNoticeContext {
    /// `stoke init` / `stoke:init`
    Init,
    /// Invoked inside a directory containing `config/stoke.yaml`.
    InSite,
    /// Invoked outside a Stoke site directory.
    OutsideSite,
}

/// Parsed classification of a CLI invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateCheckPlan {
    pub mode: UpdateCheckMode,
    pub context: UpdateNoticeContext,
}

/// On-disk JSON representation stored in `update-check.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckCache {
    /// Normalized release API base URL this cache entry applies to.
    #[serde(default)]
    pub api_base: String,
    /// Unix timestamp (seconds) of the last successful release check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
    /// Highest stable semantic version observed (e.g. `"0.4.1"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    /// Unix timestamp (seconds) of the last failed release check (for retry backoff).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failed_at: Option<i64>,
}

/// Freshness state of an existing [`UpdateCheckCache`] entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheFreshness {
    /// Last successful check is within [`UPDATE_CACHE_TTL_SECS`].
    Fresh(Option<Version>),
    /// Last check failed within [`UPDATE_FAILURE_BACKOFF_SECS`]; skip network and keep any
    /// previously observed version.
    FailureBackoff(Option<Version>),
    /// Cache is missing, mismatched, corrupted, or expired.
    Stale,
}

#[derive(Debug, Deserialize)]
struct LatestReleasePayload {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// Guard started before a CLI command runs and finalized via [`Self::finish_and_print`].
pub struct UpdateCheckGuard {
    mode: UpdateCheckMode,
    context: UpdateNoticeContext,
    current_version: Version,
    started: Instant,
    use_color: bool,
    cached_latest: Option<Version>,
    rx: Option<Receiver<Option<Version>>>,
}

impl UpdateCheckGuard {
    fn disabled() -> Self {
        Self {
            mode: UpdateCheckMode::Disabled,
            context: UpdateNoticeContext::OutsideSite,
            current_version: Version::new(0, 0, 0),
            started: Instant::now(),
            use_color: false,
            cached_latest: None,
            rx: None,
        }
    }

    /// Evaluates eligibility for the current process arguments/environment and starts any
    /// background refresh needed. Never blocks and never returns errors.
    #[must_use]
    pub fn start_from_process_args() -> Self {
        let stderr_is_tty = std::io::stderr().is_terminal();
        if !stderr_is_tty || is_env_disabled(|key| std::env::var(key).ok()) {
            return Self::disabled();
        }

        let in_site = std::env::current_dir()
            .ok()
            .is_some_and(|cwd| cwd.join("config/stoke.yaml").is_file());
        let plan = classify_cli_args(std::env::args_os(), true, in_site);
        if plan.mode == UpdateCheckMode::Disabled {
            return Self::disabled();
        }

        let Ok(current_version) = parse_semver_version(env!("CARGO_PKG_VERSION")) else {
            return Self::disabled();
        };
        let Some(cache_path) = default_cache_path(|key| std::env::var_os(key)) else {
            return Self::disabled();
        };
        let api_base = resolve_api_base(|key| std::env::var(key).ok());
        let use_color = stderr_is_tty && std::env::var_os("NO_COLOR").is_none();
        let now = unix_now_secs();

        Self::start_with_options(
            plan,
            current_version,
            cache_path,
            api_base,
            use_color,
            now,
        )
    }

    fn start_with_options(
        plan: UpdateCheckPlan,
        current_version: Version,
        cache_path: PathBuf,
        api_base: String,
        use_color: bool,
        now: i64,
    ) -> Self {
        let existing_cache = read_cache_file(&cache_path);
        let freshness = evaluate_cache_freshness(existing_cache.as_ref(), &api_base, now);

        match plan.mode {
            UpdateCheckMode::Disabled => Self::disabled(),
            UpdateCheckMode::CacheOnly => {
                let cached_latest = match freshness {
                    CacheFreshness::Fresh(ver) | CacheFreshness::FailureBackoff(ver) => ver,
                    CacheFreshness::Stale => None,
                };
                Self {
                    mode: UpdateCheckMode::CacheOnly,
                    context: plan.context,
                    current_version,
                    started: Instant::now(),
                    use_color,
                    cached_latest,
                    rx: None,
                }
            }
            UpdateCheckMode::BeforeLongRunning => {
                match freshness {
                    CacheFreshness::Fresh(Some(latest))
                    | CacheFreshness::FailureBackoff(Some(latest)) => {
                        if let Some(msg) = format_update_notice(
                            &current_version,
                            &latest,
                            plan.context,
                            use_color,
                        ) {
                            let _ = std::io::stderr().write_all(msg.as_bytes());
                        }
                    }
                    CacheFreshness::Fresh(None) | CacheFreshness::FailureBackoff(None) => {}
                    CacheFreshness::Stale => {
                        // Silently warm the cache in the background while the long-running
                        // server/dev process runs so subsequent CLI invocations see it instantly.
                        let _ = spawn_background_refresh(cache_path, api_base, existing_cache);
                    }
                }
                Self::disabled()
            }
            UpdateCheckMode::AfterCommand => match freshness {
                CacheFreshness::Fresh(ver) | CacheFreshness::FailureBackoff(ver) => Self {
                    mode: UpdateCheckMode::AfterCommand,
                    context: plan.context,
                    current_version,
                    started: Instant::now(),
                    use_color,
                    cached_latest: ver,
                    rx: None,
                },
                CacheFreshness::Stale => {
                    let rx = spawn_background_refresh(cache_path, api_base, existing_cache);
                    Self {
                        mode: UpdateCheckMode::AfterCommand,
                        context: plan.context,
                        current_version,
                        started: Instant::now(),
                        use_color,
                        cached_latest: None,
                        rx,
                    }
                }
            },
        }
    }

    /// Waits up to the remaining bounded grace window (if a background refresh is in flight) and
    /// prints a non-blocking update notice to `stderr` when the command succeeded and a newer
    /// stable release is available.
    pub fn finish_and_print(self, exit_code: ExitCode) {
        if exit_code != ExitCode::SUCCESS
            || !matches!(
                self.mode,
                UpdateCheckMode::AfterCommand | UpdateCheckMode::CacheOnly
            )
        {
            return;
        }

        let latest = if let Some(rx) = self.rx {
            let remaining = MAX_POST_COMMAND_WAIT.saturating_sub(self.started.elapsed());
            rx.recv_timeout(remaining).ok().flatten()
        } else {
            self.cached_latest
        };

        let Some(latest) = latest else {
            return;
        };

        if let Some(msg) =
            format_update_notice(&self.current_version, &latest, self.context, self.use_color)
        {
            let _ = std::io::stderr().write_all(msg.as_bytes());
        }
    }
}

/// Records a freshly observed latest stable release version into the local cache (called by
/// `stoke upgrade` after a successful GitHub Releases lookup so subsequent CLI invocations do not
/// display stale update notices or re-query GitHub for 24 hours).
pub(crate) fn record_observed_latest_release(api_base: &str, latest: &Version) {
    if !latest.pre.is_empty() || is_env_disabled(|key| std::env::var(key).ok()) {
        return;
    }
    let Some(cache_path) = default_cache_path(|key| std::env::var_os(key)) else {
        return;
    };
    let normalized = api_base.trim().trim_end_matches('/').to_owned();
    if normalized.is_empty() {
        return;
    }
    let cache = UpdateCheckCache {
        api_base: normalized,
        checked_at: Some(unix_now_secs()),
        latest_version: Some(latest.to_string()),
        last_failed_at: None,
    };
    let _ = write_cache_file(&cache_path, &cache);
}

/// Returns `true` when environment variables disable update checks (`STOKE_NO_UPDATE_NOTIFIER` or
/// standard CI environment markers).
#[must_use]
pub fn is_env_disabled<F>(mut get_env: F) -> bool
where
    F: FnMut(&str) -> Option<String>,
{
    if get_env(NO_UPDATE_NOTIFIER_ENV)
        .as_deref()
        .is_some_and(is_truthy_env_value)
    {
        return true;
    }
    CI_ENV_VARS
        .iter()
        .any(|var| get_env(var).as_deref().is_some_and(is_truthy_env_value))
}

fn is_truthy_env_value(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && !matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
}

fn is_safe_no_value_global_flag(arg: &str) -> bool {
    matches!(arg, "-q" | "--quiet" | "-n" | "--no-interaction" | "--verbose")
        || arg.strip_prefix('-').is_some_and(|flags| {
            !flags.is_empty() && flags.chars().all(|c| matches!(c, 'v' | 'q' | 'n'))
        })
}

fn is_quiet_or_non_interactive_flag(arg: &str) -> bool {
    matches!(arg, "-q" | "--quiet" | "-n" | "--no-interaction" | "--json")
        || arg.strip_prefix('-').is_some_and(|flags| {
            !flags.is_empty()
                && !flags.starts_with('-')
                && flags.chars().all(|c| matches!(c, 'v' | 'q' | 'n'))
                && flags.chars().any(|c| matches!(c, 'q' | 'n'))
        })
}

/// Classifies a CLI invocation to decide whether and when an update check should run.
#[must_use]
pub fn classify_cli_args<I, T>(args: I, stderr_is_tty: bool, in_site: bool) -> UpdateCheckPlan
where
    I: IntoIterator<Item = T>,
    T: AsRef<OsStr>,
{
    let default_context = if in_site {
        UpdateNoticeContext::InSite
    } else {
        UpdateNoticeContext::OutsideSite
    };
    if !stderr_is_tty {
        return UpdateCheckPlan {
            mode: UpdateCheckMode::Disabled,
            context: default_context,
        };
    }

    let mut subcommand: Option<String> = None;
    let mut saw_unknown_leading_flag = false;
    let mut saw_help = false;

    for raw in args.into_iter().skip(1) {
        let Some(arg) = raw.as_ref().to_str() else {
            return UpdateCheckPlan {
                mode: UpdateCheckMode::Disabled,
                context: default_context,
            };
        };
        if arg == "--" {
            break;
        }
        if is_quiet_or_non_interactive_flag(arg) {
            return UpdateCheckPlan {
                mode: UpdateCheckMode::Disabled,
                context: default_context,
            };
        }
        if matches!(arg, "-V") || (arg == "--version" && subcommand.is_none()) {
            return UpdateCheckPlan {
                mode: UpdateCheckMode::Disabled,
                context: default_context,
            };
        }
        if matches!(arg, "-h" | "--help") {
            saw_help = true;
            continue;
        }
        if subcommand.is_none() && !saw_unknown_leading_flag {
            if arg.starts_with('-') {
                if is_safe_no_value_global_flag(arg) {
                    continue;
                }
                saw_unknown_leading_flag = true;
                continue;
            }
            subcommand = Some(arg.to_owned());
        }
    }

    if saw_unknown_leading_flag && subcommand.is_none() {
        return UpdateCheckPlan {
            mode: UpdateCheckMode::Disabled,
            context: default_context,
        };
    }

    if saw_help {
        let mode = if subcommand.is_none() {
            UpdateCheckMode::CacheOnly
        } else {
            UpdateCheckMode::Disabled
        };
        return UpdateCheckPlan {
            mode,
            context: default_context,
        };
    }

    match subcommand.as_deref() {
        None => UpdateCheckPlan {
            mode: UpdateCheckMode::CacheOnly,
            context: default_context,
        },
        Some("help" | "list") => UpdateCheckPlan {
            mode: UpdateCheckMode::CacheOnly,
            context: default_context,
        },
        Some(
            "__git-cred"
            | "mcp"
            | "stoke:mcp"
            | "upgrade"
            | "stoke:upgrade"
            | "key:generate"
            | "reverb:start"
            | "schedule:work"
            | "schedule:run",
        ) => UpdateCheckPlan {
            mode: UpdateCheckMode::Disabled,
            context: default_context,
        },
        Some(cmd) if cmd.starts_with("queue:") => UpdateCheckPlan {
            mode: UpdateCheckMode::Disabled,
            context: default_context,
        },
        Some("serve" | "dev" | "stoke:dev") => UpdateCheckPlan {
            mode: UpdateCheckMode::BeforeLongRunning,
            context: default_context,
        },
        Some("init" | "stoke:init" | "new" | "stoke:new") => UpdateCheckPlan {
            mode: UpdateCheckMode::AfterCommand,
            context: UpdateNoticeContext::Init,
        },
        Some(_) => UpdateCheckPlan {
            mode: UpdateCheckMode::AfterCommand,
            context: default_context,
        },
    }
}

/// Resolves the per-user cache file path (`$XDG_CACHE_HOME/stoke/update-check.json`, falling back
/// to `$HOME/.cache/stoke/update-check.json` on Unix or `%LOCALAPPDATA%\stoke\update-check.json`
/// on Windows).
#[must_use]
pub fn default_cache_path<F>(mut get_env: F) -> Option<PathBuf>
where
    F: FnMut(&str) -> Option<std::ffi::OsString>,
{
    if let Some(xdg) = get_env("XDG_CACHE_HOME") {
        let path = PathBuf::from(&xdg);
        if !xdg.is_empty() && path.is_absolute() {
            return Some(path.join("stoke").join("update-check.json"));
        }
    }

    #[cfg(windows)]
    if let Some(local_app_data) = get_env("LOCALAPPDATA") {
        let path = PathBuf::from(&local_app_data);
        if !local_app_data.is_empty() && path.is_absolute() {
            return Some(path.join("stoke").join("update-check.json"));
        }
    }

    if let Some(home) = get_env("HOME") {
        let path = PathBuf::from(&home);
        if !home.is_empty() && path.is_absolute() {
            return Some(path.join(".cache").join("stoke").join("update-check.json"));
        }
    }

    None
}

/// Evaluates whether a cached entry is fresh, in failure backoff, or stale.
#[must_use]
pub fn evaluate_cache_freshness(
    cache: Option<&UpdateCheckCache>,
    api_base: &str,
    now_secs: i64,
) -> CacheFreshness {
    let Some(entry) = cache else {
        return CacheFreshness::Stale;
    };
    if entry.api_base != api_base {
        return CacheFreshness::Stale;
    }

    let parsed_latest = entry
        .latest_version
        .as_deref()
        .and_then(|raw| parse_semver_version(raw).ok())
        .filter(|ver| ver.pre.is_empty());

    if let Some(checked_at) = entry.checked_at
        && checked_at <= now_secs.saturating_add(FUTURE_CLOCK_SKEW_TOLERANCE_SECS)
        && now_secs.saturating_sub(checked_at) < UPDATE_CACHE_TTL_SECS
    {
        return CacheFreshness::Fresh(parsed_latest);
    }

    if let Some(failed_at) = entry.last_failed_at
        && failed_at <= now_secs.saturating_add(FUTURE_CLOCK_SKEW_TOLERANCE_SECS)
        && now_secs.saturating_sub(failed_at) < UPDATE_FAILURE_BACKOFF_SECS
    {
        return CacheFreshness::FailureBackoff(parsed_latest);
    }

    CacheFreshness::Stale
}

/// Formats a non-blocking update notice if `latest > current`.
///
/// Formats exclusively from parsed [`Version`] values so no untrusted API strings can reach the
/// terminal.
#[must_use]
pub fn format_update_notice(
    current: &Version,
    latest: &Version,
    context: UpdateNoticeContext,
    use_color: bool,
) -> Option<String> {
    if !latest.pre.is_empty() || latest <= current {
        return None;
    }

    let header = if use_color {
        format!("\x1b[33;1mUpdate available:\x1b[0m Stoke v{current} -> v{latest}")
    } else {
        format!("Update available: Stoke v{current} -> v{latest}")
    };

    let hint = match context {
        UpdateNoticeContext::Init => {
            "Run `stoke upgrade` in the new site directory to upgrade the binary and sync starter files (or `stoke upgrade --binary-only`)."
        }
        UpdateNoticeContext::InSite => {
            "Run `stoke upgrade` to update the binary and site workspace."
        }
        UpdateNoticeContext::OutsideSite => {
            "Run `stoke upgrade --binary-only` (or `stoke upgrade` inside a site directory)."
        }
    };

    Some(format!("\n{header}\n{hint}\n"))
}

/// Safely reads and parses `update-check.json`, refusing symlinks, non-regular files, and files
/// exceeding [`MAX_CACHE_FILE_BYTES`].
#[must_use]
pub fn read_cache_file(path: &Path) -> Option<UpdateCheckCache> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_CACHE_FILE_BYTES {
        return None;
    }

    let mut open_opts = OpenOptions::new();
    open_opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open_opts.custom_flags(libc::O_NOFOLLOW);
    }

    let file = open_opts.open(path).ok()?;
    let fd_meta = file.metadata().ok()?;
    if !fd_meta.is_file() || fd_meta.len() > MAX_CACHE_FILE_BYTES {
        return None;
    }

    let mut buf = Vec::new();
    file.take(MAX_CACHE_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > MAX_CACHE_FILE_BYTES {
        return None;
    }

    serde_json::from_slice(&buf).ok()
}

/// Atomically writes `update-check.json` with restrictive permissions, refusing symlinked parents
/// or targets.
pub fn write_cache_file(path: &Path, cache: &UpdateCheckCache) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "cache path has no parent directory".to_owned())?;

    if !parent.exists() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create cache directory: {err}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }

    let parent_meta = fs::symlink_metadata(parent)
        .map_err(|err| format!("failed to inspect cache directory: {err}"))?;
    if !parent_meta.file_type().is_dir() {
        return Err("refusing to write update cache into non-directory or symlink".to_owned());
    }

    if let Ok(existing_meta) = fs::symlink_metadata(path)
        && !existing_meta.file_type().is_file()
    {
        return Err("refusing to overwrite non-regular or symlinked update cache".to_owned());
    }

    let mut serialized = serde_json::to_vec(cache)
        .map_err(|err| format!("failed to serialize update cache: {err}"))?;
    serialized.push(b'\n');

    let mut temp = TempFileBuilder::new()
        .prefix(".update-check-")
        .tempfile_in(parent)
        .map_err(|err| format!("failed to create temp update cache: {err}"))?;
    temp.write_all(&serialized)
        .map_err(|err| format!("failed to write temp update cache: {err}"))?;
    temp.flush()
        .map_err(|err| format!("failed to flush temp update cache: {err}"))?;
    temp.persist(path)
        .map_err(|err| format!("failed to persist update cache: {err}"))?;

    Ok(())
}

/// Fetches the latest stable semantic version from GitHub Releases (or a validated
/// `STOKE_RELEASE_API_BASE` mirror), enforcing bounded response reading, trusted redirect targets,
/// and short connect/request timeouts.
pub async fn fetch_latest_stable_version(api_base: &str) -> Result<Version, String> {
    let api_base_url = validate_api_base_url(api_base)?;
    let allow_loopback_http = api_base_url.scheme() == "http" && is_loopback_url(&api_base_url);

    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }

    let api_base_for_redirect = api_base_url.clone();
    let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 3 {
            return attempt.error("too many redirects");
        }
        if is_trusted_release_url(attempt.url(), &api_base_for_redirect, allow_loopback_http) {
            attempt.follow()
        } else {
            attempt.error("untrusted redirect target")
        }
    });

    let mut builder = reqwest::Client::builder()
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .timeout(HTTP_REQUEST_TIMEOUT)
        .user_agent(format!("stoke-cli/{}", env!("CARGO_PKG_VERSION")))
        .redirect(redirect_policy);
    if allow_loopback_http {
        builder = builder.no_proxy();
    }
    let client = builder
        .build()
        .map_err(|err| format!("failed to build update-check HTTP client: {err}"))?;

    let url = format!(
        "{}/repos/{GITHUB_REPO}/releases/latest",
        api_base_url.as_str().trim_end_matches('/')
    );
    let resp = apply_github_api_headers(client.get(&url), &api_base_url)
        .send()
        .await
        .map_err(|err| format!("release check request failed: {err}"))?;

    if !resp.status().is_success() {
        return Err(format!("release check returned HTTP {}", resp.status()));
    }

    if let Some(len) = resp.content_length()
        && len > MAX_RELEASE_JSON_BYTES
    {
        return Err(format!("release check payload too large ({len} bytes)"));
    }

    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|err| format!("release check stream error: {err}"))?;
        if (body.len() as u64).saturating_add(chunk.len() as u64) > MAX_RELEASE_JSON_BYTES {
            return Err("release check payload exceeded maximum byte cap".to_owned());
        }
        body.extend_from_slice(&chunk);
    }

    let payload: LatestReleasePayload = serde_json::from_slice(&body)
        .map_err(|err| format!("invalid release check JSON: {err}"))?;
    if payload.draft || payload.prerelease {
        return Err("latest release is draft or prerelease".to_owned());
    }

    let version = parse_semver_version(&payload.tag_name)
        .map_err(|err| format!("invalid release semver '{}': {err}", payload.tag_name))?;
    if !version.pre.is_empty() {
        return Err("latest release tag carries prerelease metadata".to_owned());
    }

    Ok(version)
}

/// Runs a single cache-aware release check (used both by the background refresh thread and tests).
pub async fn check_and_update_cache(
    cache_path: &Path,
    api_base: &str,
    existing_cache: Option<UpdateCheckCache>,
    now_secs: i64,
) -> Option<Version> {
    let normalized_base = api_base.trim().trim_end_matches('/').to_owned();
    match fetch_latest_stable_version(&normalized_base).await {
        Ok(version) => {
            let updated = UpdateCheckCache {
                api_base: normalized_base,
                checked_at: Some(now_secs),
                latest_version: Some(version.to_string()),
                last_failed_at: None,
            };
            let _ = write_cache_file(cache_path, &updated);
            Some(version)
        }
        Err(_) => {
            let prev = existing_cache.filter(|c| c.api_base == normalized_base);
            let preserved_latest = prev
                .as_ref()
                .and_then(|c| c.latest_version.as_deref())
                .and_then(|raw| parse_semver_version(raw).ok())
                .filter(|ver| ver.pre.is_empty());
            let failed_cache = UpdateCheckCache {
                api_base: normalized_base,
                checked_at: prev.as_ref().and_then(|c| c.checked_at),
                latest_version: prev.and_then(|c| c.latest_version),
                last_failed_at: Some(now_secs),
            };
            let _ = write_cache_file(cache_path, &failed_cache);
            preserved_latest
        }
    }
}

fn spawn_background_refresh(
    cache_path: PathBuf,
    api_base: String,
    existing_cache: Option<UpdateCheckCache>,
) -> Option<Receiver<Option<Version>>> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }

    let (tx, rx) = mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("stoke-update-check".to_owned())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                let _ = tx.send(None);
                return;
            };
            let result = rt.block_on(check_and_update_cache(
                &cache_path,
                &api_base,
                existing_cache,
                unix_now_secs(),
            ));
            let _ = tx.send(result);
        });

    match spawned {
        Ok(_) => Some(rx),
        Err(_) => None,
    }
}

fn resolve_api_base<F>(mut get_env: F) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    get_env(RELEASE_API_BASE_ENV)
        .map(|v| v.trim().trim_end_matches('/').to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_GITHUB_API_BASE.to_owned())
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    fn env_map(pairs: &[(&str, &str)]) -> impl FnMut(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn env_opt_out_and_ci_markers_disable_notifier() {
        assert!(!is_env_disabled(env_map(&[])));
        assert!(!is_env_disabled(env_map(&[("STOKE_NO_UPDATE_NOTIFIER", "0")])));
        assert!(!is_env_disabled(env_map(&[("STOKE_NO_UPDATE_NOTIFIER", "false")])));
        assert!(!is_env_disabled(env_map(&[("STOKE_NO_UPDATE_NOTIFIER", "off")])));
        assert!(!is_env_disabled(env_map(&[("CI", "false")])));

        assert!(is_env_disabled(env_map(&[("STOKE_NO_UPDATE_NOTIFIER", "1")])));
        assert!(is_env_disabled(env_map(&[("STOKE_NO_UPDATE_NOTIFIER", "true")])));
        assert!(is_env_disabled(env_map(&[("CI", "true")])));
        assert!(is_env_disabled(env_map(&[("GITHUB_ACTIONS", "true")])));
        assert!(is_env_disabled(env_map(&[("GITLAB_CI", "1")])));
        assert!(is_env_disabled(env_map(&[("BUILDKITE", "true")])));
    }

    #[test]
    fn classify_cli_args_enforces_tty_machine_commands_and_contexts() {
        // Non-TTY always disabled.
        assert_eq!(
            classify_cli_args(["stoke", "init"], false, false).mode,
            UpdateCheckMode::Disabled
        );

        // `init` runs AfterCommand with Init context.
        assert_eq!(
            classify_cli_args(["stoke", "init", "--name", "Acme"], true, false),
            UpdateCheckPlan {
                mode: UpdateCheckMode::AfterCommand,
                context: UpdateNoticeContext::Init,
            }
        );
        assert_eq!(
            classify_cli_args(["stoke", "stoke:init"], true, true),
            UpdateCheckPlan {
                mode: UpdateCheckMode::AfterCommand,
                context: UpdateNoticeContext::Init,
            }
        );
        assert_eq!(
            classify_cli_args(["stoke", "new", "my-site"], true, false),
            UpdateCheckPlan {
                mode: UpdateCheckMode::AfterCommand,
                context: UpdateNoticeContext::Init,
            }
        );
        assert_eq!(
            classify_cli_args(["stoke", "stoke:new", "my-site"], true, true),
            UpdateCheckPlan {
                mode: UpdateCheckMode::AfterCommand,
                context: UpdateNoticeContext::Init,
            }
        );

        // Normal commands respect site context.
        assert_eq!(
            classify_cli_args(["stoke", "validate"], true, true),
            UpdateCheckPlan {
                mode: UpdateCheckMode::AfterCommand,
                context: UpdateNoticeContext::InSite,
            }
        );
        assert_eq!(
            classify_cli_args(["stoke", "build", "--static"], true, false),
            UpdateCheckPlan {
                mode: UpdateCheckMode::AfterCommand,
                context: UpdateNoticeContext::OutsideSite,
            }
        );

        // Long-running interactive commands print cached notice before starting.
        for cmd in ["serve", "dev", "stoke:dev"] {
            assert_eq!(
                classify_cli_args(["stoke", cmd], true, true).mode,
                UpdateCheckMode::BeforeLongRunning,
                "expected BeforeLongRunning for {cmd}"
            );
        }

        // Bare `stoke`, top-level `--help`/`-h`, `help`, `list` are CacheOnly (never block).
        for args in [
            &["stoke"][..],
            &["stoke", "--help"][..],
            &["stoke", "-h"][..],
            &["stoke", "help"][..],
            &["stoke", "list"][..],
        ] {
            assert_eq!(
                classify_cli_args(args, true, false).mode,
                UpdateCheckMode::CacheOnly,
                "expected CacheOnly for {args:?}"
            );
        }

        // Machine-facing, quiet, JSON, version, subcommand help, upgrade, and workers are disabled.
        for args in [
            &["stoke", "--version"][..],
            &["stoke", "-V"][..],
            &["stoke", "init", "--help"][..],
            &["stoke", "validate", "--json"][..],
            &["stoke", "-q", "init"][..],
            &["stoke", "--quiet", "validate"][..],
            &["stoke", "-vq", "build"][..],
            &["stoke", "-n", "init"][..],
            &["stoke", "--no-interaction", "init"][..],
            &["stoke", "mcp"][..],
            &["stoke", "stoke:mcp"][..],
            &["stoke", "upgrade"][..],
            &["stoke", "stoke:upgrade", "--dry-run"][..],
            &["stoke", "__git-cred", "get"][..],
            &["stoke", "key:generate"][..],
            &["stoke", "queue:work"][..],
            &["stoke", "queue:listen"][..],
            &["stoke", "reverb:start"][..],
            &["stoke", "schedule:run"][..],
            &["stoke", "schedule:work"][..],
        ] {
            assert_eq!(
                classify_cli_args(args, true, true).mode,
                UpdateCheckMode::Disabled,
                "expected Disabled for {args:?}"
            );
        }
    }

    #[test]
    fn evaluate_cache_freshness_honors_ttl_backoff_api_base_and_clock_skew() {
        let now = 1_800_000_000_i64;
        let base = "https://api.github.com";

        let fresh = UpdateCheckCache {
            api_base: base.to_owned(),
            checked_at: Some(now - 3600),
            latest_version: Some("0.4.2".to_owned()),
            last_failed_at: None,
        };
        assert_eq!(
            evaluate_cache_freshness(Some(&fresh), base, now),
            CacheFreshness::Fresh(Some(Version::new(0, 4, 2)))
        );

        // Different API base invalidates cache.
        assert_eq!(
            evaluate_cache_freshness(Some(&fresh), "http://127.0.0.1:9999", now),
            CacheFreshness::Stale
        );

        // Expired after 24h.
        let expired = UpdateCheckCache {
            checked_at: Some(now - UPDATE_CACHE_TTL_SECS),
            ..fresh.clone()
        };
        assert_eq!(
            evaluate_cache_freshness(Some(&expired), base, now),
            CacheFreshness::Stale
        );

        // Failure backoff active within 1h and preserves previously observed version.
        let backoff = UpdateCheckCache {
            api_base: base.to_owned(),
            checked_at: Some(now - UPDATE_CACHE_TTL_SECS - 10),
            latest_version: Some("0.4.2".to_owned()),
            last_failed_at: Some(now - 600),
        };
        assert_eq!(
            evaluate_cache_freshness(Some(&backoff), base, now),
            CacheFreshness::FailureBackoff(Some(Version::new(0, 4, 2)))
        );

        // Failure backoff expires after 1h.
        let backoff_expired = UpdateCheckCache {
            last_failed_at: Some(now - UPDATE_FAILURE_BACKOFF_SECS),
            ..backoff
        };
        assert_eq!(
            evaluate_cache_freshness(Some(&backoff_expired), base, now),
            CacheFreshness::Stale
        );

        // Far-future clock-skewed timestamp is treated as stale.
        let future = UpdateCheckCache {
            checked_at: Some(now + FUTURE_CLOCK_SKEW_TOLERANCE_SECS + 10),
            ..fresh
        };
        assert_eq!(
            evaluate_cache_freshness(Some(&future), base, now),
            CacheFreshness::Stale
        );
    }

    #[test]
    fn format_update_notice_handles_semver_contexts_and_color() {
        let v040 = Version::new(0, 4, 0);
        let v041 = Version::new(0, 4, 1);
        let pre = Version::parse("0.5.0-beta.1").unwrap();

        assert_eq!(
            format_update_notice(&v041, &v041, UpdateNoticeContext::Init, false),
            None
        );
        assert_eq!(
            format_update_notice(&v041, &v040, UpdateNoticeContext::Init, false),
            None
        );
        assert_eq!(
            format_update_notice(&v040, &pre, UpdateNoticeContext::Init, false),
            None
        );

        let init_msg =
            format_update_notice(&v040, &v041, UpdateNoticeContext::Init, false).unwrap();
        assert!(init_msg.contains("Update available: Stoke v0.4.0 -> v0.4.1"));
        assert!(init_msg.contains("new site directory"));
        assert!(init_msg.contains("stoke upgrade --binary-only"));
        assert!(!init_msg.contains("\x1b["));

        let site_msg =
            format_update_notice(&v040, &v041, UpdateNoticeContext::InSite, true).unwrap();
        assert!(site_msg.contains("\x1b[33;1mUpdate available:\x1b[0m Stoke v0.4.0 -> v0.4.1"));
        assert!(site_msg.contains("Run `stoke upgrade` to update the binary and site workspace."));

        let outside_msg =
            format_update_notice(&v040, &v041, UpdateNoticeContext::OutsideSite, false).unwrap();
        assert!(outside_msg.contains("Run `stoke upgrade --binary-only`"));
    }

    #[test]
    fn cache_file_round_trips_and_rejects_symlinks_and_oversized_files() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("stoke").join("update-check.json");

        let entry = UpdateCheckCache {
            api_base: DEFAULT_GITHUB_API_BASE.to_owned(),
            checked_at: Some(1_800_000_000),
            latest_version: Some("0.4.1".to_owned()),
            last_failed_at: None,
        };
        write_cache_file(&path, &entry).expect("write cache");
        assert_eq!(read_cache_file(&path), Some(entry.clone()));

        // Oversized cache file is ignored safely.
        let big = vec![b' '; (MAX_CACHE_FILE_BYTES as usize) + 64];
        fs::write(&path, big).unwrap();
        assert_eq!(read_cache_file(&path), None);

        // Corrupt JSON is ignored safely.
        fs::write(&path, "{not-json").unwrap();
        assert_eq!(read_cache_file(&path), None);

        // Symlinked cache file is refused on both read and write.
        #[cfg(unix)]
        {
            let target = dir.path().join("real.json");
            fs::write(&target, serde_json::to_vec(&entry).unwrap()).unwrap();
            let link = dir.path().join("stoke").join("link.json");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert_eq!(read_cache_file(&link), None);
            assert!(write_cache_file(&link, &entry).is_err());
        }
    }

    async fn spawn_mock_release_server(
        status: &'static str,
        body: String,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_task = Arc::clone(&hits);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                hits_task.fetch_add(1, Ordering::SeqCst);
                let mut req_buf = [0u8; 2048];
                let _ = socket.read(&mut req_buf).await;
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        (format!("http://127.0.0.1:{}", addr.port()), hits, handle)
    }

    #[tokio::test]
    async fn check_and_update_cache_fetches_caches_and_backs_off_on_error() {
        let dir = TempDir::new().unwrap();
        let cache_path = dir.path().join("stoke").join("update-check.json");
        let now = 1_800_000_000_i64;

        let (api_base, hits, server) = spawn_mock_release_server(
            "200 OK",
            r#"{"tag_name":"v99.1.0","draft":false,"prerelease":false}"#.to_owned(),
        )
        .await;

        let ver = check_and_update_cache(&cache_path, &api_base, None, now).await;
        assert_eq!(ver, Some(Version::new(99, 1, 0)));
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let cached = read_cache_file(&cache_path).expect("cache written");
        assert_eq!(cached.api_base, api_base);
        assert_eq!(cached.latest_version.as_deref(), Some("99.1.0"));
        assert_eq!(cached.checked_at, Some(now));
        assert_eq!(cached.last_failed_at, None);
        assert_eq!(
            evaluate_cache_freshness(Some(&cached), &api_base, now + 60),
            CacheFreshness::Fresh(Some(Version::new(99, 1, 0)))
        );
        server.abort();

        // Now verify HTTP 500 records failure backoff and preserves previously observed version.
        let (err_base, err_hits, err_server) =
            spawn_mock_release_server("500 Internal Server Error", r#"{"message":"boom"}"#.to_owned())
                .await;
        let prev = UpdateCheckCache {
            api_base: err_base.clone(),
            checked_at: Some(now - UPDATE_CACHE_TTL_SECS - 10),
            latest_version: Some("99.1.0".to_owned()),
            last_failed_at: None,
        };
        let preserved =
            check_and_update_cache(&cache_path, &err_base, Some(prev), now).await;
        assert_eq!(preserved, Some(Version::new(99, 1, 0)));
        assert_eq!(err_hits.load(Ordering::SeqCst), 1);

        let failed_cached = read_cache_file(&cache_path).expect("failure cache written");
        assert_eq!(failed_cached.last_failed_at, Some(now));
        assert_eq!(
            evaluate_cache_freshness(Some(&failed_cached), &err_base, now + 60),
            CacheFreshness::FailureBackoff(Some(Version::new(99, 1, 0)))
        );
        err_server.abort();
    }

    #[tokio::test]
    async fn fetch_latest_stable_version_rejects_draft_prerelease_and_oversized_payloads() {
        let (pre_base, _, pre_server) = spawn_mock_release_server(
            "200 OK",
            r#"{"tag_name":"v99.0.0-rc.1","draft":false,"prerelease":true}"#.to_owned(),
        )
        .await;
        assert!(fetch_latest_stable_version(&pre_base).await.is_err());
        pre_server.abort();

        let (draft_base, _, draft_server) = spawn_mock_release_server(
            "200 OK",
            r#"{"tag_name":"v99.0.0","draft":true,"prerelease":false}"#.to_owned(),
        )
        .await;
        assert!(fetch_latest_stable_version(&draft_base).await.is_err());
        draft_server.abort();

        let huge_body = format!(
            "{{\"tag_name\":\"v99.0.0\",\"padding\":\"{}\"}}",
            "a".repeat((MAX_RELEASE_JSON_BYTES as usize) + 1024)
        );
        let (big_base, _, big_server) = spawn_mock_release_server("200 OK", huge_body).await;
        assert!(fetch_latest_stable_version(&big_base).await.is_err());
        big_server.abort();
    }
}
