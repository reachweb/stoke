//! SSRF-safe GitHub REST API client (`T9.2`, `R9.1`) for:
//! - Minting GitHub App Installation Access Tokens (`POST /app/installations/{id}/access_tokens`)
//! - Resolving GitHub App bot identity (`GET /app` + `GET /users/{slug}[bot]`)
//! - Testing repository connectivity & push permission (`GET /repos/{owner}/{repo}`)
//! - Opening or updating CMS Pull Requests (`GET/POST/PATCH /repos/{owner}/{repo}/pulls`)

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::json;
use stoke_core::config::is_valid_github_repository_slug;
use tokio::sync::RwLock as AsyncRwLock;
use url::{Host, Url};

use crate::auth::sanitize_git_error_message;
use crate::remote::GitRemoteError;
use crate::repo::{CommitRecord, GitAuthor, GitHubRepoSlug};

/// Canonical GitHub.com REST API base URL.
pub const DEFAULT_GITHUB_API_BASE_URL: &str = "https://api.github.com";

/// GitHub REST API version header pinned per GitHub docs.
const GITHUB_API_VERSION: &str = "2022-11-28";

/// DNS resolution timeout for SSRF-checked GitHub Enterprise Server endpoints.
const DNS_LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// HTTP request timeout for GitHub REST API calls.
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum error message length included in structured [`GitRemoteError`].
const MAX_API_ERROR_CHARS: usize = 512;

/// Maximum GitHub REST API response body size read into memory (1 MiB).
const MAX_GITHUB_API_RESPONSE_BYTES: usize = 1024 * 1024;

/// Maximum response body size read for recursive Git trees & blob reads (8 MiB).
const MAX_GITHUB_TREE_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// Maximum raw file payload size accepted for GitHub Git Data API blob uploads (10 MiB).
pub const MAX_API_BLOB_BYTES: usize = 10 * 1024 * 1024;

/// GitHub Git Data API commit object returned by `GET /repos/{owner}/{repo}/git/commits/{sha}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubCommitObject {
    pub sha: String,
    pub tree_sha: String,
    pub parents: Vec<String>,
    pub message: String,
    pub author_name: Option<String>,
    pub author_date: Option<DateTime<Utc>>,
}

/// Single entry inside a recursive GitHub tree response.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitHubTreeEntry {
    pub path: String,
    pub mode: String,
    #[serde(rename = "type")]
    pub entry_type: String,
    pub sha: String,
}

/// Response from `GET /repos/{owner}/{repo}/compare/{base}...{head}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubCompareResult {
    /// Changed/renamed file paths reported by GitHub Compare (GitHub caps at 300 files).
    pub files: Vec<String>,
    /// Comparison status (`"ahead"`, `"behind"`, `"diverged"`, `"identical"`, or empty on mocks).
    pub status: String,
    /// Number of commits `base` is ahead of `head` (`> 0` on force-push reverts/divergences).
    pub behind_by: u64,
    /// Number of commits `head` is ahead of `base`.
    pub ahead_by: u64,
}

/// Response from `GET /repos/{owner}/{repo}/git/trees/{sha}?recursive=1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubTreeResponse {
    pub sha: String,
    pub tree: Vec<GitHubTreeEntry>,
    pub truncated: bool,
}

/// Mutation entry submitted to `POST /repos/{owner}/{repo}/git/trees`.
///
/// `sha: Some(blob_sha)` upserts a `100644` blob; `sha: None` serializes `"sha": null` to delete
/// an existing path from `base_tree`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubTreeEntryInput {
    pub path: String,
    pub sha: Option<String>,
}

/// Short-lived GitHub App Installation Access Token returned by GitHub's REST API.
#[derive(Clone)]
pub struct InstallationToken {
    pub token: String,
    pub expires_at: DateTime<Utc>,
}

impl std::fmt::Debug for InstallationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstallationToken")
            .field("token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Non-secret repository connection diagnostics returned by [`GitHubClient::test_connection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubConnectionInfo {
    pub full_name: String,
    pub default_branch: String,
    pub private: bool,
    pub can_push: bool,
    pub html_url: String,
}

/// Parameters for opening or updating a GitHub Pull Request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestRequest {
    pub repo: GitHubRepoSlug,
    pub head_branch: String,
    pub base_branch: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
}

/// Result of creating or updating a GitHub Pull Request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestResult {
    pub number: u64,
    pub html_url: String,
    pub created: bool,
}

/// TTL for reusing a DNS-pinned `reqwest::Client` across requests in a single sync batch
/// (preserves HTTP/2 keep-alive & TLS sessions while re-verifying DNS periodically).
const PINNED_CLIENT_CACHE_TTL: Duration = Duration::from_secs(30);

/// SSRF-hardened GitHub REST API client.
///
/// Always disables redirects (`Policy::none()`), disables ambient proxies, enforces `https://`
/// (except in explicit loopback test constructors), and pins DNS-resolved non-private IP addresses
/// into `reqwest::Client` to eliminate DNS-rebinding pivots when targeting GitHub Enterprise Server.
#[derive(Clone)]
pub struct GitHubClient {
    base_url: String,
    allow_loopback_for_tests: bool,
    pinned_client_cache: Arc<AsyncRwLock<Option<(Instant, reqwest::Client)>>>,
}

impl std::fmt::Debug for GitHubClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubClient")
            .field("base_url", &self.base_url)
            .field("allow_loopback_for_tests", &self.allow_loopback_for_tests)
            .finish_non_exhaustive()
    }
}

impl GitHubClient {
    /// Creates a production fail-closed [`GitHubClient`].
    ///
    /// Defaults to `https://api.github.com` when `custom_api_base_url` is `None`.
    pub fn new(custom_api_base_url: Option<&str>) -> Result<Self, GitRemoteError> {
        let base_url = normalize_base_url(custom_api_base_url)?;
        // Perform immediate syntactic & literal-IP validation before any network call.
        validate_api_url_syntax(&base_url, false)?;
        Ok(Self {
            base_url,
            allow_loopback_for_tests: false,
            pinned_client_cache: Arc::new(AsyncRwLock::new(None)),
        })
    }

    /// Creates a [`GitHubClient`] targeting an explicit loopback mock HTTP server for tests.
    ///
    /// Rejects non-loopback targets so test constructors can never accidentally weaken SSRF rules
    /// against private network or metadata addresses.
    pub fn for_loopback_test(base_url: &str) -> Result<Self, GitRemoteError> {
        let cleaned = normalize_base_url(Some(base_url))?;
        let parsed = Url::parse(&cleaned).map_err(|err| GitRemoteError::GitHubApi {
            status: None,
            message: format!("invalid test GitHub API URL: {err}"),
        })?;
        let is_loopback = match parsed.host() {
            Some(Host::Ipv4(v4)) => v4.is_loopback(),
            Some(Host::Ipv6(v6)) => v6.is_loopback(),
            Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
            None => false,
        };
        if !is_loopback {
            return Err(GitRemoteError::GitHubApi {
                status: None,
                message: "for_loopback_test only accepts loopback hosts (127.0.0.1 / ::1 / localhost)"
                    .to_owned(),
            });
        }
        Ok(Self {
            base_url: cleaned,
            allow_loopback_for_tests: true,
            pinned_client_cache: Arc::new(AsyncRwLock::new(None)),
        })
    }

    fn validate_oid_segment<'a>(
        &self,
        label: &str,
        raw: &'a str,
    ) -> Result<&'a str, GitRemoteError> {
        let clean = raw.trim();
        let valid = if self.allow_loopback_for_tests {
            !clean.is_empty()
                && clean.len() <= 128
                && clean
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        } else {
            (clean.len() == 40 || clean.len() == 64)
                && clean.bytes().all(|b| b.is_ascii_hexdigit())
        };
        if !valid {
            return Err(GitRemoteError::GitHubApi {
                status: None,
                message: format!("invalid GitHub {label} object ID"),
            });
        }
        Ok(clean)
    }

    /// Returns the normalized base URL (without trailing slash).
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Exchanges a signed GitHub App RS256 JWT for a short-lived 1-hour Installation Access Token.
    pub async fn mint_installation_token(
        &self,
        jwt: &str,
        installation_id: &str,
    ) -> Result<InstallationToken, GitRemoteError> {
        let clean_id = installation_id.trim();
        if clean_id.is_empty() || !clean_id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(GitRemoteError::AuthNotConfigured {
                method: "github_app".to_owned(),
                reason: "git.auth.github_installation_id must be a numeric installation ID"
                    .to_owned(),
            });
        }

        let url = format!("{}/app/installations/{clean_id}/access_tokens", self.base_url);
        let client = self.build_pinned_client(&url).await?;

        let response = client
            .post(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(jwt)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[jwt]))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body = read_bounded_text(response, &[jwt]).await?;

        if !status.is_success() {
            return Err(map_github_http_error(status, &headers, &body, &[jwt]));
        }

        #[derive(Deserialize)]
        struct TokenResponse {
            token: String,
            expires_at: DateTime<Utc>,
        }

        let parsed: TokenResponse =
            serde_json::from_str(&body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(status.as_u16()),
                message: format!("unexpected GitHub installation token response: {err}"),
            })?;

        Ok(InstallationToken {
            token: parsed.token,
            expires_at: parsed.expires_at,
        })
    }

    /// Resolves the GitHub App's bot identity (`{slug}[bot]` and
    /// `{bot_user_id}+{slug}[bot]@users.noreply.github.com`) for `GIT_COMMITTER_*` attribution.
    ///
    /// Authenticates `GET /app` with the GitHub App JWT and `GET /users/{slug}[bot]` with
    /// `installation_token` (when available) rather than the App JWT, because GitHub rejects
    /// App JWTs on `/users/*` endpoints.
    pub async fn resolve_app_bot_identity(
        &self,
        jwt: &str,
        installation_token: Option<&str>,
    ) -> Result<GitAuthor, GitRemoteError> {
        let app_url = format!("{}/app", self.base_url);
        let client = self.build_pinned_client(&app_url).await?;

        let response = client
            .get(&app_url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(jwt)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[jwt]))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body = read_bounded_text(response, &[jwt]).await?;

        if !status.is_success() {
            return Err(map_github_http_error(status, &headers, &body, &[jwt]));
        }

        #[derive(Deserialize)]
        struct AppInfo {
            slug: String,
        }

        let app: AppInfo = serde_json::from_str(&body).map_err(|err| GitRemoteError::GitHubApi {
            status: Some(status.as_u16()),
            message: format!("unexpected GitHub /app response: {err}"),
        })?;
        let clean_slug = app.slug.trim();
        if clean_slug.is_empty()
            || clean_slug.len() > 100
            || !clean_slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(GitRemoteError::GitHubApi {
                status: Some(status.as_u16()),
                message: "GitHub /app returned an invalid app slug".to_owned(),
            });
        }
        let bot_login = format!("{clean_slug}[bot]");

        // Best-effort lookup of numeric bot user ID so GitHub links the committer avatar cleanly.
        // Uses the installation token (never the App JWT, which GitHub rejects on `/users/*`).
        let user_url = format!("{}/users/{clean_slug}%5Bbot%5D", self.base_url);
        let mut user_req = client
            .get(&user_url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent());
        let mut user_secrets: Vec<&str> = vec![jwt];
        if let Some(iat) = installation_token.filter(|s| !s.trim().is_empty()) {
            user_req = user_req.bearer_auth(iat);
            user_secrets.push(iat);
        }
        if let Ok(user_resp) = user_req.send().await
            && user_resp.status().is_success()
            && let Ok(user_body) = read_bounded_text(user_resp, &user_secrets).await
        {
            #[derive(Deserialize)]
            struct BotUser {
                id: u64,
            }
            if let Ok(bot) = serde_json::from_str::<BotUser>(&user_body) {
                return Ok(GitAuthor::new(
                    bot_login.clone(),
                    format!("{}+{bot_login}@users.noreply.github.com", bot.id),
                ));
            }
        }

        Ok(GitAuthor::new(
            bot_login.clone(),
            format!("{bot_login}@users.noreply.github.com"),
        ))
    }

    /// Verifies GitHub API reachability, repository access, and push permissions for `repo`.
    pub async fn test_connection(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
    ) -> Result<GitHubConnectionInfo, GitRemoteError> {
        validate_repo_slug(repo)?;
        let url = format!("{}/repos/{}/{}", self.base_url, repo.owner, repo.repo);
        let client = self.build_pinned_client(&url).await?;

        let response = client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body = read_bounded_text(response, &[token]).await?;

        if !status.is_success() {
            return Err(map_github_http_error(status, &headers, &body, &[token]));
        }

        #[derive(Deserialize)]
        struct RepoPermissions {
            #[serde(default)]
            push: bool,
        }

        #[derive(Deserialize)]
        struct RepoResponse {
            full_name: String,
            default_branch: String,
            private: bool,
            html_url: String,
            permissions: Option<RepoPermissions>,
        }

        let parsed: RepoResponse =
            serde_json::from_str(&body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(status.as_u16()),
                message: format!("unexpected GitHub /repos response: {err}"),
            })?;

        Ok(GitHubConnectionInfo {
            full_name: parsed.full_name,
            default_branch: parsed.default_branch,
            private: parsed.private,
            // GitHub App installation tokens sometimes omit `permissions` on `/repos`, while
            // fine-grained PATs include `permissions.push`; treat missing field as unknown/true
            // only if push check isn't explicitly false.
            can_push: parsed.permissions.map(|p| p.push).unwrap_or(true),
            html_url: parsed.html_url,
        })
    }

    /// Creates a Pull Request for `req.head_branch -> req.base_branch`, or updates an existing
    /// open Pull Request matching the same `head` and `base` branches.
    pub async fn create_or_update_pull_request(
        &self,
        token: &str,
        req: &PullRequestRequest,
    ) -> Result<PullRequestResult, GitRemoteError> {
        validate_repo_slug(&req.repo)?;
        let pulls_base = format!(
            "{}/repos/{}/{}/pulls",
            self.base_url, req.repo.owner, req.repo.repo
        );
        let client = self.build_pinned_client(&pulls_base).await?;

        // 1. Look for an existing open PR for `{owner}:{head}` targeting `base`.
        let mut list_url = Url::parse(&pulls_base).map_err(|err| GitRemoteError::GitHubApi {
            status: None,
            message: format!("invalid GitHub pulls URL: {err}"),
        })?;
        {
            let head_query = format!("{}:{}", req.repo.owner, req.head_branch);
            let mut pairs = list_url.query_pairs_mut();
            pairs.append_pair("state", "open");
            pairs.append_pair("head", &head_query);
            pairs.append_pair("base", &req.base_branch);
            pairs.append_pair("per_page", "1");
        }
        let list_resp = client
            .get(list_url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let list_status = list_resp.status();
        let list_headers = list_resp.headers().clone();
        let list_body = read_bounded_text(list_resp, &[token]).await?;

        if !list_status.is_success() {
            return Err(map_github_http_error(
                list_status,
                &list_headers,
                &list_body,
                &[token],
            ));
        }

        #[derive(Deserialize)]
        struct PrSummary {
            number: u64,
            html_url: String,
        }

        let existing: Vec<PrSummary> =
            serde_json::from_str(&list_body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(list_status.as_u16()),
                message: format!("unexpected GitHub pulls list response: {err}"),
            })?;

        if let Some(open_pr) = existing.into_iter().next() {
            let patch_url = format!("{pulls_base}/{}", open_pr.number);
            let patch_resp = client
                .patch(&patch_url)
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
                .header("User-Agent", user_agent())
                .bearer_auth(token)
                .json(&json!({
                    "title": req.title,
                    "body": req.body,
                }))
                .send()
                .await
                .map_err(|err| map_reqwest_error(err, &[token]))?;

            let patch_status = patch_resp.status();
            let patch_headers = patch_resp.headers().clone();
            let patch_body = read_bounded_text(patch_resp, &[token]).await?;

            if !patch_status.is_success() {
                return Err(map_github_http_error(
                    patch_status,
                    &patch_headers,
                    &patch_body,
                    &[token],
                ));
            }

            let updated: PrSummary =
                serde_json::from_str(&patch_body).unwrap_or(open_pr);
            return Ok(PullRequestResult {
                number: updated.number,
                html_url: updated.html_url,
                created: false,
            });
        }

        // 2. No open PR found — open a new Pull Request.
        let create_resp = client
            .post(&pulls_base)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .json(&json!({
                "title": req.title,
                "head": req.head_branch,
                "base": req.base_branch,
                "body": req.body,
                "draft": req.draft,
            }))
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let create_status = create_resp.status();
        let create_headers = create_resp.headers().clone();
        let create_body = read_bounded_text(create_resp, &[token]).await?;

        if !create_status.is_success() {
            return Err(map_github_http_error(
                create_status,
                &create_headers,
                &create_body,
                &[token],
            ));
        }

        let created: PrSummary =
            serde_json::from_str(&create_body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(create_status.as_u16()),
                message: format!("unexpected GitHub create PR response: {err}"),
            })?;

        Ok(PullRequestResult {
            number: created.number,
            html_url: created.html_url,
            created: true,
        })
    }

    // =========================================================================
    // Git Data REST API (Pure-HTTPS Atomic Multi-File Commits, `T12.6`)
    // =========================================================================

    /// Fetches the current commit SHA of `refs/heads/{branch}`, returning `Ok(None)` if the branch
    /// does not exist (`404`) or the repository is empty (`409`).
    pub async fn get_ref(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        branch: &str,
    ) -> Result<Option<String>, GitRemoteError> {
        validate_repo_slug(repo)?;
        let encoded_branch = percent_encode_path_segments(branch)?;
        let url = format!(
            "{}/repos/{}/{}/git/ref/heads/{encoded_branch}",
            self.base_url, repo.owner, repo.repo
        );
        let client = self.build_pinned_client(&url).await?;

        let response = client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body = read_bounded_text(response, &[token]).await?;

        if status == StatusCode::NOT_FOUND || status == StatusCode::CONFLICT {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(map_github_http_error(status, &headers, &body, &[token]));
        }

        #[derive(Deserialize)]
        struct RefObject {
            sha: String,
        }
        #[derive(Deserialize)]
        struct RefResponse {
            object: RefObject,
        }

        let parsed: RefResponse =
            serde_json::from_str(&body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(status.as_u16()),
                message: format!("unexpected GitHub git/ref response: {err}"),
            })?;
        Ok(Some(parsed.object.sha))
    }

    /// Creates a new branch ref `refs/heads/{branch}` pointing at `sha`.
    pub async fn create_ref(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        branch: &str,
        sha: &str,
    ) -> Result<(), GitRemoteError> {
        validate_repo_slug(repo)?;
        let clean_sha = self.validate_oid_segment("ref", sha)?;
        let _ = percent_encode_path_segments(branch)?;
        let url = format!("{}/repos/{}/{}/git/refs", self.base_url, repo.owner, repo.repo);
        let client = self.build_pinned_client(&url).await?;

        let response = client
            .post(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .json(&json!({
                "ref": format!("refs/heads/{branch}"),
                "sha": clean_sha,
            }))
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body = read_bounded_text(response, &[token]).await?;

        if !status.is_success() {
            return Err(map_ref_update_error(status, &headers, &body, branch, &[token]));
        }
        Ok(())
    }

    /// Fast-forwards `refs/heads/{branch}` to `sha` with **`"force": false` hardcoded**
    /// (enforcing Stoke's strict no-force-push security invariant).
    pub async fn update_ref_fast_forward(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        branch: &str,
        sha: &str,
    ) -> Result<(), GitRemoteError> {
        validate_repo_slug(repo)?;
        let clean_sha = self.validate_oid_segment("ref", sha)?;
        let encoded_branch = percent_encode_path_segments(branch)?;
        let url = format!(
            "{}/repos/{}/{}/git/refs/heads/{encoded_branch}",
            self.base_url, repo.owner, repo.repo
        );
        let client = self.build_pinned_client(&url).await?;

        let response = client
            .patch(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .json(&json!({
                "sha": clean_sha,
                "force": false,
            }))
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body = read_bounded_text(response, &[token]).await?;

        if !status.is_success() {
            return Err(map_ref_update_error(status, &headers, &body, branch, &[token]));
        }
        Ok(())
    }

    /// Fetches a Git commit object (`tree.sha`, `parents`, `message`, `author`).
    pub async fn get_commit(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        sha: &str,
    ) -> Result<GitHubCommitObject, GitRemoteError> {
        validate_repo_slug(repo)?;
        let clean_sha = self.validate_oid_segment("commit", sha)?;
        let url = format!(
            "{}/repos/{}/{}/git/commits/{clean_sha}",
            self.base_url, repo.owner, repo.repo
        );
        let client = self.build_pinned_client(&url).await?;

        let response = client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body = read_bounded_text(response, &[token]).await?;

        if !status.is_success() {
            return Err(map_github_http_error(status, &headers, &body, &[token]));
        }

        #[derive(Deserialize)]
        struct ShaObj {
            sha: String,
        }
        #[derive(Deserialize)]
        struct CommitAuthorObj {
            name: Option<String>,
            date: Option<DateTime<Utc>>,
        }
        #[derive(Deserialize)]
        struct CommitResp {
            sha: String,
            tree: ShaObj,
            #[serde(default)]
            parents: Vec<ShaObj>,
            #[serde(default)]
            message: String,
            author: Option<CommitAuthorObj>,
        }

        let parsed: CommitResp =
            serde_json::from_str(&body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(status.as_u16()),
                message: format!("unexpected GitHub git/commits response: {err}"),
            })?;

        Ok(GitHubCommitObject {
            sha: parsed.sha,
            tree_sha: parsed.tree.sha,
            parents: parsed.parents.into_iter().map(|p| p.sha).collect(),
            message: parsed.message,
            author_name: parsed.author.as_ref().and_then(|a| a.name.clone()),
            author_date: parsed.author.and_then(|a| a.date),
        })
    }

    /// Fetches the recursive tree for `tree_sha` (capped safely at 8 MiB).
    pub async fn get_tree_recursive(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        tree_sha: &str,
    ) -> Result<GitHubTreeResponse, GitRemoteError> {
        validate_repo_slug(repo)?;
        let clean_tree_sha = self.validate_oid_segment("tree", tree_sha)?;
        let base_path = format!(
            "{}/repos/{}/{}/git/trees/{clean_tree_sha}",
            self.base_url, repo.owner, repo.repo
        );
        let client = self.build_pinned_client(&base_path).await?;
        let url = format!("{base_path}?recursive=1");

        let response = client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body =
            read_bounded_text_with_limit(response, &[token], MAX_GITHUB_TREE_RESPONSE_BYTES)
                .await?;

        if !status.is_success() {
            return Err(map_github_http_error(status, &headers, &body, &[token]));
        }

        #[derive(Deserialize)]
        struct TreeResp {
            sha: String,
            #[serde(default)]
            tree: Vec<GitHubTreeEntry>,
            #[serde(default)]
            truncated: bool,
        }

        let parsed: TreeResp =
            serde_json::from_str(&body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(status.as_u16()),
                message: format!("unexpected GitHub git/trees response: {err}"),
            })?;

        Ok(GitHubTreeResponse {
            sha: parsed.sha,
            tree: parsed.tree,
            truncated: parsed.truncated,
        })
    }

    /// Inspects the GitHub Contents API object type (`"file"`, `"dir"`, `"symlink"`,
    /// `"submodule"`) for `path` at `git_ref` using `Accept: application/vnd.github.object+json`.
    ///
    /// Returns `Ok(None)` on `404`, and maps GitHub's `403 too_large` error (which only occurs
    /// for regular files > 1 MiB) to `Ok(Some("file"))`.
    pub async fn get_content_object_type_at_ref(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        path: &str,
        git_ref: &str,
    ) -> Result<Option<String>, GitRemoteError> {
        validate_repo_slug(repo)?;
        let encoded_path = percent_encode_path_segments(path)?;
        let base_path = format!(
            "{}/repos/{}/{}/contents/{encoded_path}",
            self.base_url, repo.owner, repo.repo
        );
        let mut url = Url::parse(&base_path).map_err(|err| GitRemoteError::GitHubApi {
            status: None,
            message: format!("invalid GitHub contents URL: {err}"),
        })?;
        url.query_pairs_mut().append_pair("ref", git_ref);
        let client = self.build_pinned_client(&base_path).await?;

        let response = client
            .get(url)
            .header("Accept", "application/vnd.github.object+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        // `application/vnd.github.object+json` returns inline base64 `"content"` (~1.38x expansion)
        // for files up to 1 MiB and full entry lists for large directories, so enforce the larger
        // tree response cap (8 MiB) instead of the 1 MiB metadata cap.
        let body =
            read_bounded_text_with_limit(response, &[token], MAX_GITHUB_TREE_RESPONSE_BYTES)
                .await?;
        if status == StatusCode::FORBIDDEN && body.to_ascii_lowercase().contains("too_large") {
            return Ok(Some("file".to_owned()));
        }
        if !status.is_success() {
            return Err(map_github_http_error(status, &headers, &body, &[token]));
        }

        if body.trim_start().starts_with('[') {
            return Ok(Some("dir".to_owned()));
        }

        #[derive(Deserialize)]
        struct ContentObjectMeta {
            #[serde(rename = "type", default)]
            entry_type: String,
        }
        let parsed: ContentObjectMeta =
            serde_json::from_str(&body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(status.as_u16()),
                message: format!("unexpected GitHub contents metadata response: {err}"),
            })?;
        if parsed.entry_type.is_empty() {
            return Ok(None);
        }
        Ok(Some(parsed.entry_type))
    }

    /// Returns `true` strictly when `path` at `git_ref` is a regular file blob (returning `false`
    /// for missing paths, directories, symlinks, and submodules).
    pub async fn is_regular_file_at_ref(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        path: &str,
        git_ref: &str,
    ) -> Result<bool, GitRemoteError> {
        Ok(self
            .get_content_object_type_at_ref(token, repo, path, git_ref)
            .await?
            .is_some_and(|kind| kind == "file"))
    }

    /// Checks whether `path` exists as a blob at `git_ref` using a zero-body `HEAD` request with
    /// `Accept: application/vnd.github.raw+json` so files >1 MiB never trigger GitHub's JSON
    /// Contents API `403 too_large` error or response size ceiling.
    pub async fn path_exists_at_ref(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        path: &str,
        git_ref: &str,
    ) -> Result<bool, GitRemoteError> {
        validate_repo_slug(repo)?;
        let encoded_path = percent_encode_path_segments(path)?;
        let base_path = format!(
            "{}/repos/{}/{}/contents/{encoded_path}",
            self.base_url, repo.owner, repo.repo
        );
        let mut url = Url::parse(&base_path).map_err(|err| GitRemoteError::GitHubApi {
            status: None,
            message: format!("invalid GitHub contents URL: {err}"),
        })?;
        url.query_pairs_mut().append_pair("ref", git_ref);
        let client = self.build_pinned_client(&base_path).await?;

        let response = client
            .head(url)
            .header("Accept", "application/vnd.github.raw+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        if status == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        if !status.is_success() {
            let body = read_bounded_text(response, &[token]).await.unwrap_or_default();
            return Err(map_github_http_error(status, &headers, &body, &[token]));
        }
        Ok(true)
    }

    /// Fetches raw decoded bytes of a file at `path` and `git_ref` via the Contents API
    /// (bounded by `max_bytes`, returning `Ok(None)` on `404`).
    pub async fn get_file_contents_at_ref(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        path: &str,
        git_ref: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, GitRemoteError> {
        validate_repo_slug(repo)?;
        let encoded_path = percent_encode_path_segments(path)?;
        let base_path = format!(
            "{}/repos/{}/{}/contents/{encoded_path}",
            self.base_url, repo.owner, repo.repo
        );
        let mut url = Url::parse(&base_path).map_err(|err| GitRemoteError::GitHubApi {
            status: None,
            message: format!("invalid GitHub contents URL: {err}"),
        })?;
        url.query_pairs_mut().append_pair("ref", git_ref);
        let client = self.build_pinned_client(&base_path).await?;

        let response = client
            .get(url)
            .header("Accept", "application/vnd.github.raw+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            let body = read_bounded_text(response, &[token]).await?;
            return Err(map_github_http_error(status, &headers, &body, &[token]));
        }
        let bytes = read_bounded_bytes(response, &[token], max_bytes).await?;
        Ok(Some(bytes))
    }

    /// Uploads a base64-encoded blob to GitHub (`POST /repos/{owner}/{repo}/git/blobs`),
    /// failing closed if `bytes.len() > MAX_API_BLOB_BYTES`.
    pub async fn create_blob_base64(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        bytes: &[u8],
    ) -> Result<String, GitRemoteError> {
        validate_repo_slug(repo)?;
        if bytes.len() > MAX_API_BLOB_BYTES {
            return Err(GitRemoteError::GitHubApi {
                status: None,
                message: format!(
                    "file size ({} bytes) exceeds GitHub API blob limit of {MAX_API_BLOB_BYTES} bytes",
                    bytes.len()
                ),
            });
        }
        let url = format!("{}/repos/{}/{}/git/blobs", self.base_url, repo.owner, repo.repo);
        let client = self.build_pinned_client(&url).await?;
        let encoded = BASE64_STD.encode(bytes);

        let response = client
            .post(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .json(&json!({
                "content": encoded,
                "encoding": "base64",
            }))
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body = read_bounded_text(response, &[token]).await?;

        if !status.is_success() {
            return Err(map_github_http_error(status, &headers, &body, &[token]));
        }

        #[derive(Deserialize)]
        struct BlobResp {
            sha: String,
        }
        let parsed: BlobResp =
            serde_json::from_str(&body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(status.as_u16()),
                message: format!("unexpected GitHub git/blobs response: {err}"),
            })?;
        Ok(parsed.sha)
    }

    /// Creates a new Git tree overlaid onto `base_tree_sha` (`POST /repos/{owner}/{repo}/git/trees`).
    pub async fn create_tree(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        base_tree_sha: &str,
        entries: &[GitHubTreeEntryInput],
    ) -> Result<String, GitRemoteError> {
        validate_repo_slug(repo)?;
        let clean_base_tree = self.validate_oid_segment("base_tree", base_tree_sha)?;
        let url = format!("{}/repos/{}/{}/git/trees", self.base_url, repo.owner, repo.repo);
        let client = self.build_pinned_client(&url).await?;

        let tree_items: Vec<serde_json::Value> = entries
            .iter()
            .map(|e| {
                json!({
                    "path": e.path,
                    "mode": "100644",
                    "type": "blob",
                    "sha": e.sha,
                })
            })
            .collect();

        let response = client
            .post(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .json(&json!({
                "base_tree": clean_base_tree,
                "tree": tree_items,
            }))
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body = read_bounded_text(response, &[token]).await?;

        if !status.is_success() {
            return Err(map_github_http_error(status, &headers, &body, &[token]));
        }

        #[derive(Deserialize)]
        struct TreeResp {
            sha: String,
        }
        let parsed: TreeResp =
            serde_json::from_str(&body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(status.as_u16()),
                message: format!("unexpected GitHub create tree response: {err}"),
            })?;
        Ok(parsed.sha)
    }

    /// Creates a Git commit object (`POST /repos/{owner}/{repo}/git/commits`) preserving explicit
    /// human `author` identity, optional bot `committer` identity, and `Co-authored-by:` trailers.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_commit(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        message: &str,
        tree_sha: &str,
        parents: &[String],
        author: &GitAuthor,
        committer: Option<&GitAuthor>,
        timestamp: DateTime<Utc>,
    ) -> Result<String, GitRemoteError> {
        validate_repo_slug(repo)?;
        let clean_tree = self.validate_oid_segment("tree", tree_sha)?;
        for parent in parents {
            self.validate_oid_segment("parent", parent)?;
        }
        let url = format!(
            "{}/repos/{}/{}/git/commits",
            self.base_url, repo.owner, repo.repo
        );
        let client = self.build_pinned_client(&url).await?;
        let iso_date = timestamp.to_rfc3339_opts(SecondsFormat::Secs, true);
        let clean_author = author.sanitized();

        let mut payload = json!({
            "message": message,
            "tree": clean_tree,
            "parents": parents,
            "author": {
                "name": clean_author.name,
                "email": clean_author.email,
                "date": iso_date,
            },
        });
        if let Some(committer) = committer {
            let clean_committer = committer.sanitized();
            payload["committer"] = json!({
                "name": clean_committer.name,
                "email": clean_committer.email,
                "date": iso_date,
            });
        }

        let response = client
            .post(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .json(&payload)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body = read_bounded_text(response, &[token]).await?;

        if !status.is_success() {
            return Err(map_github_http_error(status, &headers, &body, &[token]));
        }

        #[derive(Deserialize)]
        struct CommitResp {
            sha: String,
        }
        let parsed: CommitResp =
            serde_json::from_str(&body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(status.as_u16()),
                message: format!("unexpected GitHub create commit response: {err}"),
            })?;
        Ok(parsed.sha)
    }

    /// Compares `base` and `head` commits (`GET /repos/{owner}/{repo}/compare/{base}...{head}`),
    /// returning changed/renamed paths alongside divergence metadata (`status`, `behind_by`).
    pub async fn compare_commits(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        base: &str,
        head: &str,
    ) -> Result<GitHubCompareResult, GitRemoteError> {
        validate_repo_slug(repo)?;
        let clean_base = self.validate_oid_segment("compare base", base)?;
        let clean_head = self.validate_oid_segment("compare head", head)?;
        let url = format!(
            "{}/repos/{}/{}/compare/{clean_base}...{clean_head}",
            self.base_url, repo.owner, repo.repo
        );
        let client = self.build_pinned_client(&url).await?;

        let response = client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body =
            read_bounded_text_with_limit(response, &[token], MAX_GITHUB_TREE_RESPONSE_BYTES)
                .await?;

        if !status.is_success() {
            return Err(map_github_http_error(status, &headers, &body, &[token]));
        }

        #[derive(Deserialize)]
        struct CompareFile {
            filename: String,
            previous_filename: Option<String>,
        }
        #[derive(Deserialize)]
        struct CompareResp {
            #[serde(default)]
            status: String,
            #[serde(default)]
            behind_by: u64,
            #[serde(default)]
            ahead_by: u64,
            #[serde(default)]
            files: Vec<CompareFile>,
        }

        let parsed: CompareResp =
            serde_json::from_str(&body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(status.as_u16()),
                message: format!("unexpected GitHub compare response: {err}"),
            })?;

        let mut paths = Vec::new();
        for f in parsed.files {
            if !paths.contains(&f.filename) {
                paths.push(f.filename);
            }
            if let Some(prev) = f.previous_filename
                && !paths.contains(&prev)
            {
                paths.push(prev);
            }
        }
        Ok(GitHubCompareResult {
            files: paths,
            status: parsed.status,
            behind_by: parsed.behind_by,
            ahead_by: parsed.ahead_by,
        })
    }

    /// Lists file paths modified between `base` and `head` commits
    /// (`GET /repos/{owner}/{repo}/compare/{base}...{head}`).
    pub async fn compare_changed_files(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        base: &str,
        head: &str,
    ) -> Result<Vec<String>, GitRemoteError> {
        Ok(self.compare_commits(token, repo, base, head).await?.files)
    }

    /// Lists recent commits on `branch` (`GET /repos/{owner}/{repo}/commits?sha={branch}&per_page={limit}`),
    /// powering `/cp/git` commit history when no local `.git` directory exists.
    pub async fn list_commits(
        &self,
        token: &str,
        repo: &GitHubRepoSlug,
        branch: &str,
        limit: usize,
    ) -> Result<Vec<CommitRecord>, GitRemoteError> {
        validate_repo_slug(repo)?;
        let clamped = limit.clamp(1, 100);
        let base_path = format!(
            "{}/repos/{}/{}/commits",
            self.base_url, repo.owner, repo.repo
        );
        let mut url = Url::parse(&base_path).map_err(|err| GitRemoteError::GitHubApi {
            status: None,
            message: format!("invalid GitHub commits URL: {err}"),
        })?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("sha", branch);
            pairs.append_pair("per_page", &clamped.to_string());
        }
        let client = self.build_pinned_client(&base_path).await?;

        let response = client
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", user_agent())
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| map_reqwest_error(err, &[token]))?;

        let status = response.status();
        let headers = response.headers().clone();
        if status == StatusCode::CONFLICT || status == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        let body = read_bounded_text(response, &[token]).await?;
        if !status.is_success() {
            return Err(map_github_http_error(status, &headers, &body, &[token]));
        }

        #[derive(Deserialize)]
        struct GhAuthorDetail {
            #[serde(default)]
            name: String,
            #[serde(default)]
            email: String,
            date: Option<DateTime<Utc>>,
        }
        #[derive(Deserialize)]
        struct GhCommitInner {
            #[serde(default)]
            message: String,
            author: Option<GhAuthorDetail>,
            committer: Option<GhAuthorDetail>,
        }
        #[derive(Deserialize)]
        struct GhCommitItem {
            sha: String,
            commit: GhCommitInner,
        }

        let items: Vec<GhCommitItem> =
            serde_json::from_str(&body).map_err(|err| GitRemoteError::GitHubApi {
                status: Some(status.as_u16()),
                message: format!("unexpected GitHub commits list response: {err}"),
            })?;

        let mut records = Vec::with_capacity(items.len());
        for item in items {
            let short_hash: String = item.sha.chars().take(7).collect();
            let mut lines = item.commit.message.lines();
            let summary = lines.next().unwrap_or("").trim().to_owned();
            let rest: String = lines.collect::<Vec<_>>().join("\n").trim().to_owned();
            let body_opt = (!rest.is_empty()).then_some(rest);
            let author_detail = item.commit.author.as_ref().or(item.commit.committer.as_ref());
            let author_name = author_detail
                .map(|a| a.name.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Unknown".to_owned());
            let author_email = author_detail
                .map(|a| a.email.clone())
                .unwrap_or_default();
            let committed_at = author_detail
                .and_then(|a| a.date)
                .unwrap_or_else(Utc::now);

            records.push(CommitRecord {
                hash: item.sha,
                short_hash,
                summary,
                body: body_opt,
                author_name,
                author_email,
                committed_at,
                is_unpushed: false,
                changed_files: Vec::new(),
            });
        }
        Ok(records)
    }

    async fn build_pinned_client(&self, target_url: &str) -> Result<reqwest::Client, GitRemoteError> {
        validate_api_url_syntax(target_url, self.allow_loopback_for_tests)?;

        {
            let guard = self.pinned_client_cache.read().await;
            if let Some((cached_at, ref client)) = *guard
                && cached_at.elapsed() < PINNED_CLIENT_CACHE_TTL
            {
                return Ok(client.clone());
            }
        }

        let validated =
            validate_api_url_and_resolve(&self.base_url, self.allow_loopback_for_tests).await?;

        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        }

        let mut builder = reqwest::Client::builder()
            .redirect(Policy::none())
            .timeout(HTTP_REQUEST_TIMEOUT)
            .no_proxy();

        if matches!(validated.url.host(), Some(Host::Domain(_))) {
            builder = builder.resolve_to_addrs(&validated.host, &validated.resolved_addrs);
        }

        let client = builder.build().map_err(|err| GitRemoteError::GitHubApi {
            status: None,
            message: format!("failed to build GitHub HTTP client: {err}"),
        })?;

        let mut guard = self.pinned_client_cache.write().await;
        *guard = Some((Instant::now(), client.clone()));
        Ok(client)
    }
}

// =============================================================================
// SSRF Validation & DNS Pinning (Mirrors `src/services/webhooks.rs`)
// =============================================================================

struct ValidatedApiTarget {
    host: String,
    resolved_addrs: Vec<SocketAddr>,
    url: Url,
}

fn normalize_base_url(custom: Option<&str>) -> Result<String, GitRemoteError> {
    let raw = custom
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_GITHUB_API_BASE_URL);
    Ok(raw.trim_end_matches('/').to_owned())
}

fn validate_api_url_syntax(raw_url: &str, allow_loopback: bool) -> Result<Url, GitRemoteError> {
    let parsed = Url::parse(raw_url.trim()).map_err(|err| GitRemoteError::GitHubApi {
        status: None,
        message: format!("invalid GitHub API URL: {err}"),
    })?;

    match parsed.scheme() {
        "https" => {}
        "http" if allow_loopback => {}
        other => {
            return Err(GitRemoteError::GitHubApi {
                status: None,
                message: format!(
                    "GitHub API URL scheme '{other}' is forbidden (only https:// is permitted)"
                ),
            });
        }
    }

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(GitRemoteError::GitHubApi {
            status: None,
            message: "GitHub API URL must not contain embedded credentials".to_owned(),
        });
    }

    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(GitRemoteError::GitHubApi {
            status: None,
            message: "GitHub API URL must not include query strings or fragments".to_owned(),
        });
    }

    if parsed.port_or_known_default().is_none_or(|p| p == 0) {
        return Err(GitRemoteError::GitHubApi {
            status: None,
            message: "GitHub API URL has an invalid port".to_owned(),
        });
    }

    match parsed.host() {
        Some(Host::Ipv4(v4)) if is_blocked_ip(IpAddr::V4(v4), allow_loopback) => {
            return Err(GitRemoteError::GitHubApi {
                status: None,
                message: format!("GitHub API IPv4 address {v4} is blocked by SSRF policy"),
            });
        }
        Some(Host::Ipv6(v6)) if is_blocked_ip(IpAddr::V6(v6), allow_loopback) => {
            return Err(GitRemoteError::GitHubApi {
                status: None,
                message: format!("GitHub API IPv6 address {v6} is blocked by SSRF policy"),
            });
        }
        Some(Host::Domain(domain))
            if domain.is_empty() || domain.chars().any(char::is_whitespace) =>
        {
            return Err(GitRemoteError::GitHubApi {
                status: None,
                message: "GitHub API URL domain is invalid".to_owned(),
            });
        }
        None => {
            return Err(GitRemoteError::GitHubApi {
                status: None,
                message: "GitHub API URL is missing a host".to_owned(),
            });
        }
        _ => {}
    }

    Ok(parsed)
}

async fn validate_api_url_and_resolve(
    raw_url: &str,
    allow_loopback: bool,
) -> Result<ValidatedApiTarget, GitRemoteError> {
    let parsed = validate_api_url_syntax(raw_url, allow_loopback)?;
    let port = parsed.port_or_known_default().unwrap_or(443);

    match parsed.host() {
        Some(Host::Ipv4(v4)) => Ok(ValidatedApiTarget {
            host: v4.to_string(),
            resolved_addrs: vec![SocketAddr::new(IpAddr::V4(v4), port)],
            url: parsed,
        }),
        Some(Host::Ipv6(v6)) => Ok(ValidatedApiTarget {
            host: v6.to_string(),
            resolved_addrs: vec![SocketAddr::new(IpAddr::V6(v6), port)],
            url: parsed,
        }),
        Some(Host::Domain(domain)) => {
            let domain_owned = domain.to_owned();
            let resolved: Vec<SocketAddr> = match tokio::time::timeout(
                DNS_LOOKUP_TIMEOUT,
                tokio::net::lookup_host((domain_owned.as_str(), port)),
            )
            .await
            {
                Ok(Ok(addrs)) => addrs.collect(),
                Ok(Err(err)) => {
                    return Err(GitRemoteError::Network {
                        message: format!("DNS lookup for '{domain_owned}:{port}' failed: {err}"),
                    });
                }
                Err(_) => {
                    return Err(GitRemoteError::Network {
                        message: format!(
                            "DNS lookup for '{domain_owned}:{port}' timed out after {}s",
                            DNS_LOOKUP_TIMEOUT.as_secs()
                        ),
                    });
                }
            };

            if resolved.is_empty() {
                return Err(GitRemoteError::Network {
                    message: format!("DNS lookup for '{domain_owned}:{port}' returned no addresses"),
                });
            }

            for addr in &resolved {
                if is_blocked_ip(addr.ip(), allow_loopback) {
                    return Err(GitRemoteError::GitHubApi {
                        status: None,
                        message: format!(
                            "GitHub API host '{domain_owned}' resolved to blocked IP {} (SSRF policy)",
                            addr.ip()
                        ),
                    });
                }
            }

            Ok(ValidatedApiTarget {
                host: domain_owned,
                resolved_addrs: resolved,
                url: parsed,
            })
        }
        None => Err(GitRemoteError::GitHubApi {
            status: None,
            message: "GitHub API URL is missing a host".to_owned(),
        }),
    }
}

/// Checks whether an IP address belongs to a private, loopback, link-local, metadata, CGNAT,
/// multicast, NAT64, SIIT, Teredo, 6to4, or reserved CIDR (shared with `stoke-core` & webhooks).
pub(crate) use stoke_core::net::is_blocked_ip;

async fn read_bounded_bytes(
    mut response: reqwest::Response,
    secrets: &[&str],
    max_bytes: usize,
) -> Result<Vec<u8>, GitRemoteError> {
    let status_code = response.status().as_u16();
    if let Some(declared) = response.content_length()
        && declared > max_bytes as u64
    {
        return Err(GitRemoteError::GitHubApi {
            status: Some(status_code),
            message: format!(
                "GitHub API response exceeded maximum allowed size of {max_bytes} bytes"
            ),
        });
    }

    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| map_reqwest_error(err, secrets))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(GitRemoteError::GitHubApi {
                status: Some(status_code),
                message: format!(
                    "GitHub API response exceeded maximum allowed size of {max_bytes} bytes"
                ),
            });
        }
        buf.extend_from_slice(&chunk);
    }

    Ok(buf)
}

async fn read_bounded_text_with_limit(
    response: reqwest::Response,
    secrets: &[&str],
    max_bytes: usize,
) -> Result<String, GitRemoteError> {
    let buf = read_bounded_bytes(response, secrets, max_bytes).await?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn read_bounded_text(
    response: reqwest::Response,
    secrets: &[&str],
) -> Result<String, GitRemoteError> {
    read_bounded_text_with_limit(response, secrets, MAX_GITHUB_API_RESPONSE_BYTES).await
}

fn validate_repo_slug(repo: &GitHubRepoSlug) -> Result<(), GitRemoteError> {
    let full = format!("{}/{}", repo.owner, repo.repo);
    if !is_valid_github_repository_slug(&full) {
        return Err(GitRemoteError::GitHubApi {
            status: None,
            message: format!("invalid GitHub repository slug '{full}'"),
        });
    }
    Ok(())
}

fn percent_encode_path_segments(raw: &str) -> Result<String, GitRemoteError> {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains('\\')
        || raw.contains('\0')
        || raw.chars().any(char::is_control)
    {
        return Err(GitRemoteError::GitHubApi {
            status: None,
            message: "invalid GitHub API path segment".to_owned(),
        });
    }
    let mut encoded_segments = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(GitRemoteError::GitHubApi {
                status: None,
                message: "GitHub API path must not contain empty, '.', or '..' segments".to_owned(),
            });
        }
        let mut out = String::with_capacity(seg.len());
        for b in seg.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                out.push(b as char);
            } else {
                use std::fmt::Write as _;
                let _ = write!(out, "%{b:02X}");
            }
        }
        encoded_segments.push(out);
    }
    Ok(encoded_segments.join("/"))
}

fn map_ref_update_error(
    status: StatusCode,
    headers: &HeaderMap,
    body: &str,
    branch: &str,
    secrets: &[&str],
) -> GitRemoteError {
    let base = map_github_http_error(status, headers, body, secrets);
    let lower = body.to_ascii_lowercase();
    if status == StatusCode::UNPROCESSABLE_ENTITY
        && (lower.contains("not a fast forward")
            || lower.contains("fast-forward")
            || lower.contains("non-fast-forward")
            || lower.contains("reference already exists"))
    {
        return GitRemoteError::NonFastForward {
            branch: branch.to_owned(),
            message: sanitize_git_error_message(&base.to_string(), secrets, MAX_API_ERROR_CHARS),
        };
    }
    if matches!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY | StatusCode::FORBIDDEN
    ) && (lower.contains("protected branch")
        || lower.contains("repository rule")
        || lower.contains("gh006")
        || lower.contains("gh013")
        || lower.contains("required status check")
        || lower.contains("pull request"))
    {
        let rule_code = if lower.contains("gh013") || lower.contains("repository rule") {
            Some("GH013".to_owned())
        } else if lower.contains("gh006") || lower.contains("protected branch") {
            Some("GH006".to_owned())
        } else {
            None
        };
        return GitRemoteError::ProtectedBranch {
            branch: branch.to_owned(),
            rule_code,
            message: sanitize_git_error_message(&base.to_string(), secrets, MAX_API_ERROR_CHARS),
        };
    }
    base
}

fn user_agent() -> String {
    format!("stoke-cms/{}", crate::VERSION)
}

fn map_reqwest_error(err: reqwest::Error, secrets: &[&str]) -> GitRemoteError {
    use std::error::Error as _;

    let mut details = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        details.push_str(": ");
        details.push_str(&cause.to_string());
        source = cause.source();
    }
    GitRemoteError::Network {
        message: sanitize_git_error_message(&details, secrets, MAX_API_ERROR_CHARS),
    }
}

fn map_github_http_error(
    status: StatusCode,
    headers: &HeaderMap,
    body: &str,
    secrets: &[&str],
) -> GitRemoteError {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum GhErrorItem {
        Text(String),
        Obj {
            message: Option<String>,
            field: Option<String>,
            code: Option<String>,
        },
    }

    #[derive(Deserialize)]
    struct GhErrorBody {
        message: Option<String>,
        errors: Option<Vec<GhErrorItem>>,
    }

    let raw_msg = match serde_json::from_str::<GhErrorBody>(body) {
        Ok(parsed) => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(msg) = parsed.message.filter(|s| !s.trim().is_empty()) {
                parts.push(msg);
            }
            if let Some(items) = parsed.errors {
                let details: Vec<String> = items
                    .into_iter()
                    .filter_map(|item| match item {
                        GhErrorItem::Text(s) if !s.trim().is_empty() => Some(s),
                        GhErrorItem::Obj {
                            message,
                            field,
                            code,
                        } => {
                            if let Some(m) = message.filter(|s| !s.trim().is_empty()) {
                                Some(m)
                            } else {
                                match (field, code) {
                                    (Some(f), Some(c)) => Some(format!("{f}: {c}")),
                                    (None, Some(c)) => Some(c),
                                    _ => None,
                                }
                            }
                        }
                        _ => None,
                    })
                    .collect();
                if !details.is_empty() {
                    parts.push(details.join("; "));
                }
            }
            if parts.is_empty() {
                body.to_owned()
            } else {
                parts.join(": ")
            }
        }
        Err(_) => body.to_owned(),
    };
    let clean = sanitize_git_error_message(&raw_msg, secrets, MAX_API_ERROR_CHARS);

    if status == StatusCode::FORBIDDEN {
        let rate_limit_remaining_zero = headers
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim() == "0");
        let has_retry_after = headers.contains_key("retry-after");
        let lower_msg = raw_msg.to_ascii_lowercase();
        let is_rate_limited = rate_limit_remaining_zero
            || has_retry_after
            || lower_msg.contains("rate limit");
        if is_rate_limited {
            return GitRemoteError::GitHubApi {
                status: Some(StatusCode::TOO_MANY_REQUESTS.as_u16()),
                message: format!("GitHub API HTTP 403 (rate limit): {clean}"),
            };
        }
    }

    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return GitRemoteError::AuthFailed {
            message: format!("GitHub API HTTP {}: {clean}", status.as_u16()),
        };
    }

    GitRemoteError::GitHubApi {
        status: Some(status.as_u16()),
        message: format!("GitHub API HTTP {}: {clean}", status.as_u16()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn ssrf_blocks_non_https_private_loopback_metadata_and_embedded_creds() {
        for bad in [
            "http://api.github.com",
            "https://user:pass@api.github.com",
            "https://127.0.0.1/api/v3",
            "https://169.254.169.254/latest/meta-data",
            "https://10.0.0.5/api/v3",
            "https://192.168.1.1/api/v3",
            "https://172.16.0.1/api/v3",
            "https://[::1]/api/v3",
            "https://[::ffff:169.254.169.254]/api/v3",
            "https://[64:ff9b::169.254.169.254]/api/v3",
            "https://[64:ff9b:1::1]/api/v3",
            "https://[::169.254.169.254]/api/v3",
            "https://[::ffff:0:127.0.0.1]/api/v3",
            "https://[2002:a9fe:a9fe::1]/api/v3",
            "https://[2001:0::1]/api/v3",
            "https://[100::1]/api/v3",
            "https://[2001:2::1]/api/v3",
            "https://[2001:db8::1]/api/v3",
            "https://[fe80::1]/api/v3",
            "https://[fc00::1]/api/v3",
            "https://api.github.com?foo=bar",
            "https://api.github.com#frag",
            "ftp://api.github.com",
        ] {
            assert!(
                GitHubClient::new(Some(bad)).is_err(),
                "expected SSRF guard to reject '{bad}'"
            );
        }

        // Default GitHub.com and public Enterprise domains pass syntax validation.
        assert!(GitHubClient::new(None).is_ok());
        assert!(GitHubClient::new(Some("https://github.example.com/api/v3/")).is_ok());

        // Loopback test constructor rejects non-loopback hosts.
        assert!(GitHubClient::for_loopback_test("http://169.254.169.254").is_err());
        assert!(GitHubClient::for_loopback_test("http://10.0.0.1").is_err());
    }

    async fn spawn_mock_http_server(
        responses: Vec<(&'static str, &'static str)>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let mut captured_requests = Vec::new();
            for (status_line, body) in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap();
                captured_requests.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
            captured_requests
        });
        (format!("http://127.0.0.1:{}", addr.port()), handle)
    }

    #[tokio::test]
    async fn mints_installation_token_resolves_bot_tests_connection_and_creates_or_updates_pr() {
        let (base_url, handle) = spawn_mock_http_server(vec![
            (
                "201 Created",
                r#"{"token":"ghs_mockInstallationToken1234567890","expires_at":"2030-01-01T00:00:00Z"}"#,
            ),
            ("200 OK", r#"{"slug":"stoke-cms"}"#),
            ("200 OK", r#"{"id":41898282}"#),
            (
                "200 OK",
                r#"{"full_name":"acme/site","default_branch":"main","private":true,"html_url":"https://github.com/acme/site","permissions":{"push":true}}"#,
            ),
            // create_or_update_pull_request #1: empty list -> POST create
            ("200 OK", r#"[]"#),
            (
                "201 Created",
                r#"{"number":17,"html_url":"https://github.com/acme/site/pull/17"}"#,
            ),
            // create_or_update_pull_request #2: existing PR -> PATCH update
            (
                "200 OK",
                r#"[{"number":17,"html_url":"https://github.com/acme/site/pull/17"}]"#,
            ),
            (
                "200 OK",
                r#"{"number":17,"html_url":"https://github.com/acme/site/pull/17"}"#,
            ),
        ])
        .await;

        let client = GitHubClient::for_loopback_test(&base_url).unwrap();

        let iat = client
            .mint_installation_token("jwt.payload.sig", "999")
            .await
            .expect("mint IAT");
        assert_eq!(iat.token, "ghs_mockInstallationToken1234567890");

        let bot = client
            .resolve_app_bot_identity("jwt.payload.sig", Some(&iat.token))
            .await
            .expect("resolve bot");
        assert_eq!(bot.name, "stoke-cms[bot]");
        assert_eq!(bot.email, "41898282+stoke-cms[bot]@users.noreply.github.com");

        let slug = GitHubRepoSlug {
            owner: "acme".to_owned(),
            repo: "site".to_owned(),
        };
        let conn = client
            .test_connection(&iat.token, &slug)
            .await
            .expect("test connection");
        assert_eq!(conn.full_name, "acme/site");
        assert!(conn.can_push);
        assert!(conn.private);

        let pr_req = PullRequestRequest {
            repo: slug,
            head_branch: "stoke/content".to_owned(),
            base_branch: "main".to_owned(),
            title: "Content update".to_owned(),
            body: "Updated articles".to_owned(),
            draft: false,
        };
        let created = client
            .create_or_update_pull_request(&iat.token, &pr_req)
            .await
            .expect("create PR");
        assert!(created.created);
        assert_eq!(created.number, 17);

        let updated = client
            .create_or_update_pull_request(&iat.token, &pr_req)
            .await
            .expect("update PR");
        assert!(!updated.created);
        assert_eq!(updated.number, 17);

        let reqs = handle.await.unwrap();
        assert_eq!(reqs.len(), 8);
        assert!(reqs[0].starts_with("POST /app/installations/999/access_tokens "));
        assert!(reqs[1].contains("authorization: Bearer jwt.payload.sig"));
        assert!(reqs[2].starts_with("GET /users/stoke-cms%5Bbot%5D "));
        assert!(reqs[2].contains("authorization: Bearer ghs_mockInstallationToken1234567890"));
        assert!(reqs[5].starts_with("POST /repos/acme/site/pulls "));
        assert!(reqs[7].starts_with("PATCH /repos/acme/site/pulls/17 "));
    }

    #[test]
    fn map_github_http_error_preserves_422_errors_array_and_classifies_403_rate_limits_retryable() {
        let headers = HeaderMap::new();
        let err_422 = map_github_http_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            &headers,
            r#"{"message":"Validation Failed","errors":[{"resource":"PullRequest","code":"custom","message":"No commits between main and stoke/content"}]}"#,
            &[],
        );
        match &err_422 {
            GitRemoteError::GitHubApi {
                status: Some(422),
                message,
            } => {
                assert!(
                    message.to_ascii_lowercase().contains("no commits between"),
                    "422 errors[] lost: {message}"
                );
            }
            other => panic!("expected GitHubApi 422, got {other:?}"),
        }

        let mut rl_headers = HeaderMap::new();
        rl_headers.insert("x-ratelimit-remaining", "0".parse().unwrap());
        let err_403_rl = map_github_http_error(
            StatusCode::FORBIDDEN,
            &rl_headers,
            r#"{"message":"API rate limit exceeded for installation"}"#,
            &[],
        );
        assert!(err_403_rl.is_retryable(), "403 rate limit must be retryable: {err_403_rl:?}");
        assert!(matches!(
            err_403_rl,
            GitRemoteError::GitHubApi {
                status: Some(429),
                ..
            }
        ));

        let err_403_auth = map_github_http_error(
            StatusCode::FORBIDDEN,
            &HeaderMap::new(),
            r#"{"message":"Resource not accessible by integration"}"#,
            &[],
        );
        assert!(matches!(err_403_auth, GitRemoteError::AuthFailed { .. }));
        assert!(!err_403_auth.is_retryable());
    }

    #[test]
    fn path_encoding_and_oid_validation_reject_traversal_and_malformed_segments() {
        assert_eq!(
            percent_encode_path_segments("content/articles/my file#1.md").unwrap(),
            "content/articles/my%20file%231.md"
        );
        for bad_path in [
            "",
            "../.env",
            "content/../.env",
            "content/./a.md",
            "content//a.md",
            "content\\a.md",
            "content/a\nb.md",
        ] {
            assert!(
                percent_encode_path_segments(bad_path).is_err(),
                "expected path segment rejection for {bad_path:?}"
            );
        }

        let prod_client =
            GitHubClient::new(Some("https://api.github.com")).expect("prod client");
        assert!(
            prod_client
                .validate_oid_segment("commit", "0123456789abcdef0123456789abcdef01234567")
                .is_ok()
        );
        for bad_oid in ["../pulls", "abc/def", "short", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"]
        {
            assert!(
                prod_client.validate_oid_segment("commit", bad_oid).is_err(),
                "expected strict OID rejection in prod mode for {bad_oid:?}"
            );
        }
    }

    #[tokio::test]
    async fn get_content_object_type_handles_over_1mib_base64_json_and_array_dirs() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let large_base64 = "A".repeat(1_250_000); // > 1 MiB JSON response (e.g. ~900 KiB file)
        let large_json = format!(r#"{{"type":"file","encoding":"base64","content":"{large_base64}"}}"#);
        let dir_array_json = r#"[{"type":"file","name":"child.md"}]"#.to_owned();

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("large.png") {
                    &large_json
                } else {
                    &dir_array_json
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let client = GitHubClient::for_loopback_test(&format!("http://{addr}")).expect("test client");
        let repo = GitHubRepoSlug {
            owner: "acme".to_owned(),
            repo: "site".to_owned(),
        };
        assert_eq!(
            client
                .get_content_object_type_at_ref("ghp_tok", &repo, "content/large.png", "abc123")
                .await
                .expect("must not hit 1 MiB response cap on ~900 KiB base64 object+json"),
            Some("file".to_owned())
        );
        assert_eq!(
            client
                .get_content_object_type_at_ref("ghp_tok", &repo, "content/dir", "abc123")
                .await
                .expect("must classify array response as dir"),
            Some("dir".to_owned())
        );
        server.abort();
    }
}
