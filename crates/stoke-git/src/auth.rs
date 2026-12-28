//! Secret-safe Git & GitHub authentication, RS256 GitHub App JWT signing, cached Installation
//! Access Tokens, scoped ephemeral `credential.helper` execution, hardened SSH Deploy Key
//! invocation with pinned GitHub host keys, and defense-in-depth output redaction (`T9.2`, `R9.1`).

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, Read as _, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use aws_lc_rs::rand as aws_rand;
use aws_lc_rs::signature::{self, RsaKeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD as BASE64_URL};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use stoke_core::config::{GitAuthConfig, GitAuthMethod};
use tempfile::TempDir;
use thiserror::Error;
use tokio::sync::Mutex;

/// Environment variable carrying an inline GitHub App RSA private key (PEM or base64-encoded PEM).
pub const ENV_GITHUB_APP_PRIVATE_KEY: &str = "STOKE_GIT_GITHUB_APP_PRIVATE_KEY";

/// Environment variable carrying a filesystem path to a GitHub App RSA private key PEM file.
pub const ENV_GITHUB_APP_PRIVATE_KEY_PATH: &str = "STOKE_GIT_GITHUB_APP_PRIVATE_KEY_PATH";

/// Environment variable carrying a fine-grained GitHub PAT or generic HTTPS Git token.
pub const ENV_GIT_TOKEN: &str = "STOKE_GIT_TOKEN";

/// Environment variable carrying an inline SSH Deploy Key private key (PEM/OpenSSH or base64).
pub const ENV_SSH_PRIVATE_KEY: &str = "STOKE_GIT_SSH_PRIVATE_KEY";

/// Environment variable carrying a filesystem path to an SSH Deploy Key private key file.
pub const ENV_SSH_PRIVATE_KEY_PATH: &str = "STOKE_GIT_SSH_PRIVATE_KEY_PATH";

/// Maximum private key file size read from disk (64 KiB).
const MAX_KEY_FILE_BYTES: usize = 64 * 1024;

/// Maximum credential helper stdin payload read (64 KiB).
const MAX_CRED_STDIN_BYTES: usize = 64 * 1024;

/// Maximum credential token file size read by `stoke __git-cred` (16 KiB).
const MAX_CRED_FILE_BYTES: usize = 16 * 1024;

/// Minimum remaining lifetime required to reuse a cached GitHub App Installation Access Token.
const IAT_REFRESH_MARGIN_MINUTES: i64 = 5;

/// Official pinned GitHub SSH host keys (`docs.github.com/.../githubs-ssh-key-fingerprints`).
///
/// Embedded so SSH deploy-key pushes fail closed against MITM without relying on ambient
/// `~/.ssh/known_hosts`.
pub const GITHUB_PINNED_KNOWN_HOSTS: &str = "\
github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl
github.com ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBEmKSENjQEezOmxkZMy7opKgwFB9nkt5YRrYMjNuG5N87uRgg6CLrbo5wAdT/y6v0mKV0U2w0WZ2YB/++Tpockg=
github.com ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABgQCj7ndNxQowgcQnjshcLrqPEiiphnt+VTTvDP6mHBL9j1aNUkY4Ue1gvwnGLVlOhGeYrnZaMgRK6+PKCUXaDbC7qtbW8gIkhL7aGCsOr/C56SJMy/BCZfxd1nWzAOxSDPgVsmerOBYfNqltV9/hWCqBywINIR+5dIg6JTJ72pcEpEjcYgXkE2YEFXV1JHnsKgbLWNlhScqb2UmyRkQyytRLtL+38TGxkxCflmO+5Z8CSSNY7GidjMIZ7Q4zMjA2n1nGrlTDkzwDCsw+wqFPGQA179cnfGWOWRVruj16z6XyvxvjJwbz0wQZ75XK5tKSb7FNyeIEs4TT4jk+S4dhPeAUC5y+bDYirYgM4GC7uEnztnZyaVWQ7B381AK4Qdrwt51ZqExKbQpTUNn+EjqoTwvqNj4kqx5QUCI0ThS/YkOxJCXmPUWZbhjpCg56i+2aB6CmK2JGhn57K5mj0MNdBXA4/WnwH6XoPWJzK5Nyu2zB3nAZp+S5hpQs+p1vN1/wsjk=
";

/// Errors produced while loading Git secrets, signing JWTs, or building credential helpers.
#[derive(Debug, Error)]
pub enum GitAuthError {
    /// Required configuration or `.env` secret is missing for the selected auth method.
    #[error("{0}")]
    NotConfigured(String),

    /// Private key PEM / DER could not be decoded or failed RSA validation.
    #[error("invalid GitHub App private key: {0}")]
    InvalidPrivateKey(String),

    /// RS256 signing operation failed.
    #[error("failed to sign GitHub App JWT: {0}")]
    JwtSigningFailed(String),

    /// SSH key or `known_hosts` file violated path or permission security requirements.
    #[error("invalid SSH credential configuration: {0}")]
    InvalidSshConfig(String),

    /// Invalid username/password characters (e.g. newlines/NULs) for Git credential helper.
    #[error("invalid HTTPS credential value: {0}")]
    InvalidHttpsCredential(String),

    /// Underlying filesystem I/O error.
    #[error("Git authentication I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Non-secret presence indicators for `.env` Git credentials, safe to expose in CP Settings UI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSecretPresence {
    pub github_app_private_key_configured: bool,
    pub token_configured: bool,
    pub ssh_private_key_configured: bool,
}

impl GitSecretPresence {
    /// Returns `true` when the secret(s) required by `method` are present in `.env`.
    #[must_use]
    pub const fn is_ready_for(self, method: GitAuthMethod) -> bool {
        match method {
            GitAuthMethod::None => false,
            GitAuthMethod::GithubApp => self.github_app_private_key_configured,
            GitAuthMethod::Pat => self.token_configured,
            GitAuthMethod::SshDeployKey => self.ssh_private_key_configured,
        }
    }
}

/// Lazily loaded Git authentication secrets read strictly from environment variables (`.env`).
///
/// Intentionally does **not** implement `Serialize` or `Deserialize`, and redacts every field
/// in `Debug`, so secrets can never be written to `config/stoke.yaml`, SQL, or queue payloads.
#[derive(Clone, Default)]
pub struct GitAuthSecrets {
    github_app_private_key: Option<String>,
    github_app_private_key_path: Option<PathBuf>,
    token: Option<String>,
    ssh_private_key: Option<String>,
    ssh_private_key_path: Option<PathBuf>,
}

impl fmt::Debug for GitAuthSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitAuthSecrets")
            .field(
                "github_app_private_key",
                &self.github_app_private_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "github_app_private_key_path",
                &self.github_app_private_key_path.is_some(),
            )
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field(
                "ssh_private_key",
                &self.ssh_private_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("ssh_private_key_path", &self.ssh_private_key_path.is_some())
            .finish()
    }
}

impl GitAuthSecrets {
    /// Reads Git secrets from the live process environment (`std::env::var`).
    #[must_use]
    pub fn from_process_env() -> Self {
        Self::from_env_lookup(|key| std::env::var(key).ok())
    }

    /// Reads Git secrets using a custom environment lookup function (used with workspace `.env`
    /// fallback and unit tests).
    #[must_use]
    pub fn from_env_lookup<F>(env: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let non_empty = |key: &str| {
            env(key)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        Self {
            github_app_private_key: non_empty(ENV_GITHUB_APP_PRIVATE_KEY),
            github_app_private_key_path: non_empty(ENV_GITHUB_APP_PRIVATE_KEY_PATH)
                .map(PathBuf::from),
            token: non_empty(ENV_GIT_TOKEN),
            ssh_private_key: non_empty(ENV_SSH_PRIVATE_KEY),
            ssh_private_key_path: non_empty(ENV_SSH_PRIVATE_KEY_PATH).map(PathBuf::from),
        }
    }

    /// Constructs secrets explicitly with an inline GitHub App PEM (primarily for tests).
    #[must_use]
    pub fn with_github_app_pem(mut self, pem: impl Into<String>) -> Self {
        self.github_app_private_key = Some(pem.into());
        self
    }

    /// Constructs secrets explicitly with an HTTPS token (primarily for tests).
    #[must_use]
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Constructs secrets explicitly with an inline SSH private key (primarily for tests).
    #[must_use]
    pub fn with_ssh_private_key(mut self, key: impl Into<String>) -> Self {
        self.ssh_private_key = Some(key.into());
        self
    }

    /// Constructs secrets explicitly with an SSH private key path (primarily for tests).
    #[must_use]
    pub fn with_ssh_private_key_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.ssh_private_key_path = Some(path.into());
        self
    }

    /// Returns safe boolean presence flags for Settings UI status badges.
    #[must_use]
    pub fn presence(&self) -> GitSecretPresence {
        GitSecretPresence {
            github_app_private_key_configured: self.github_app_private_key.is_some()
                || self
                    .github_app_private_key_path
                    .as_ref()
                    .is_some_and(|p| p.is_file()),
            token_configured: self.token.is_some(),
            ssh_private_key_configured: self.ssh_private_key.is_some()
                || self
                    .ssh_private_key_path
                    .as_ref()
                    .is_some_and(|p| p.is_file()),
        }
    }

    /// Resolves the GitHub App RSA private key PEM from inline env var or key file path.
    pub fn resolve_github_app_pem(&self) -> Result<String, GitAuthError> {
        if let Some(ref inline) = self.github_app_private_key {
            return Ok(normalize_inline_pem(inline));
        }
        if let Some(ref path) = self.github_app_private_key_path {
            let raw = read_capped_secret_file(path, MAX_KEY_FILE_BYTES)?;
            return Ok(normalize_inline_pem(&raw));
        }
        Err(GitAuthError::NotConfigured(format!(
            "GitHub App private key is not configured; set {ENV_GITHUB_APP_PRIVATE_KEY} or {ENV_GITHUB_APP_PRIVATE_KEY_PATH} in .env"
        )))
    }

    /// Resolves the HTTPS PAT / token from `STOKE_GIT_TOKEN`.
    pub fn resolve_token(&self) -> Result<&str, GitAuthError> {
        self.token.as_deref().ok_or_else(|| {
            GitAuthError::NotConfigured(format!(
                "Git HTTPS token is not configured; set {ENV_GIT_TOKEN} in .env"
            ))
        })
    }

    /// Returns an inline SSH private key (if set) or an SSH private key file path (if set).
    pub(crate) fn ssh_key_source(&self) -> Result<SshKeySource<'_>, GitAuthError> {
        if let Some(ref inline) = self.ssh_private_key {
            return Ok(SshKeySource::Inline(normalize_inline_pem(inline)));
        }
        if let Some(ref path) = self.ssh_private_key_path {
            return Ok(SshKeySource::Path(path.as_path()));
        }
        Err(GitAuthError::NotConfigured(format!(
            "SSH deploy key is not configured; set {ENV_SSH_PRIVATE_KEY} or {ENV_SSH_PRIVATE_KEY_PATH} in .env"
        )))
    }

    /// Collects all raw in-memory secret strings for defense-in-depth output redaction.
    #[must_use]
    pub fn active_redaction_values(&self) -> Vec<&str> {
        let mut out = Vec::new();
        if let Some(ref t) = self.token {
            out.push(t.as_str());
        }
        if let Some(ref k) = self.github_app_private_key {
            out.push(k.as_str());
        }
        if let Some(ref k) = self.ssh_private_key {
            out.push(k.as_str());
        }
        out
    }
}

pub(crate) enum SshKeySource<'a> {
    Inline(String),
    Path(&'a Path),
}

// =============================================================================
// Pure-Rust GitHub App RS256 JWT Signer (`aws-lc-rs`)
// =============================================================================

/// Signs a short-lived GitHub App RS256 JWT (`iat = now - 60`, `exp = now + 540`, `iss = app_id`)
/// using pure-Rust `aws-lc-rs`, supporting both PKCS#8 (`BEGIN PRIVATE KEY`) and PKCS#1
/// (`BEGIN RSA PRIVATE KEY`) PEM encodings.
pub fn sign_github_app_jwt(
    app_id: &str,
    pem: &str,
    now_unix: i64,
) -> Result<String, GitAuthError> {
    let clean_app_id = app_id.trim();
    if clean_app_id.is_empty()
        || clean_app_id.len() > 20
        || !clean_app_id.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(GitAuthError::NotConfigured(
            "git.auth.github_app_id must be a numeric GitHub App ID".to_owned(),
        ));
    }

    let key_pair = parse_rsa_private_key_pem(pem)?;

    let header_b64 = BASE64_URL.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let iat = now_unix.saturating_sub(60);
    let exp = now_unix.saturating_add(540);
    let claims_json = format!(r#"{{"iat":{iat},"exp":{exp},"iss":"{clean_app_id}"}}"#);
    let claims_b64 = BASE64_URL.encode(claims_json.as_bytes());
    let signing_input = format!("{header_b64}.{claims_b64}");

    let rng = aws_rand::SystemRandom::new();
    let mut sig = vec![0u8; key_pair.public_modulus_len()];
    key_pair
        .sign(
            &signature::RSA_PKCS1_SHA256,
            &rng,
            signing_input.as_bytes(),
            &mut sig,
        )
        .map_err(|_| GitAuthError::JwtSigningFailed("RSA PKCS#1 SHA-256 signing failed".to_owned()))?;

    let sig_b64 = BASE64_URL.encode(&sig);
    Ok(format!("{signing_input}.{sig_b64}"))
}

fn parse_rsa_private_key_pem(raw: &str) -> Result<RsaKeyPair, GitAuthError> {
    let normalized = normalize_inline_pem(raw);
    let (label, mut der) = decode_pem_block(&normalized)?;

    let result = match label {
        "RSA PRIVATE KEY" => RsaKeyPair::from_der(&der)
            .map_err(|err| GitAuthError::InvalidPrivateKey(format!("PKCS#1 RSA key rejected: {err}"))),
        "PRIVATE KEY" => RsaKeyPair::from_pkcs8(&der)
            .map_err(|err| GitAuthError::InvalidPrivateKey(format!("PKCS#8 RSA key rejected: {err}"))),
        other => Err(GitAuthError::InvalidPrivateKey(format!(
            "unsupported PEM label '{other}' (expected 'RSA PRIVATE KEY' or 'PRIVATE KEY')"
        ))),
    };

    // Wipe DER private key bytes immediately after parsing into `RsaKeyPair`.
    der.fill(0);
    result
}

fn normalize_inline_pem(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("-----BEGIN ") {
        if !trimmed.contains('\n') && trimmed.contains("\\n") {
            return trimmed.replace("\\r\\n", "\n").replace("\\n", "\n");
        }
        return trimmed.replace("\r\n", "\n").replace('\r', "\n");
    }

    // Support base64-encoded PEM values stored in single-line `.env` variables.
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if let Ok(decoded) = BASE64_STD.decode(&compact)
        && let Ok(text) = String::from_utf8(decoded)
        && text.contains("-----BEGIN ")
    {
        return text.replace("\r\n", "\n").replace('\r', "\n");
    }

    trimmed.replace("\\r\\n", "\n").replace("\\n", "\n")
}

fn decode_pem_block(pem: &str) -> Result<(&str, Vec<u8>), GitAuthError> {
    let mut begin_label: Option<&str> = None;
    let mut b64_body = String::new();
    let mut found_end = false;

    for line in pem.lines() {
        let trimmed = line.trim();
        if begin_label.is_none() {
            if let Some(rest) = trimmed.strip_prefix("-----BEGIN ")
                && let Some(label) = rest.strip_suffix("-----")
            {
                begin_label = Some(label.trim());
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("-----END ")
            && let Some(label) = rest.strip_suffix("-----")
            && Some(label.trim()) == begin_label
        {
            found_end = true;
            break;
        }
        if !trimmed.is_empty() {
            b64_body.push_str(trimmed);
        }
    }

    let label = begin_label.ok_or_else(|| {
        GitAuthError::InvalidPrivateKey("missing '-----BEGIN ... PRIVATE KEY-----' header".to_owned())
    })?;
    if !found_end {
        return Err(GitAuthError::InvalidPrivateKey(
            "missing matching '-----END ...-----' footer".to_owned(),
        ));
    }

    let der = BASE64_STD
        .decode(b64_body.as_bytes())
        .map_err(|err| GitAuthError::InvalidPrivateKey(format!("invalid PEM base64 body: {err}")))?;
    if der.is_empty() {
        return Err(GitAuthError::InvalidPrivateKey(
            "PEM body decoded to zero bytes".to_owned(),
        ));
    }

    Ok((label, der))
}

// =============================================================================
// Cached GitHub App Installation Access Token (`ghs_`, 55-minute reuse window)
// =============================================================================

#[derive(Clone)]
struct CachedInstallationToken {
    token: String,
    expires_at: DateTime<Utc>,
}

/// Thread-safe in-memory cache of short-lived GitHub App Installation Access Tokens (`ghs_`),
/// refreshing automatically at least 5 minutes prior to GitHub's 1-hour expiry.
#[derive(Clone, Default)]
pub struct InstallationTokenCache {
    inner: Arc<Mutex<HashMap<String, CachedInstallationToken>>>,
}

impl fmt::Debug for InstallationTokenCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstallationTokenCache").finish_non_exhaustive()
    }
}

impl InstallationTokenCache {
    /// Creates an empty installation token cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn cache_key(api_base_url: &str, app_id: &str, installation_id: &str) -> String {
        format!("{api_base_url}|{app_id}|{installation_id}")
    }

    /// Returns a cached token if still valid with at least 5 minutes remaining before expiry.
    pub async fn get_valid(
        &self,
        api_base_url: &str,
        app_id: &str,
        installation_id: &str,
        now: DateTime<Utc>,
    ) -> Option<String> {
        let key = Self::cache_key(api_base_url, app_id, installation_id);
        let guard = self.inner.lock().await;
        let entry = guard.get(&key)?;
        if entry.expires_at - now >= ChronoDuration::minutes(IAT_REFRESH_MARGIN_MINUTES) {
            Some(entry.token.clone())
        } else {
            None
        }
    }

    /// Stores a newly minted installation token with its GitHub-supplied expiry timestamp.
    pub async fn insert(
        &self,
        api_base_url: &str,
        app_id: &str,
        installation_id: &str,
        token: String,
        expires_at: DateTime<Utc>,
    ) {
        let key = Self::cache_key(api_base_url, app_id, installation_id);
        let mut guard = self.inner.lock().await;
        guard.insert(key, CachedInstallationToken { token, expires_at });
    }

    /// Evicts any cached token for the given installation (e.g. after an unexpected HTTP 401).
    pub async fn invalidate(&self, api_base_url: &str, app_id: &str, installation_id: &str) {
        let key = Self::cache_key(api_base_url, app_id, installation_id);
        let mut guard = self.inner.lock().await;
        guard.remove(&key);
    }

    /// Evicts all cached installation tokens (e.g. after updating Git auth configuration).
    pub async fn clear(&self) {
        let mut guard = self.inner.lock().await;
        guard.clear();
    }
}

// =============================================================================
// Scoped Ephemeral HTTPS Credential Helper (`stoke __git-cred`)
// =============================================================================

/// Ephemeral `0600` credential file inside a `0700` temp directory wired into Git via
/// `-c credential.helper=!<exe> __git-cred ...`.
///
/// Guarantees secrets never appear in `.git/config`, process `argv` (`/proc/<pid>/cmdline`),
/// or process `environ`, works transparently with Git LFS, and zeroes + unlinks the temporary
/// token file immediately on `Drop`.
pub struct EphemeralHttpsCredential {
    _temp_dir: TempDir,
    token_file: PathBuf,
    expected_host: String,
    expected_path: String,
    helper_exe: PathBuf,
    #[cfg(test)]
    allow_insecure_test_http: bool,
}

impl fmt::Debug for EphemeralHttpsCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EphemeralHttpsCredential")
            .field("expected_host", &self.expected_host)
            .field("expected_path", &self.expected_path)
            .finish_non_exhaustive()
    }
}

impl EphemeralHttpsCredential {
    /// Creates a new scoped ephemeral credential helper targeting `expected_host` and
    /// `expected_path`, writing `username`/`password` to a `0600` file inside a `0700` temp dir.
    pub fn create(
        username: &str,
        password: &str,
        expected_host: &str,
        expected_path: &str,
        helper_exe: Option<PathBuf>,
    ) -> Result<Self, GitAuthError> {
        validate_cred_value("username", username)?;
        validate_cred_value("password", password)?;
        let clean_host = normalize_git_http_host(expected_host, true);
        let clean_path = normalize_git_http_path(expected_path);
        if clean_host.is_empty() || clean_host.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(GitAuthError::InvalidHttpsCredential(
                "expected_host must be non-empty without whitespace or control characters"
                    .to_owned(),
            ));
        }
        if clean_path.is_empty() || clean_path.chars().any(char::is_control) {
            return Err(GitAuthError::InvalidHttpsCredential(
                "expected_path must be non-empty without control characters".to_owned(),
            ));
        }

        let exe = match helper_exe {
            Some(path) => path,
            None => std::env::current_exe().map_err(GitAuthError::Io)?,
        };

        let temp_dir = create_private_temp_dir("stoke-git-cred-")?;
        let token_file = temp_dir.path().join("cred");
        let payload = format!("username={username}\npassword={password}\n");
        write_private_file(&token_file, payload.as_bytes())?;

        Ok(Self {
            _temp_dir: temp_dir,
            token_file,
            expected_host: clean_host,
            expected_path: clean_path,
            helper_exe: exe,
            #[cfg(test)]
            allow_insecure_test_http: false,
        })
    }

    /// Returns the `-c credential.helper=<value>` string for Git CLI invocation.
    ///
    /// Uses `!` prefix + strict POSIX single-quoting so spaces or shell metacharacters in the
    /// binary or temp path can never cause command injection.
    #[must_use]
    pub fn git_credential_helper_value(&self) -> String {
        #[allow(unused_mut)]
        let mut cmd = format!(
            "!{} __git-cred --token-file {} --expected-host {} --expected-path {}",
            posix_shell_quote(&self.helper_exe.to_string_lossy()),
            posix_shell_quote(&self.token_file.to_string_lossy()),
            posix_shell_quote(&self.expected_host),
            posix_shell_quote(&self.expected_path),
        );
        #[cfg(test)]
        if self.allow_insecure_test_http {
            cmd.push_str(" --allow-insecure-test-http");
        }
        cmd
    }

    /// Returns the path of the ephemeral `0600` token file (primarily for tests).
    #[must_use]
    pub fn token_file(&self) -> &Path {
        &self.token_file
    }
}

impl Drop for EphemeralHttpsCredential {
    fn drop(&mut self) {
        wipe_and_remove_file(&self.token_file);
    }
}

/// Executes the `stoke __git-cred` Git credential helper protocol (`gitcredentials(7)`).
///
/// Expects CLI arguments:
/// `--token-file <path> --expected-host <host> --expected-path <path> <get|store|erase>`
///
/// Fails closed (returns `Err` and writes zero bytes to `stdout`) if:
/// - `protocol` is not `https` (strict in production builds),
/// - `host` does not match `--expected-host` (case-insensitively), or
/// - normalized `path` does not match `--expected-path`.
pub fn run_credential_helper_cli<R: BufRead, W: Write>(
    args: &[String],
    mut stdin: R,
    stdout: &mut W,
) -> Result<(), String> {
    let mut token_file: Option<PathBuf> = None;
    let mut expected_host: Option<String> = None;
    let mut expected_path: Option<String> = None;
    let mut operation: Option<String> = None;
    #[cfg(test)]
    let mut allow_insecure_test_http = false;

    let mut idx = 0usize;
    while idx < args.len() {
        match args[idx].as_str() {
            "--token-file" => {
                let val = args
                    .get(idx + 1)
                    .ok_or_else(|| "missing value for --token-file".to_owned())?;
                token_file = Some(PathBuf::from(val));
                idx += 2;
            }
            "--expected-host" => {
                let val = args
                    .get(idx + 1)
                    .ok_or_else(|| "missing value for --expected-host".to_owned())?;
                expected_host = Some(val.trim().to_ascii_lowercase());
                idx += 2;
            }
            "--expected-path" => {
                let val = args
                    .get(idx + 1)
                    .ok_or_else(|| "missing value for --expected-path".to_owned())?;
                expected_path = Some(normalize_git_http_path(val));
                idx += 2;
            }
            #[cfg(test)]
            "--allow-insecure-test-http" => {
                allow_insecure_test_http = true;
                idx += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("unexpected option '{other}'"));
            }
            op => {
                operation = Some(op.to_owned());
                idx += 1;
            }
        }
    }

    match operation.as_deref() {
        Some("store" | "erase") => return Ok(()),
        Some("get") => {}
        Some(other) => return Err(format!("unsupported credential helper operation '{other}'")),
        None => return Err("missing credential helper operation (expected 'get')".to_owned()),
    }

    let token_file = token_file.ok_or_else(|| "missing --token-file".to_owned())?;
    let expected_host = expected_host
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "missing --expected-host".to_owned())?;
    let expected_path = expected_path
        .filter(|p| !p.is_empty())
        .ok_or_else(|| "missing --expected-path".to_owned())?;

    // Parse git-credential key=value request from stdin (bounded to 64 KiB).
    let mut raw_stdin = String::new();
    let mut limited = (&mut stdin).take((MAX_CRED_STDIN_BYTES + 1) as u64);
    limited
        .read_to_string(&mut raw_stdin)
        .map_err(|err| format!("failed to read credential request from stdin: {err}"))?;
    if raw_stdin.len() > MAX_CRED_STDIN_BYTES {
        return Err("credential request exceeded maximum size".to_owned());
    }

    let mut req_protocol: Option<String> = None;
    let mut req_host: Option<String> = None;
    let mut req_path: Option<String> = None;

    for line in raw_stdin.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            match k {
                "protocol" => req_protocol = Some(v.trim().to_ascii_lowercase()),
                "host" => req_host = Some(v.trim().to_ascii_lowercase()),
                "path" => req_path = Some(normalize_git_http_path(v)),
                _ => {}
            }
        }
    }

    let is_https = req_protocol.as_deref() == Some("https");
    let protocol_ok = match req_protocol.as_deref() {
        Some("https") => true,
        #[cfg(test)]
        Some("http") if allow_insecure_test_http => true,
        _ => false,
    };
    if !protocol_ok {
        return Err("refusing credentials for non-https protocol".to_owned());
    }

    let normalized_expected_host = normalize_git_http_host(&expected_host, is_https);
    let normalized_req_host = req_host
        .as_deref()
        .map(|h| normalize_git_http_host(h, is_https));
    if normalized_req_host.as_deref() != Some(normalized_expected_host.as_str()) {
        return Err("refusing credentials for unexpected host".to_owned());
    }

    if !req_path
        .as_deref()
        .is_some_and(|p| git_http_path_matches(&expected_path, p))
    {
        return Err("refusing credentials for unexpected repository path".to_owned());
    }

    let content = read_capped_private_token_file(&token_file, MAX_CRED_FILE_BYTES)?;
    let mut username: Option<&str> = None;
    let mut password: Option<&str> = None;
    for line in content.lines() {
        if let Some(u) = line.strip_prefix("username=") {
            username = Some(u);
        } else if let Some(p) = line.strip_prefix("password=") {
            password = Some(p);
        }
    }

    let username = username.ok_or_else(|| "token file missing username".to_owned())?;
    let password = password.ok_or_else(|| "token file missing password".to_owned())?;
    validate_cred_value("username", username).map_err(|e| e.to_string())?;
    validate_cred_value("password", password).map_err(|e| e.to_string())?;

    writeln!(stdout, "username={username}")
        .and_then(|()| writeln!(stdout, "password={password}"))
        .and_then(|()| stdout.flush())
        .map_err(|err| format!("failed to write credential output: {err}"))?;

    Ok(())
}

/// Normalizes a Git HTTP repository path for strict host/path pinning (strips leading/trailing `/`
/// and optional `.git` suffix so `owner/repo` and `owner/repo.git` compare identically).
#[must_use]
pub fn normalize_git_http_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('/');
    trimmed.strip_suffix(".git").unwrap_or(trimmed).to_owned()
}

/// Normalizes an HTTP(S) host for credential pinning (lowercasing and stripping default `:443`
/// when `is_https == true` so `github.com:443` matches `github.com`).
#[must_use]
pub fn normalize_git_http_host(raw: &str, is_https: bool) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if is_https {
        lower.strip_suffix(":443").unwrap_or(&lower).to_owned()
    } else {
        lower
    }
}

/// Checks whether a normalized Git HTTP credential request path belongs strictly to `expected`
/// (exact repository match or a Git LFS endpoint under `{expected}(.git)?/info/lfs`).
fn git_http_path_matches(expected: &str, requested: &str) -> bool {
    if requested == expected {
        return true;
    }
    if requested.contains("..") {
        return false;
    }
    let lfs_suffixes = [
        format!("{expected}/info/lfs"),
        format!("{expected}.git/info/lfs"),
    ];
    lfs_suffixes
        .iter()
        .any(|prefix| requested == prefix || requested.starts_with(&format!("{prefix}/")))
}

/// Opens the ephemeral credential token file without following symlinks (`O_NOFOLLOW` on Unix),
/// validates on the open file descriptor that it is a regular private (`0600`) file, and reads
/// up to `max_bytes`.
fn read_capped_private_token_file(path: &Path, max_bytes: usize) -> Result<String, String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(not(unix))]
    {
        let meta = fs::symlink_metadata(path)
            .map_err(|err| format!("failed to stat token file: {err}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("refusing non-regular or symlinked token file".to_owned());
        }
    }

    let file = opts.open(path).map_err(|err| {
        #[cfg(unix)]
        if err.raw_os_error() == Some(libc::ELOOP) {
            return "refusing non-regular or symlinked token file".to_owned();
        }
        format!("failed to open token file: {err}")
    })?;
    let meta = file
        .metadata()
        .map_err(|err| format!("failed to stat token file: {err}"))?;
    if !meta.is_file() {
        return Err("refusing non-regular or symlinked token file".to_owned());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "refusing token file with overly broad permissions ({mode:04o})"
            ));
        }
    }

    let mut buf = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|err| format!("failed to read token file: {err}"))?;
    if buf.len() > max_bytes {
        return Err(format!(
            "token file exceeds maximum allowed size ({max_bytes} bytes)"
        ));
    }
    String::from_utf8(buf).map_err(|_| "token file is not valid UTF-8".to_owned())
}

// =============================================================================
// Hardened SSH Deploy Key Command Builder (`GIT_SSH_COMMAND`)
// =============================================================================

/// Ephemeral SSH runtime material (`0700` temp dir with `0600` key/known_hosts files)
/// building a hardened non-interactive `GIT_SSH_COMMAND` with pinned host key verification.
pub struct EphemeralSshConfig {
    _temp_dir: TempDir,
    key_path: PathBuf,
    owns_key_file: bool,
    known_hosts_path: PathBuf,
}

impl fmt::Debug for EphemeralSshConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EphemeralSshConfig")
            .field("owns_key_file", &self.owns_key_file)
            .finish_non_exhaustive()
    }
}

impl EphemeralSshConfig {
    /// Prepares hardened SSH key and `known_hosts` paths from `auth_config` and `secrets`.
    ///
    /// Defaults `UserKnownHostsFile` to Stoke's embedded [`GITHUB_PINNED_KNOWN_HOSTS`] unless
    /// `auth_config.ssh_known_hosts_path` is explicitly provided.
    pub fn prepare(
        auth_config: &GitAuthConfig,
        secrets: &GitAuthSecrets,
    ) -> Result<Self, GitAuthError> {
        let temp_dir = create_private_temp_dir("stoke-git-ssh-")?;

        let (key_path, owns_key_file) = match secrets.ssh_key_source()? {
            SshKeySource::Inline(mut pem) => {
                if !pem.ends_with('\n') {
                    pem.push('\n');
                }
                let path = temp_dir.path().join("id_deploy");
                write_private_file(&path, pem.as_bytes())?;
                (path, true)
            }
            SshKeySource::Path(path) => {
                let path_str = path.to_string_lossy();
                if path_str.is_empty()
                    || path_str.starts_with('-')
                    || path_str.chars().any(|c| c.is_control() || c == '"')
                {
                    return Err(GitAuthError::InvalidSshConfig(
                        "SSH private key path must not start with '-' or contain quotes or control characters"
                            .to_owned(),
                    ));
                }
                let meta = fs::metadata(path).map_err(|err| {
                    GitAuthError::InvalidSshConfig(format!(
                        "SSH private key path '{}' cannot be read: {err}",
                        path.display()
                    ))
                })?;
                if !meta.is_file() {
                    return Err(GitAuthError::InvalidSshConfig(format!(
                        "SSH private key path '{}' is not a regular file",
                        path.display()
                    )));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mode = meta.permissions().mode() & 0o777;
                    if mode & 0o077 != 0 {
                        return Err(GitAuthError::InvalidSshConfig(format!(
                            "SSH private key '{}' has overly broad permissions ({mode:04o}); restrict to 0600 (chmod 600)",
                            path.display()
                        )));
                    }
                }
                (path.to_path_buf(), false)
            }
        };

        let known_hosts_path = if let Some(ref custom) = auth_config.ssh_known_hosts_path {
            let trimmed = custom.trim();
            if trimmed.is_empty()
                || trimmed.chars().any(|c| c.is_control() || c == '"')
                || trimmed.eq_ignore_ascii_case("none")
                || trimmed == "/dev/null"
            {
                return Err(GitAuthError::InvalidSshConfig(
                    "git.auth.ssh_known_hosts_path must be a valid file path without quotes or control characters and must not be 'none' or '/dev/null'"
                        .to_owned(),
                ));
            }
            let p = PathBuf::from(trimmed);
            if !p.is_file() {
                return Err(GitAuthError::InvalidSshConfig(format!(
                    "configured git.auth.ssh_known_hosts_path '{}' does not exist or is not a file",
                    p.display()
                )));
            }
            p
        } else {
            let pinned = temp_dir.path().join("known_hosts");
            write_private_file(&pinned, GITHUB_PINNED_KNOWN_HOSTS.as_bytes())?;
            pinned
        };

        // Ensure even ephemeral temp paths never contain quotes or control characters.
        let key_str = key_path.to_string_lossy();
        let known_str = known_hosts_path.to_string_lossy();
        if key_str.chars().any(|c| c.is_control() || c == '"')
            || known_str.chars().any(|c| c.is_control() || c == '"')
        {
            return Err(GitAuthError::InvalidSshConfig(
                "resolved SSH key or known_hosts path contains forbidden quote or control characters"
                    .to_owned(),
            ));
        }

        Ok(Self {
            _temp_dir: temp_dir,
            key_path,
            owns_key_file,
            known_hosts_path,
        })
    }

    /// Builds the hardened `GIT_SSH_COMMAND` string (`ssh_config(5)`).
    ///
    /// Isolates OpenSSH from ambient `~/.ssh/config` (`-F /dev/null`) and
    /// `/etc/ssh/ssh_known_hosts` (`GlobalKnownHostsFile=/dev/null`), escapes `%` tokens in
    /// `UserKnownHostsFile`, and quotes spaces so OpenSSH always reads only the pinned file.
    #[must_use]
    pub fn git_ssh_command(&self) -> String {
        let escaped_known_hosts = self
            .known_hosts_path
            .to_string_lossy()
            .replace('%', "%%");
        let user_known_hosts_opt = format!("UserKnownHostsFile=\"{escaped_known_hosts}\"");
        format!(
            "ssh -F /dev/null -i {} -o IdentitiesOnly=yes -o IdentityAgent=none -o StrictHostKeyChecking=yes -o GlobalKnownHostsFile=/dev/null -o {} -o BatchMode=yes -o ForwardAgent=no -o ControlMaster=no -o ConnectTimeout=15",
            posix_shell_quote(&self.key_path.to_string_lossy()),
            posix_shell_quote(&user_known_hosts_opt),
        )
    }

    /// Returns the resolved `known_hosts` path (primarily for tests).
    #[must_use]
    pub fn known_hosts_path(&self) -> &Path {
        &self.known_hosts_path
    }
}

impl Drop for EphemeralSshConfig {
    fn drop(&mut self) {
        if self.owns_key_file {
            wipe_and_remove_file(&self.key_path);
        }
    }
}

// =============================================================================
// Defense-in-Depth Output Redaction
// =============================================================================

/// Redacts active secrets (raw, URL-encoded, Base64), GitHub token prefixes (`gh[psour]_`,
/// `github_pat_`), URL userinfo (`https://user:pass@...`), `Authorization:` headers, and PEM
/// private key blocks from captured `git` or HTTP output.
#[must_use]
pub fn redact_git_output(raw: &str, active_secrets: &[&str]) -> String {
    static GH_TOKEN_RE: OnceLock<Regex> = OnceLock::new();
    static URL_USERINFO_RE: OnceLock<Regex> = OnceLock::new();
    static AUTH_HEADER_RE: OnceLock<Regex> = OnceLock::new();
    static PEM_BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static UNTERMINATED_PEM_RE: OnceLock<Regex> = OnceLock::new();

    let mut out = raw.to_owned();

    // 1. Scrub complete and truncated PEM blocks first before line-level substitutions.
    let pem_re = PEM_BLOCK_RE.get_or_init(|| {
        Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
            .expect("valid PEM regex")
    });
    if pem_re.is_match(&out) {
        out = pem_re
            .replace_all(&out, "[REDACTED_PRIVATE_KEY]")
            .into_owned();
    }
    let unterminated_pem_re = UNTERMINATED_PEM_RE.get_or_init(|| {
        Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*")
            .expect("valid unterminated PEM regex")
    });
    if unterminated_pem_re.is_match(&out) {
        out = unterminated_pem_re
            .replace_all(&out, "[REDACTED_PRIVATE_KEY]")
            .into_owned();
    }

    // 2. Scrub active secrets (raw, percent-encoded upper/lower, and Base64 variants).
    for &secret in active_secrets {
        let trimmed = secret.trim();
        if trimmed.len() < 4 {
            continue;
        }
        if out.contains(trimmed) {
            out = out.replace(trimmed, "[REDACTED]");
        }
        let pct_encoded: String =
            url::form_urlencoded::byte_serialize(trimmed.as_bytes()).collect();
        if pct_encoded.len() >= 4 && pct_encoded != trimmed {
            if out.contains(&pct_encoded) {
                out = out.replace(&pct_encoded, "[REDACTED]");
            }
            let pct_lower = pct_encoded.to_ascii_lowercase();
            if pct_lower != pct_encoded && pct_lower != trimmed && out.contains(&pct_lower) {
                out = out.replace(&pct_lower, "[REDACTED]");
            }
        }
        if pct_encoded.contains('+') {
            let pct_rfc3986 = pct_encoded.replace('+', "%20");
            if pct_rfc3986 != trimmed {
                if out.contains(&pct_rfc3986) {
                    out = out.replace(&pct_rfc3986, "[REDACTED]");
                }
                let pct_rfc3986_lower = pct_rfc3986.to_ascii_lowercase();
                if pct_rfc3986_lower != pct_rfc3986
                    && pct_rfc3986_lower != trimmed
                    && out.contains(&pct_rfc3986_lower)
                {
                    out = out.replace(&pct_rfc3986_lower, "[REDACTED]");
                }
            }
        }
        let b64_secret = BASE64_STD.encode(trimmed.as_bytes());
        if b64_secret.len() >= 8 && out.contains(&b64_secret) {
            out = out.replace(&b64_secret, "[REDACTED]");
        }
        let b64_x_access = BASE64_STD.encode(format!("x-access-token:{trimmed}").as_bytes());
        if out.contains(&b64_x_access) {
            out = out.replace(&b64_x_access, "[REDACTED]");
        }
    }

    // 3. Scrub GitHub token patterns regardless of whether they were in `active_secrets`.
    let token_re = GH_TOKEN_RE.get_or_init(|| {
        Regex::new(r"\b(?:gh[psour]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,})\b")
            .expect("valid GitHub token regex")
    });
    out = token_re.replace_all(&out, "[REDACTED_TOKEN]").into_owned();

    // 4. Scrub HTTP/HTTPS/SSH URL embedded userinfo (case-insensitive scheme, greedy across `@`
    //    within the authority segment so passwords containing `@` are never partially leaked).
    let url_re = URL_USERINFO_RE.get_or_init(|| {
        Regex::new(r"(?i)((?:https?|ssh)://)[^/\s]+@").expect("valid URL userinfo regex")
    });
    out = url_re.replace_all(&out, "${1}[REDACTED]@").into_owned();

    // 5. Scrub `Authorization:` and `Proxy-Authorization:` headers.
    let auth_re = AUTH_HEADER_RE.get_or_init(|| {
        Regex::new(r"(?i)((?:proxy-)?authorization:\s*(?:bearer|basic|token)\s+)[^\s\r\n]+")
            .expect("valid authorization header regex")
    });
    out = auth_re.replace_all(&out, "${1}[REDACTED]").into_owned();

    out
}

/// Redacts and caps error strings safely before persisting to SQL or displaying in the CP.
#[must_use]
pub fn sanitize_git_error_message(
    raw: &str,
    active_secrets: &[&str],
    max_chars: usize,
) -> String {
    let redacted = redact_git_output(raw, active_secrets);
    let cleaned: String = redacted
        .chars()
        .filter(|&c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

// =============================================================================
// Internal Helpers
// =============================================================================

fn validate_cred_value(field: &str, value: &str) -> Result<(), GitAuthError> {
    if value.is_empty() {
        return Err(GitAuthError::InvalidHttpsCredential(format!(
            "{field} must not be empty"
        )));
    }
    if value.contains('\n') || value.contains('\r') || value.contains('\0') {
        return Err(GitAuthError::InvalidHttpsCredential(format!(
            "{field} must not contain newlines or NUL bytes"
        )));
    }
    Ok(())
}

/// Wraps `value` in POSIX single quotes (`'...'`), safely escaping embedded single quotes.
#[must_use]
pub(crate) fn posix_shell_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

fn create_private_temp_dir(prefix: &str) -> Result<TempDir, GitAuthError> {
    let dir = tempfile::Builder::new().prefix(prefix).tempdir()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), GitAuthError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn wipe_and_remove_file(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let len = usize::try_from(meta.len()).unwrap_or(0).min(MAX_KEY_FILE_BYTES);
        if len > 0
            && let Ok(mut f) = OpenOptions::new().write(true).open(path)
        {
            let zeroes = vec![0u8; len];
            let _ = f.write_all(&zeroes);
            let _ = f.sync_all();
        }
    }
    let _ = fs::remove_file(path);
}

fn read_capped_secret_file(path: &Path, max_bytes: usize) -> Result<String, GitAuthError> {
    let file = File::open(path)?;
    let mut buf = Vec::new();
    file.take((max_bytes + 1) as u64).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(GitAuthError::InvalidPrivateKey(format!(
            "secret file '{}' exceeds maximum allowed size ({max_bytes} bytes)",
            path.display()
        )));
    }
    String::from_utf8(buf).map_err(|_| {
        GitAuthError::InvalidPrivateKey(format!(
            "secret file '{}' is not valid UTF-8",
            path.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::encoding::AsDer as _;
    use aws_lc_rs::rsa::{KeySize, PrivateDecryptingKey};
    use aws_lc_rs::signature::KeyPair as _;
    use std::io::Cursor;

    /// Generates a fresh 2048-bit RSA test keypair using `aws-lc-rs`, returning
    /// `(pkcs8_pem, pkcs1_pem, public_key_der)` with zero external binaries or static secrets.
    fn generate_test_rsa_pems() -> (String, String, Vec<u8>) {
        let priv_key = PrivateDecryptingKey::generate(KeySize::Rsa2048).expect("generate rsa2048");
        let pkcs8_der = priv_key.as_der().expect("pkcs8 der");
        let pkcs8_b64 = BASE64_STD.encode(pkcs8_der.as_ref());
        let pkcs8_pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{pkcs8_b64}\n-----END PRIVATE KEY-----\n"
        );

        let key_pair = RsaKeyPair::from_pkcs8(pkcs8_der.as_ref()).expect("parse generated pkcs8");
        let pub_der = key_pair.public_key().as_ref().to_vec();

        // Also extract inner PKCS#1 RSAPrivateKey from PKCS#8 PrivateKeyInfo via `openssl` if present,
        // or parse the PKCS#8 OCTET STRING wrapper directly (standard DER offset for RSA PKCS#8).
        let pkcs1_der = extract_pkcs1_from_pkcs8_der(pkcs8_der.as_ref());
        let pkcs1_b64 = BASE64_STD.encode(&pkcs1_der);
        let pkcs1_pem = format!(
            "-----BEGIN RSA PRIVATE KEY-----\n{pkcs1_b64}\n-----END RSA PRIVATE KEY-----\n"
        );

        (pkcs8_pem, pkcs1_pem, pub_der)
    }

    /// Minimal ASN.1 DER unwrapper for PKCS#8 `PrivateKeyInfo` -> inner `OCTET STRING` (`RSAPrivateKey`).
    fn extract_pkcs1_from_pkcs8_der(pkcs8: &[u8]) -> Vec<u8> {
        fn read_tlv(input: &[u8]) -> (u8, &[u8], &[u8]) {
            let tag = input[0];
            let (len, hdr_len) = if input[1] & 0x80 == 0 {
                (input[1] as usize, 2)
            } else {
                let n = (input[1] & 0x7f) as usize;
                let mut len = 0usize;
                for &b in &input[2..2 + n] {
                    len = (len << 8) | (b as usize);
                }
                (len, 2 + n)
            };
            (tag, &input[hdr_len..hdr_len + len], &input[hdr_len + len..])
        }
        let (tag, seq_body, _) = read_tlv(pkcs8);
        assert_eq!(tag, 0x30);
        let (_ver_tag, _ver, rest) = read_tlv(seq_body);
        let (_alg_tag, _alg, rest) = read_tlv(rest);
        let (oct_tag, inner_pkcs1, _) = read_tlv(rest);
        assert_eq!(oct_tag, 0x04);
        inner_pkcs1.to_vec()
    }

    #[test]
    fn signs_and_verifies_github_app_rs256_jwt_for_pkcs8_pkcs1_escaped_and_base64_pems() {
        let (pkcs8_pem, pkcs1_pem, pub_der) = generate_test_rsa_pems();
        let now = 1_760_000_000_i64;

        let escaped_pkcs8 = pkcs8_pem.replace('\n', "\\n");
        let b64_pkcs1 = BASE64_STD.encode(pkcs1_pem.as_bytes());

        for (label, pem) in [
            ("pkcs8", pkcs8_pem.as_str()),
            ("pkcs1", pkcs1_pem.as_str()),
            ("escaped_env_pkcs8", escaped_pkcs8.as_str()),
            ("base64_pkcs1", b64_pkcs1.as_str()),
        ] {
            let jwt = sign_github_app_jwt("123456", pem, now)
                .unwrap_or_else(|e| panic!("JWT signing failed for {label}: {e}"));
            let parts: Vec<&str> = jwt.split('.').collect();
            assert_eq!(parts.len(), 3, "JWT must have 3 dot-separated parts");

            let header: serde_json::Value =
                serde_json::from_slice(&BASE64_URL.decode(parts[0]).unwrap()).unwrap();
            assert_eq!(header["alg"], "RS256");
            assert_eq!(header["typ"], "JWT");

            let claims: serde_json::Value =
                serde_json::from_slice(&BASE64_URL.decode(parts[1]).unwrap()).unwrap();
            assert_eq!(claims["iss"], "123456");
            assert_eq!(claims["iat"], now - 60);
            assert_eq!(claims["exp"], now + 540);

            let sig_bytes = BASE64_URL.decode(parts[2]).unwrap();
            let signed_msg = format!("{}.{}", parts[0], parts[1]);
            let verifier =
                signature::UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA256, &pub_der);
            verifier
                .verify(signed_msg.as_bytes(), &sig_bytes)
                .unwrap_or_else(|e| panic!("RS256 signature verification failed for {label}: {e}"));
        }

        // Rejects non-numeric app_id and garbage PEM.
        assert!(sign_github_app_jwt("not-a-number", &pkcs8_pem, now).is_err());
        assert!(sign_github_app_jwt("123", "not a pem", now).is_err());
    }

    #[tokio::test]
    async fn installation_token_cache_reuses_valid_token_and_refreshes_within_5m_window() {
        let cache = InstallationTokenCache::new();
        let now = Utc::now();
        cache
            .insert(
                "https://api.github.com",
                "100",
                "200",
                "ghs_fresh_token_12345678901234567890".to_owned(),
                now + ChronoDuration::minutes(55),
            )
            .await;

        assert_eq!(
            cache
                .get_valid("https://api.github.com", "100", "200", now)
                .await
                .as_deref(),
            Some("ghs_fresh_token_12345678901234567890")
        );

        // Within 5 minutes of expiry -> treated as expired so caller re-mints.
        assert!(
            cache
                .get_valid(
                    "https://api.github.com",
                    "100",
                    "200",
                    now + ChronoDuration::minutes(51),
                )
                .await
                .is_none()
        );

        cache.invalidate("https://api.github.com", "100", "200").await;
        assert!(
            cache
                .get_valid("https://api.github.com", "100", "200", now)
                .await
                .is_none()
        );
    }

    #[test]
    fn credential_helper_enforces_strict_protocol_host_and_path_pinning_and_wipes_on_drop() {
        let cred = EphemeralHttpsCredential::create(
            "x-access-token",
            "ghs_secretValue12345678901234567890",
            "github.com",
            "acme/editorial.git",
            Some(PathBuf::from("/usr/local/bin/stoke")),
        )
        .expect("create ephemeral cred");

        let token_path = cred.token_file().to_path_buf();
        assert!(token_path.is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let file_mode = fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            let dir_mode = fs::metadata(token_path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
        }

        let base_args = |op: &str| {
            vec![
                "--token-file".to_owned(),
                token_path.to_string_lossy().into_owned(),
                "--expected-host".to_owned(),
                "github.com".to_owned(),
                "--expected-path".to_owned(),
                "acme/editorial.git".to_owned(),
                op.to_owned(),
            ]
        };

        // Matching protocol + host (including explicit `:443`) + path (exact or Git LFS) succeeds.
        for (req_host, req_path) in [
            ("GitHub.com", "acme/editorial.git"),
            ("github.com:443", "acme/editorial"),
            ("github.com", "/acme/editorial.git"),
            ("github.com", "acme/editorial.git/info/lfs"),
            ("github.com", "acme/editorial/info/lfs/objects/batch"),
        ] {
            let input = format!("protocol=https\nhost={req_host}\npath={req_path}\n\n");
            let mut out = Vec::new();
            run_credential_helper_cli(&base_args("get"), Cursor::new(input), &mut out)
                .unwrap_or_else(|e| panic!("matching credential request ({req_host}, {req_path}) must succeed: {e}"));
            let text = String::from_utf8(out).unwrap();
            assert_eq!(
                text,
                "username=x-access-token\npassword=ghs_secretValue12345678901234567890\n"
            );
        }

        // `store` and `erase` are silent no-ops.
        let mut noop_out = Vec::new();
        run_credential_helper_cli(
            &base_args("store"),
            Cursor::new("protocol=https\nhost=github.com\n"),
            &mut noop_out,
        )
        .expect("store must be no-op");
        assert!(noop_out.is_empty());

        // Mismatched protocol, host, or path MUST fail closed with zero stdout bytes.
        for (label, bad_input) in [
            ("http downgrade", "protocol=http\nhost=github.com\npath=acme/editorial.git\n"),
            ("evil host", "protocol=https\nhost=evil.example\npath=acme/editorial.git\n"),
            ("other repo", "protocol=https\nhost=github.com\npath=acme/other-repo.git\n"),
            ("missing path", "protocol=https\nhost=github.com\n"),
        ] {
            let mut out = Vec::new();
            assert!(
                run_credential_helper_cli(&base_args("get"), Cursor::new(bad_input), &mut out)
                    .is_err(),
                "{label} must fail closed"
            );
            assert!(out.is_empty(), "{label} must write zero bytes to stdout");
        }

        // Dropping removes the ephemeral token file & directory.
        drop(cred);
        assert!(!token_path.exists());
    }

    #[test]
    fn ssh_config_embeds_pinned_github_keys_and_enforces_strict_options() {
        let secrets = GitAuthSecrets::default()
            .with_ssh_private_key("-----BEGIN OPENSSH PRIVATE KEY-----\ntestkey\n-----END OPENSSH PRIVATE KEY-----");
        let ssh = EphemeralSshConfig::prepare(&GitAuthConfig::default(), &secrets)
            .expect("prepare ssh config");

        let cmd = ssh.git_ssh_command();
        assert!(cmd.contains("-F /dev/null"));
        assert!(cmd.contains("-o GlobalKnownHostsFile=/dev/null"));
        assert!(cmd.contains("-o IdentitiesOnly=yes"));
        assert!(cmd.contains("-o IdentityAgent=none"));
        assert!(cmd.contains("-o StrictHostKeyChecking=yes"));
        assert!(cmd.contains("-o 'UserKnownHostsFile=\""));
        assert!(cmd.contains("-o BatchMode=yes"));
        assert!(cmd.contains("-o ForwardAgent=no"));
        assert!(cmd.contains("-o ControlMaster=no"));
        assert!(cmd.contains("-o ConnectTimeout=15"));

        let known_hosts = fs::read_to_string(ssh.known_hosts_path()).unwrap();
        assert!(known_hosts.contains("github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5"));
        assert!(known_hosts.contains("github.com ecdsa-sha2-nistp256"));
        assert!(known_hosts.contains("github.com ssh-rsa"));

        // Overly permissive SSH key file on Unix is rejected.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir = TempDir::new().unwrap();
            let key_file = dir.path().join("loose_key");
            fs::write(&key_file, "key").unwrap();
            fs::set_permissions(&key_file, fs::Permissions::from_mode(0o644)).unwrap();
            let loose_secrets = GitAuthSecrets::default().with_ssh_private_key_path(&key_file);
            assert!(matches!(
                EphemeralSshConfig::prepare(&GitAuthConfig::default(), &loose_secrets),
                Err(GitAuthError::InvalidSshConfig(_))
            ));
        }

        // Reject attempts to disable SSH host-key pinning via `/dev/null` or `none`.
        for disabled in ["/dev/null", "none", "NONE"] {
            let bad_cfg = GitAuthConfig {
                ssh_known_hosts_path: Some(disabled.to_owned()),
                ..GitAuthConfig::default()
            };
            assert!(
                matches!(
                    EphemeralSshConfig::prepare(&bad_cfg, &secrets),
                    Err(GitAuthError::InvalidSshConfig(_))
                ),
                "ssh_known_hosts_path={disabled:?} must be rejected"
            );
        }
    }

    #[test]
    fn redact_git_output_scrubs_secrets_tokens_userinfo_auth_headers_and_pems() {
        let active = "my_custom+secret/token=42";
        let pct: String = url::form_urlencoded::byte_serialize(active.as_bytes()).collect();
        let pct_lower = pct.to_ascii_lowercase();
        let b64 = BASE64_STD.encode(format!("x-access-token:{active}").as_bytes());
        let sample = format!(
            "fatal: unable to access 'https://x-access-token:ghs_1234567890abcdefghij123456@github.com/acme/site.git/'\n\
             HTTPS://user:p@ssword@github.com/acme/site.git\n\
             github_pat_11AAAAAA_0123456789abcdefghijklmnopqrstuvwxyz\n\
             Authorization: Bearer {active}\n\
             Proxy-Authorization: Basic {b64}\n\
             ssh://user:sshsecret@github.com/acme/site.git\n\
             encoded={pct} lower={pct_lower}\n\
             -----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAsecret\n-----END RSA PRIVATE KEY-----\n\
             truncated: -----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw"
        );

        let redacted = redact_git_output(&sample, &[active]);
        assert!(!redacted.contains(active), "raw secret leaked: {redacted}");
        assert!(!redacted.contains(&pct), "percent-encoded secret leaked: {redacted}");
        assert!(!redacted.contains(&pct_lower), "lowercase percent-encoded secret leaked: {redacted}");
        assert!(!redacted.contains(&b64), "base64 basic auth leaked: {redacted}");
        assert!(!redacted.contains("ssword"), "password with @ leaked: {redacted}");
        assert!(!redacted.contains("ghs_1234567890"), "ghs token leaked: {redacted}");
        assert!(!redacted.contains("github_pat_11AAAAAA"), "PAT leaked: {redacted}");
        assert!(!redacted.contains("sshsecret"), "ssh userinfo leaked: {redacted}");
        assert!(!redacted.contains("MIIEowIBAAKCAQEAsecret"), "PEM leaked: {redacted}");
        assert!(!redacted.contains("MIIEvQIBADAN"), "truncated PEM leaked: {redacted}");
        assert!(redacted.contains("https://[REDACTED]@github.com/acme/site.git/"));
        assert!(redacted.contains("HTTPS://[REDACTED]@github.com/acme/site.git"));
        assert!(redacted.contains("ssh://[REDACTED]@github.com/acme/site.git"));
        assert!(redacted.contains("[REDACTED_PRIVATE_KEY]"));
    }

    #[test]
    fn git_auth_secrets_debug_never_exposes_secret_values() {
        let secrets = GitAuthSecrets::default()
            .with_token("github_pat_supersecret1234567890123456")
            .with_github_app_pem("-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----")
            .with_ssh_private_key("-----BEGIN OPENSSH PRIVATE KEY-----\nsshsecret\n-----END OPENSSH PRIVATE KEY-----");
        let dbg = format!("{secrets:?}");
        assert!(!dbg.contains("supersecret"));
        assert!(!dbg.contains("sshsecret"));
        assert!(!dbg.contains("BEGIN PRIVATE KEY"));
    }
}
