//! Flat-file Form configuration (`content/forms/{handle}.yaml`) models (`T11.1`, `R11.1 §2.5`).
//!
//! Stores form definitions, Automagic URL settings, limits/schedule, privacy/retention rules,
//! layered anti-spam controls, and Connect notification rules in deterministic Git-friendly
//! YAML 1.2 while strictly forbidding raw secrets/tokens in flat files (`*_env` variable names only).

use std::collections::HashSet;
use std::path::Path;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::fs::SafePath;
use crate::models::{
    MAX_MODEL_YAML_BYTES, ModelError, model_yaml_options, read_capped_bytes_and_meta,
    validate_snake_handle,
};
use crate::schema::{
    Blueprint, BlueprintFieldEntry, BlueprintSection, ConditionExpr, FieldDefinition, FieldType,
    SectionPlacement, ValidationRule,
};

/// Maximum form configuration files loaded per workspace (`R11.1 §2.5`).
pub const MAX_FORMS: usize = 256;

/// Maximum form handle length in ASCII bytes.
pub const MAX_FORM_HANDLE_LEN: usize = 64;

/// Maximum form title length in Unicode scalar characters.
pub const MAX_FORM_TITLE_CHARS: usize = 120;

/// Default mail attachment ceiling per notification rule (10 MiB, strictly below `laravel::mail`'s 25 MiB).
pub const DEFAULT_FORM_MAIL_ATTACHMENT_MAX_MB: u8 = 10;

/// Maximum permitted per-rule mail attachment cap (20 MiB).
pub const MAX_FORM_MAIL_ATTACHMENT_MAX_MB: u8 = 20;

/// Validates a generic uppercase environment variable reference name (`^[A-Z][A-Z0-9_]{1,63}$`).
///
/// Rejects raw secrets, URLs, whitespace, lowercase tokens, or punctuation so credentials can
/// never be accidentally committed inside `content/forms/*.yaml`.
#[must_use]
pub fn is_valid_env_var_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 2 || bytes.len() > 64 {
        return false;
    }
    bytes[0].is_ascii_uppercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

/// Validates a public CAPTCHA site-key env var name (`spam.captcha.site_key_env`).
///
/// Strictly restricts lookup to CAPTCHA site-key prefixes so a form manager can never point
/// `site_key_env` at sensitive server secrets such as `APP_KEY`, `DATABASE_URL`, or API keys.
#[must_use]
pub fn is_valid_captcha_site_key_env(name: &str) -> bool {
    let trimmed = name.trim();
    if !is_valid_env_var_name(trimmed) {
        return false;
    }
    if trimmed.contains("SECRET")
        || trimmed.contains("TOKEN")
        || trimmed.contains("PASSWORD")
        || trimmed.contains("PRIVATE")
        || trimmed.contains("HMAC")
    {
        return false;
    }
    trimmed == "TURNSTILE_SITE_KEY"
        || trimmed.starts_with("TURNSTILE_SITE_KEY_")
        || trimmed == "HCAPTCHA_SITE_KEY"
        || trimmed.starts_with("HCAPTCHA_SITE_KEY_")
        || trimmed == "STOKE_CAPTCHA_SITE_KEY"
        || (trimmed.starts_with("STOKE_CAPTCHA_") && trimmed.ends_with("_SITE_KEY"))
}

/// Validates a CAPTCHA verification secret env var name (`spam.captcha.secret_key_env`).
#[must_use]
pub fn is_valid_captcha_secret_key_env(name: &str) -> bool {
    let trimmed = name.trim();
    if !is_valid_env_var_name(trimmed) {
        return false;
    }
    trimmed == "TURNSTILE_SECRET_KEY"
        || trimmed.starts_with("TURNSTILE_SECRET_KEY_")
        || trimmed == "HCAPTCHA_SECRET_KEY"
        || trimmed.starts_with("HCAPTCHA_SECRET_KEY_")
        || trimmed == "ALTCHA_HMAC_KEY"
        || trimmed.starts_with("ALTCHA_HMAC_KEY_")
        || (trimmed.starts_with("STOKE_CAPTCHA_")
            && (trimmed.ends_with("_SECRET") || trimmed.ends_with("_SECRET_KEY")))
}

/// Validates a Slack incoming webhook env var name (`connect.slack[*].webhook_env`).
#[must_use]
pub fn is_valid_slack_webhook_env(name: &str) -> bool {
    let trimmed = name.trim();
    is_valid_env_var_name(trimmed)
        && (trimmed.starts_with("STOKE_SLACK_") || trimmed.starts_with("SLACK_WEBHOOK_"))
}

/// Validates a form webhook HMAC signing secret env var name (`connect.webhooks[*].secret_env`).
#[must_use]
pub fn is_valid_webhook_secret_env(name: &str) -> bool {
    let trimmed = name.trim();
    is_valid_env_var_name(trimmed)
        && (trimmed.starts_with("STOKE_FORM_") || trimmed.starts_with("STOKE_WEBHOOK_"))
        && (trimmed.ends_with("_SECRET")
            || trimmed.ends_with("_SECRET_KEY")
            || trimmed.ends_with("_SIGNING_SECRET"))
}

/// Validates that an email template path is safe, relative, and uses an HTML-auto-escaped
/// extension (`.html`, `.htm`, `.jinja`, `.jinja2`, `.j2`) so `text/html` mail bodies can never
/// render unescaped `.txt` or `.json` templates.
#[must_use]
pub fn is_allowed_email_template_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
    {
        return false;
    }
    let ext = Path::new(trimmed)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some("html" | "htm" | "jinja" | "jinja2" | "j2")
    )
}

/// Save-time SSRF validation for form Connect webhook URLs shared across Control Panel and MCP.
///
/// Rejects non-HTTP(S) schemes, embedded credentials, control characters, port `0`, local/internal
/// hostnames (`localhost`, `.localhost`, `.local`, `.internal`), and any IP literal blocked by
/// [`crate::net::is_blocked_ip`].
pub fn validate_form_webhook_url_ssrf(raw: &str, allow_loopback: bool) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("webhook URL must be a valid http(s):// URL without control characters".to_owned());
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| "webhook URL must be a valid http(s):// URL".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("webhook URL must use http:// or https://".to_owned());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("webhook URL must not include embedded credentials".to_owned());
    }
    if parsed.port() == Some(0) {
        return Err("webhook URL cannot target port 0".to_owned());
    }
    let Some(host) = parsed.host() else {
        return Err("webhook URL must include a host".to_owned());
    };
    match host {
        url::Host::Ipv4(v4) => {
            if crate::net::is_blocked_ip(std::net::IpAddr::V4(v4), allow_loopback) {
                return Err(format!("webhook host '{v4}' resolves to a private or reserved IP"));
            }
        }
        url::Host::Ipv6(v6) => {
            if crate::net::is_blocked_ip(std::net::IpAddr::V6(v6), allow_loopback) {
                return Err(format!("webhook host '[{v6}]' resolves to a private or reserved IP"));
            }
        }
        url::Host::Domain(domain) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower.is_empty() {
                return Err("webhook URL host cannot be empty".to_owned());
            }
            if !allow_loopback
                && (lower == "localhost"
                    || lower.ends_with(".localhost")
                    || lower.ends_with(".local")
                    || lower.ends_with(".internal"))
            {
                return Err(format!(
                    "webhook host '{domain}' targets a local or internal domain"
                ));
            }
        }
    }
    Ok(())
}

/// Validates a form's Automagic standalone redirect target (relative `/path` or `http(s)://...`).
#[must_use]
pub fn is_valid_redirect_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) || trimmed.contains('\\') {
        return false;
    }
    if trimmed.starts_with('/') {
        return !trimmed.starts_with("//");
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https") && parsed.has_host()
}

fn is_valid_hex_accent(raw: &str) -> bool {
    let Some(hex) = raw.strip_prefix('#') else {
        return false;
    };
    (hex.len() == 3 || hex.len() == 6) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn has_header_control_chars(s: &str) -> bool {
    s.chars().any(char::is_control)
}

const fn default_true() -> bool {
    true
}

fn default_submit_label() -> String {
    "Submit".to_owned()
}

fn default_honeypot_field() -> String {
    "_hp_website".to_owned()
}

const fn default_min_fill_seconds() -> u32 {
    2
}

const fn default_rate_limit_max() -> u32 {
    5
}

const fn default_rate_limit_window_minutes() -> u32 {
    10
}

const fn default_retention_days() -> Option<u32> {
    Some(90)
}

const fn default_spam_retention_days() -> u32 {
    30
}

const fn default_max_attachment_mb() -> u8 {
    DEFAULT_FORM_MAIL_ATTACHMENT_MAX_MB
}

const fn default_webhook_timeout_ms() -> u64 {
    10_000
}

/// Submission cap window mode for a form (`limits.cap_mode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormCapMode {
    /// No submission cap.
    #[default]
    Unlimited,
    /// Total lifetime non-spam submissions across the form.
    Total,
    /// Non-spam submissions within the current UTC calendar day.
    Daily,
    /// Non-spam submissions within the current ISO week (Monday 00:00 UTC).
    Weekly,
    /// Non-spam submissions within the current UTC calendar month.
    Monthly,
    /// Total non-spam submissions per linked `entry_id` (requires `entry_scoped: true`).
    PerEntry,
}

impl FormCapMode {
    /// Canonical snake_case wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unlimited => "unlimited",
            Self::Total => "total",
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
            Self::PerEntry => "per_entry",
        }
    }
}

/// Runtime lifecycle availability derived from schedule and submission cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormRuntimeStatus {
    /// Accepting submissions.
    Open,
    /// `limits.opens_at` is in the future.
    Scheduled,
    /// `limits.closes_at` has passed.
    Closed,
    /// Active cap count reached or exceeded.
    LimitReached,
}

impl FormRuntimeStatus {
    /// Canonical snake_case wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Scheduled => "scheduled",
            Self::Closed => "closed",
            Self::LimitReached => "limit_reached",
        }
    }
}

/// Visitor IP address privacy mode for stored submissions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpStorageMode {
    /// Store no IP address or hash.
    None,
    /// Store a keyed SHA-256 hash prefix (default privacy-preserving mode).
    #[default]
    Hashed,
    /// Store the client IP address verbatim.
    Full,
}

/// Pluggable anti-spam CAPTCHA provider (`spam.captcha.provider`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptchaProvider {
    /// No CAPTCHA challenge.
    #[default]
    None,
    /// Cloudflare Turnstile (`cf-turnstile-response`).
    Turnstile,
    /// hCaptcha (`h-captcha-response`).
    Hcaptcha,
    /// Self-hosted SHA-256 Proof-of-Work Altcha challenge (zero third-party network calls).
    Altcha,
}

impl CaptchaProvider {
    /// Canonical snake_case wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Turnstile => "turnstile",
            Self::Hcaptcha => "hcaptcha",
            Self::Altcha => "altcha",
        }
    }
}

/// Email body rendering mode for a Connect email notification rule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmailBodyMode {
    /// Clean built-in HTML + plain-text summary table of all submitted fields.
    #[default]
    Summary,
    /// Custom Markdown template with `{field}` token interpolation.
    Markdown,
    /// MiniJinja template file under `templates/` (e.g., `emails/contact_admin.html`).
    Template,
}

/// Automagic standalone public URL settings (`/f/{handle}` / `/{site_prefix}/f/{handle}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomagicConfig {
    /// Expose this form at `/f/{handle}` without requiring a custom page entry or template.
    #[serde(default)]
    pub enabled: bool,
    /// Optional page heading override (defaults to `form.title`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional introductory sentence displayed above the form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intro: Option<String>,
    /// Optional thank-you state heading shown after successful submission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thank_you_title: Option<String>,
    /// Optional thank-you state body message shown after successful submission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thank_you_message: Option<String>,
    /// Optional redirect URL after successful submission (overrides inline thank-you state).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_url: Option<String>,
    /// Optional message shown when the form is scheduled, closed, or past its submission cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_message: Option<String>,
    /// Emit `<meta name="robots" content="noindex, nofollow">` + `X-Robots-Tag: noindex` (default `true`).
    #[serde(default = "default_true")]
    pub noindex: bool,
    /// Optional hex accent color override (`#RGB` or `#RRGGBB`) for the standalone page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand_accent: Option<String>,
    /// Optional MiniJinja template override relative to `templates/` (default `forms/automagic.html`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
}

impl Default for AutomagicConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            title: None,
            intro: None,
            thank_you_title: None,
            thank_you_message: None,
            redirect_url: None,
            closed_message: None,
            noindex: true,
            brand_accent: None,
            template: None,
        }
    }
}

/// Submission caps and open/close schedule window (`limits`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormLimits {
    /// Cap window mode (`unlimited`, `total`, `daily`, `weekly`, `monthly`, `per_entry`).
    #[serde(default)]
    pub cap_mode: FormCapMode,
    /// Maximum allowed non-spam submissions when `cap_mode != unlimited`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_count: Option<u64>,
    /// Optional UTC timestamp before which the form is `scheduled` and closed to submissions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opens_at: Option<DateTime<Utc>>,
    /// Optional UTC timestamp after which the form is `closed` to submissions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closes_at: Option<DateTime<Utc>>,
    /// Optional custom message displayed when `cap_count` has been reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_reached_message: Option<String>,
}

/// Retention and visitor IP privacy controls (`privacy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrivacyConfig {
    /// Auto-delete stored non-spam submissions after N days (`None` retains indefinitely).
    #[serde(default = "default_retention_days")]
    pub retention_days: Option<u32>,
    /// Auto-delete quarantined spam submissions after N days (default `30`).
    #[serde(default = "default_spam_retention_days")]
    pub spam_retention_days: u32,
    /// Visitor IP storage mode (`none`, `hashed`, `full`).
    #[serde(default)]
    pub ip_storage: IpStorageMode,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        Self {
            retention_days: default_retention_days(),
            spam_retention_days: default_spam_retention_days(),
            ip_storage: IpStorageMode::Hashed,
        }
    }
}

/// Pluggable CAPTCHA configuration (`spam.captcha`). Stores `.env` variable names ONLY.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptchaConfig {
    /// Active CAPTCHA provider (`none`, `turnstile`, `hcaptcha`, `altcha`).
    #[serde(default)]
    pub provider: CaptchaProvider,
    /// `.env` variable name holding the public site key (e.g. `TURNSTILE_SITE_KEY`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_key_env: Option<String>,
    /// `.env` variable name holding the server verification secret (e.g. `TURNSTILE_SECRET_KEY`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key_env: Option<String>,
    /// When `true`, failed CAPTCHA verifications are quarantined into the Spam tab instead of rejected with 422.
    #[serde(default)]
    pub quarantine_on_failure: bool,
}

/// Layered anti-spam controls (`spam`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpamConfig {
    /// Enable hidden honeypot trap field (default `true`).
    #[serde(default = "default_true")]
    pub honeypot_enabled: bool,
    /// Field name rendered for the honeypot trap (default `_hp_website`).
    #[serde(default = "default_honeypot_field")]
    pub honeypot_field: String,
    /// Return a fake success response when a bot fills the honeypot (default `true`).
    #[serde(default = "default_true")]
    pub honeypot_silent_success: bool,
    /// Minimum seconds elapsed between signed token issuance and submission (default `2`, `0` disables).
    #[serde(default = "default_min_fill_seconds")]
    pub min_fill_seconds: u32,
    /// Maximum submissions allowed per IP network (IPv4 exact / IPv6 `/64`) per window (`0` disables).
    #[serde(default = "default_rate_limit_max")]
    pub rate_limit_max: u32,
    /// Rate-limit sliding window duration in minutes (default `10`).
    #[serde(default = "default_rate_limit_window_minutes")]
    pub rate_limit_window_minutes: u32,
    /// Case-insensitive spam keywords that quarantine submissions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_keywords: Vec<String>,
    /// Blocked email addresses or `*@domain.tld` wildcard patterns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_emails: Vec<String>,
    /// Blocked IP addresses or CIDR ranges.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_ips: Vec<String>,
    /// Pluggable Turnstile / hCaptcha / Altcha verification settings.
    #[serde(default)]
    pub captcha: CaptchaConfig,
}

impl Default for SpamConfig {
    fn default() -> Self {
        Self {
            honeypot_enabled: true,
            honeypot_field: default_honeypot_field(),
            honeypot_silent_success: true,
            min_fill_seconds: default_min_fill_seconds(),
            rate_limit_max: default_rate_limit_max(),
            rate_limit_window_minutes: default_rate_limit_window_minutes(),
            blocked_keywords: Vec::new(),
            blocked_emails: Vec::new(),
            blocked_ips: Vec::new(),
            captcha: CaptchaConfig::default(),
        }
    }
}

/// Conditional email notification or visitor auto-responder rule (`connect.emails[]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormEmailRule {
    /// Stable rule handle (`^[a-z0-9_]+$`) used for delivery logs and idempotency keys.
    pub id: String,
    /// Human-readable rule label shown in the Connect tab and delivery receipts.
    pub name: String,
    /// Whether this email rule is active.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Recipient addresses or `{field}` interpolation tokens (e.g. `["editorial@fieldnotes.dev"]` or `["{email}"]`).
    #[serde(default)]
    pub to: Vec<String>,
    /// Optional CC addresses or `{field}` tokens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cc: Vec<String>,
    /// Optional BCC addresses or `{field}` tokens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bcc: Vec<String>,
    /// Optional Reply-To address or `{field}` token (e.g. `"{email}"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// Subject line supporting `{field}` token interpolation.
    pub subject: String,
    /// Rendering mode (`summary`, `markdown`, `template`).
    #[serde(default)]
    pub body_mode: EmailBodyMode,
    /// Markdown body content when `body_mode == markdown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown_body: Option<String>,
    /// MiniJinja template path under `templates/` when `body_mode == template`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// Whether to attach uploaded files from this submission.
    #[serde(default)]
    pub attach_files: bool,
    /// Maximum combined attachment size in MiB for this email (`1..=20`, default `10`).
    #[serde(default = "default_max_attachment_mb")]
    pub max_attachment_mb: u8,
    /// Optional named mailer override (e.g., `"smtp"`, `"resend"`, `"ses"`, `"log"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailer: Option<String>,
    /// Optional condition governing whether this email fires for a given submission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_when: Option<ConditionExpr>,
}

/// Conditional Slack notification rule (`connect.slack[]`). Never stores raw webhook URLs or tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormSlackRule {
    /// Stable rule handle (`^[a-z0-9_]+$`).
    pub id: String,
    /// Human-readable rule label.
    pub name: String,
    /// Whether this Slack rule is active.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Display channel label or Slack channel ID (`#editorial-inbox` or `C01234567`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// `.env` variable name holding the incoming Slack webhook URL (e.g. `STOKE_SLACK_EDITORIAL_WEBHOOK`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_env: Option<String>,
    /// Optional custom summary text supporting `{field}` interpolation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Include submitted fields as Block Kit fields (default `true`).
    #[serde(default = "default_true")]
    pub include_fields: bool,
    /// Optional condition governing whether this Slack notification fires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_when: Option<ConditionExpr>,
}

/// Conditional form-scoped outgoing webhook rule (`connect.webhooks[]`). Never stores raw signing secrets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormWebhookRule {
    /// Stable rule handle (`^[a-z0-9_]+$`).
    pub id: String,
    /// Human-readable rule label.
    pub name: String,
    /// Whether this webhook rule is active.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Target `http://` or `https://` endpoint URL (SSRF-validated at delivery time).
    pub url: String,
    /// Optional `.env` variable name holding the HMAC-SHA256 signing secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_env: Option<String>,
    /// Per-request delivery timeout in milliseconds (`100..=30000`, default `10000`).
    #[serde(default = "default_webhook_timeout_ms")]
    pub timeout_ms: u64,
    /// Optional condition governing whether this webhook fires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_when: Option<ConditionExpr>,
}

/// Centralized notification and integration rules (`connect`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectConfig {
    /// Conditional email notification & auto-responder rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emails: Vec<FormEmailRule>,
    /// Conditional Slack Block Kit notification rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slack: Vec<FormSlackRule>,
    /// Conditional form-scoped HMAC webhook rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub webhooks: Vec<FormWebhookRule>,
}

/// Canonical flat-file Form configuration loaded from `content/forms/{handle}.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormConfig {
    /// Unique form handle (`^[a-z0-9_]+$`). Derived from filename stem when omitted in YAML.
    #[serde(default)]
    pub handle: String,
    /// Human-readable display title shown in the Control Panel and Automagic page.
    pub title: String,
    /// Optional description for editors and AI agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Blueprint key governing this form's fields (defaults to `"forms/<handle>"`).
    #[serde(default)]
    pub blueprint: String,
    /// Persist visitor submissions in SQL (`false` enables zero-storage pass-through mode).
    #[serde(default = "default_true")]
    pub store: bool,
    /// Bind each submission to a signed `entry_id` so one form can be reused across many entries.
    #[serde(default)]
    pub entry_scoped: bool,
    /// Require an authenticated Control Panel / site session to view and submit this form.
    #[serde(default)]
    pub require_login: bool,
    /// Default submit button label rendered by `{{ form(...) }}` and Automagic pages.
    #[serde(default = "default_submit_label")]
    pub submit_label: String,
    /// Preferred Blueprint field handles displayed as columns in the CP Submissions inbox table.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<String>,
    /// Automagic standalone URL (`/f/{handle}`) settings.
    #[serde(default)]
    pub automagic: AutomagicConfig,
    /// Submission caps and open/close schedule.
    #[serde(default)]
    pub limits: FormLimits,
    /// Retention and IP privacy policy.
    #[serde(default)]
    pub privacy: PrivacyConfig,
    /// Layered anti-spam configuration.
    #[serde(default)]
    pub spam: SpamConfig,
    /// Email, Slack, and webhook notification rules.
    #[serde(default)]
    pub connect: ConnectConfig,
}

impl FormConfig {
    /// Creates a minimal valid [`FormConfig`] with sensible defaults.
    #[must_use]
    pub fn new(handle: impl Into<String>, title: impl Into<String>) -> Self {
        let handle = handle.into();
        let blueprint = format!("forms/{handle}");
        Self {
            handle,
            title: title.into(),
            description: None,
            blueprint,
            store: true,
            entry_scoped: false,
            require_login: false,
            submit_label: default_submit_label(),
            columns: Vec::new(),
            automagic: AutomagicConfig::default(),
            limits: FormLimits::default(),
            privacy: PrivacyConfig::default(),
            spam: SpamConfig::default(),
            connect: ConnectConfig::default(),
        }
    }

    /// Returns the effective Blueprint registry key (`forms/<handle>` when `blueprint` is empty).
    #[must_use]
    pub fn resolved_blueprint_key(&self) -> String {
        let trimmed = self.blueprint.trim();
        if trimmed.is_empty() {
            format!("forms/{}", self.handle)
        } else {
            trimmed.to_owned()
        }
    }

    /// Returns the canonical Automagic standalone path (`/f/{handle}`, or `/{site_prefix}/f/{handle}`).
    #[must_use]
    pub fn automagic_path(&self, site_prefix: Option<&str>) -> String {
        let handle_slug = self.handle.replace('_', "-");
        match site_prefix
            .map(|s| s.trim_matches('/'))
            .filter(|s| !s.is_empty())
        {
            Some(prefix) => format!("/{prefix}/f/{handle_slug}"),
            None => format!("/f/{handle_slug}"),
        }
    }

    /// Derives the runtime availability status at `now` given the current active submission count.
    #[must_use]
    pub fn runtime_status(&self, now: DateTime<Utc>, active_count: u64) -> FormRuntimeStatus {
        if let Some(opens_at) = self.limits.opens_at
            && now < opens_at
        {
            return FormRuntimeStatus::Scheduled;
        }
        if let Some(closes_at) = self.limits.closes_at
            && now >= closes_at
        {
            return FormRuntimeStatus::Closed;
        }
        if self.limits.cap_mode != FormCapMode::Unlimited
            && let Some(cap) = self.limits.cap_count
            && active_count >= cap
        {
            return FormRuntimeStatus::LimitReached;
        }
        FormRuntimeStatus::Open
    }

    /// Parses and validates a [`FormConfig`] from a YAML 1.2 string.
    ///
    /// Always runs full validation (requiring a valid non-empty `handle`).
    pub fn from_yaml_str(yaml: &str) -> Result<Self, ModelError> {
        let mut cfg = Self::from_yaml_str_with_path(yaml, None)?;
        validate_form_handle(&cfg.handle)?;
        if cfg.blueprint.trim().is_empty() {
            cfg.blueprint = format!("forms/{}", cfg.handle);
        }
        cfg.validate()?;
        Ok(cfg)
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
        let mut cfg: Self = serde_saphyr::from_str_with_options(cleaned, model_yaml_options())
            .map_err(|source| ModelError::YamlParse {
                path: path.map(Path::to_path_buf),
                source: Box::new(source),
            })?;

        if !cfg.handle.is_empty() {
            validate_form_handle(&cfg.handle)?;
            if cfg.blueprint.trim().is_empty() {
                cfg.blueprint = format!("forms/{}", cfg.handle);
            }
            cfg.validate()?;
        }
        Ok(cfg)
    }

    /// Loads `content/forms/{handle}.yaml` safely under `root`.
    pub fn load_from_file(root: &Path, rel_path: &str) -> Result<(Self, String), ModelError> {
        let safe_path = SafePath::resolve(root, rel_path)?;
        let (bytes, _) = read_capped_bytes_and_meta(safe_path.as_path(), MAX_MODEL_YAML_BYTES)?;
        let etag = blake3::hash(&bytes).to_hex().to_string();
        let yaml = String::from_utf8(bytes).map_err(|err| ModelError::Io {
            path: safe_path.as_path().to_path_buf(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
        })?;

        let mut cfg = Self::from_yaml_str_with_path(&yaml, Some(safe_path.as_path()))?;
        let stem = safe_path
            .relative()
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_owned);
        if cfg.handle.is_empty() {
            if let Some(stem) = stem {
                cfg.handle = stem;
            }
        } else if let Some(stem) = stem
            && cfg.handle != stem
        {
            return Err(ModelError::InvalidField {
                field: "handle",
                message: format!(
                    "form handle '{}' does not match filename stem '{}'",
                    cfg.handle, stem
                ),
            });
        }
        validate_form_handle(&cfg.handle)?;
        if cfg.blueprint.trim().is_empty() {
            cfg.blueprint = format!("forms/{}", cfg.handle);
        }
        cfg.validate()?;
        Ok((cfg, etag))
    }

    /// Serializes this [`FormConfig`] into canonical deterministic YAML 1.2 (zero-byte round-trip).
    pub fn to_yaml_string(&self) -> Result<String, ModelError> {
        self.validate()?;
        let mut out = serde_saphyr::to_string_with_options(
            self,
            crate::codec::frontmatter_serializer_options(),
        )
        .map_err(|err| ModelError::InvalidField {
            field: "root",
            message: format!("failed to serialize form config to YAML: {err}"),
        })?;
        if !out.ends_with('\n') {
            out.push('\n');
        }
        Ok(out)
    }

    /// Validates all form invariants, bounds, and `.env` secret-hygiene constraints.
    pub fn validate(&self) -> Result<(), ModelError> {
        validate_form_handle(&self.handle)?;
        let title = self.title.trim();
        if title.is_empty() || title.chars().count() > MAX_FORM_TITLE_CHARS {
            return Err(ModelError::InvalidField {
                field: "title",
                message: format!(
                    "form title must be 1..={MAX_FORM_TITLE_CHARS} characters"
                ),
            });
        }
        if self.submit_label.trim().is_empty() || self.submit_label.chars().count() > 80 {
            return Err(ModelError::InvalidField {
                field: "submit_label",
                message: "submit_label must be 1..=80 characters".to_owned(),
            });
        }
        let bp = self.resolved_blueprint_key();
        let Some(bp_handle) = bp.strip_prefix("forms/") else {
            return Err(ModelError::InvalidField {
                field: "blueprint",
                message: format!(
                    "form blueprint key '{bp}' must live under the 'forms/' namespace"
                ),
            });
        };
        validate_snake_handle("blueprint", bp_handle)?;
        for col in &self.columns {
            validate_snake_handle("column", col)?;
        }

        // Automagic validation
        if let Some(redirect) = self.automagic.redirect_url.as_deref()
            && !is_valid_redirect_url(redirect)
        {
            return Err(ModelError::InvalidField {
                field: "automagic.redirect_url",
                message: "redirect_url must be a safe relative path or http(s):// URL".to_owned(),
            });
        }
        if let Some(accent) = self.automagic.brand_accent.as_deref()
            && !is_valid_hex_accent(accent)
        {
            return Err(ModelError::InvalidField {
                field: "automagic.brand_accent",
                message: format!("invalid hex color '{accent}' (expected #RGB or #RRGGBB)"),
            });
        }
        if let Some(tpl) = self.automagic.template.as_deref()
            && (tpl.trim().is_empty()
                || tpl.starts_with('/')
                || tpl.contains("..")
                || tpl.contains('\\')
                || tpl.chars().any(char::is_control))
        {
            return Err(ModelError::InvalidField {
                field: "automagic.template",
                message: "automagic.template must be a safe relative template path".to_owned(),
            });
        }

        // Limits validation
        if self.limits.cap_mode == FormCapMode::PerEntry && !self.entry_scoped {
            return Err(ModelError::InvalidField {
                field: "limits.cap_mode",
                message: "cap_mode 'per_entry' requires entry_scoped: true".to_owned(),
            });
        }
        if self.limits.cap_mode != FormCapMode::Unlimited {
            match self.limits.cap_count {
                Some(n) if n >= 1 => {}
                _ => {
                    return Err(ModelError::InvalidField {
                        field: "limits.cap_count",
                        message: "cap_count must be >= 1 when cap_mode is not 'unlimited'"
                            .to_owned(),
                    });
                }
            }
        }
        if let (Some(opens), Some(closes)) = (self.limits.opens_at, self.limits.closes_at)
            && closes <= opens
        {
            return Err(ModelError::InvalidField {
                field: "limits.closes_at",
                message: "closes_at must be strictly after opens_at".to_owned(),
            });
        }

        // Privacy validation
        if let Some(days) = self.privacy.retention_days
            && !(1..=3_650).contains(&days)
        {
            return Err(ModelError::InvalidField {
                field: "privacy.retention_days",
                message: "retention_days must be between 1 and 3650 (or null for indefinite)"
                    .to_owned(),
            });
        }
        if !(1..=365).contains(&self.privacy.spam_retention_days) {
            return Err(ModelError::InvalidField {
                field: "privacy.spam_retention_days",
                message: "spam_retention_days must be between 1 and 365".to_owned(),
            });
        }

        // Spam validation
        let hp = &self.spam.honeypot_field;
        let hp_valid = !hp.is_empty()
            && hp.len() <= 64
            && hp
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            && hp
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !hp_valid {
            return Err(ModelError::InvalidField {
                field: "spam.honeypot_field",
                message: "honeypot_field must match ^[a-zA-Z_][a-zA-Z0-9_-]{0,63}$".to_owned(),
            });
        }
        if self.spam.min_fill_seconds > 600 {
            return Err(ModelError::InvalidField {
                field: "spam.min_fill_seconds",
                message: "min_fill_seconds cannot exceed 600 seconds".to_owned(),
            });
        }
        if self.spam.rate_limit_max > 10_000 {
            return Err(ModelError::InvalidField {
                field: "spam.rate_limit_max",
                message: "rate_limit_max cannot exceed 10000".to_owned(),
            });
        }
        if !(1..=1440).contains(&self.spam.rate_limit_window_minutes) {
            return Err(ModelError::InvalidField {
                field: "spam.rate_limit_window_minutes",
                message: "rate_limit_window_minutes must be between 1 and 1440".to_owned(),
            });
        }
        if self.spam.blocked_keywords.len() > 256
            || self.spam.blocked_emails.len() > 256
            || self.spam.blocked_ips.len() > 256
        {
            return Err(ModelError::InvalidField {
                field: "spam.blocked_keywords",
                message: "spam blocklists cannot exceed 256 entries each".to_owned(),
            });
        }
        if let Some(env_name) = self.spam.captcha.site_key_env.as_deref()
            && !is_valid_captcha_site_key_env(env_name)
        {
            return Err(ModelError::InvalidField {
                field: "spam.captcha.site_key_env",
                message: format!(
                    "site_key_env '{env_name}' must be an allowed CAPTCHA site-key env var (TURNSTILE_SITE_KEY*, HCAPTCHA_SITE_KEY*, or STOKE_CAPTCHA_*_SITE_KEY)"
                ),
            });
        }
        if let Some(env_name) = self.spam.captcha.secret_key_env.as_deref()
            && !is_valid_captcha_secret_key_env(env_name)
        {
            return Err(ModelError::InvalidField {
                field: "spam.captcha.secret_key_env",
                message: format!(
                    "secret_key_env '{env_name}' must be an allowed CAPTCHA secret env var (TURNSTILE_SECRET_KEY*, HCAPTCHA_SECRET_KEY*, ALTCHA_HMAC_KEY*, or STOKE_CAPTCHA_*_SECRET[_KEY])"
                ),
            });
        }

        // Connect rules validation
        let mut email_ids = HashSet::new();
        for rule in &self.connect.emails {
            validate_snake_handle("email rule", &rule.id)?;
            if rule.id.len() > MAX_FORM_HANDLE_LEN {
                return Err(ModelError::InvalidField {
                    field: "connect.emails.id",
                    message: format!("email rule id '{}' exceeds {MAX_FORM_HANDLE_LEN} characters", rule.id),
                });
            }
            if !email_ids.insert(rule.id.as_str()) {
                return Err(ModelError::InvalidField {
                    field: "connect.emails",
                    message: format!("duplicate email rule id '{}'", rule.id),
                });
            }
            if rule.name.trim().is_empty() || rule.name.chars().count() > MAX_FORM_TITLE_CHARS {
                return Err(ModelError::InvalidField {
                    field: "connect.emails.name",
                    message: format!(
                        "email rule '{}' name must be 1..={MAX_FORM_TITLE_CHARS} characters",
                        rule.id
                    ),
                });
            }
            if rule.to.is_empty() {
                return Err(ModelError::InvalidField {
                    field: "connect.emails.to",
                    message: format!("email rule '{}' requires at least one recipient", rule.id),
                });
            }
            for addr in rule.to.iter().chain(rule.cc.iter()).chain(rule.bcc.iter()) {
                if addr.trim().is_empty() || has_header_control_chars(addr) {
                    return Err(ModelError::InvalidField {
                        field: "connect.emails.to",
                        message: format!(
                            "email rule '{}' contains an invalid recipient address",
                            rule.id
                        ),
                    });
                }
            }
            if let Some(reply_to) = rule.reply_to.as_deref()
                && (reply_to.trim().is_empty() || has_header_control_chars(reply_to))
            {
                return Err(ModelError::InvalidField {
                    field: "connect.emails.reply_to",
                    message: format!("email rule '{}' contains an invalid reply_to", rule.id),
                });
            }
            if rule.subject.trim().is_empty() || has_header_control_chars(&rule.subject) {
                return Err(ModelError::InvalidField {
                    field: "connect.emails.subject",
                    message: format!(
                        "email rule '{}' subject must be non-empty without line breaks or control characters",
                        rule.id
                    ),
                });
            }
            if !(1..=MAX_FORM_MAIL_ATTACHMENT_MAX_MB).contains(&rule.max_attachment_mb) {
                return Err(ModelError::InvalidField {
                    field: "connect.emails.max_attachment_mb",
                    message: format!(
                        "max_attachment_mb must be between 1 and {MAX_FORM_MAIL_ATTACHMENT_MAX_MB}"
                    ),
                });
            }
            if let Some(tpl) = rule.template.as_deref()
                && !is_allowed_email_template_path(tpl)
            {
                return Err(ModelError::InvalidField {
                    field: "connect.emails.template",
                    message: format!(
                        "email rule '{}' template must be a safe relative HTML template path (.html, .htm, .jinja, .jinja2, .j2)",
                        rule.id
                    ),
                });
            }
            if rule.body_mode == EmailBodyMode::Template && rule.template.is_none() {
                return Err(ModelError::InvalidField {
                    field: "connect.emails.template",
                    message: format!(
                        "email rule '{}' with body_mode 'template' requires a safe relative template path",
                        rule.id
                    ),
                });
            }
        }

        let mut slack_ids = HashSet::new();
        for rule in &self.connect.slack {
            validate_snake_handle("slack rule", &rule.id)?;
            if rule.id.len() > MAX_FORM_HANDLE_LEN {
                return Err(ModelError::InvalidField {
                    field: "connect.slack.id",
                    message: format!("slack rule id '{}' exceeds {MAX_FORM_HANDLE_LEN} characters", rule.id),
                });
            }
            if !slack_ids.insert(rule.id.as_str()) {
                return Err(ModelError::InvalidField {
                    field: "connect.slack",
                    message: format!("duplicate slack rule id '{}'", rule.id),
                });
            }
            if rule.name.trim().is_empty() || rule.name.chars().count() > MAX_FORM_TITLE_CHARS {
                return Err(ModelError::InvalidField {
                    field: "connect.slack.name",
                    message: format!(
                        "slack rule '{}' name must be 1..={MAX_FORM_TITLE_CHARS} characters",
                        rule.id
                    ),
                });
            }
            if rule.webhook_env.is_none()
                && rule.channel.as_deref().is_none_or(|c| c.trim().is_empty())
            {
                return Err(ModelError::InvalidField {
                    field: "connect.slack",
                    message: format!(
                        "slack rule '{}' requires either 'webhook_env' or 'channel'",
                        rule.id
                    ),
                });
            }
            if let Some(ch) = rule.channel.as_deref()
                && has_header_control_chars(ch)
            {
                return Err(ModelError::InvalidField {
                    field: "connect.slack.channel",
                    message: format!(
                        "slack rule '{}' channel cannot contain control characters",
                        rule.id
                    ),
                });
            }
            if let Some(env_name) = rule.webhook_env.as_deref()
                && !is_valid_slack_webhook_env(env_name)
            {
                return Err(ModelError::InvalidField {
                    field: "connect.slack.webhook_env",
                    message: format!(
                        "webhook_env '{env_name}' must be an allowed Slack webhook env var (STOKE_SLACK_* or SLACK_WEBHOOK_*)"
                    ),
                });
            }
        }

        let mut webhook_ids = HashSet::new();
        for rule in &self.connect.webhooks {
            validate_snake_handle("webhook rule", &rule.id)?;
            if rule.id.len() > MAX_FORM_HANDLE_LEN {
                return Err(ModelError::InvalidField {
                    field: "connect.webhooks.id",
                    message: format!("webhook rule id '{}' exceeds {MAX_FORM_HANDLE_LEN} characters", rule.id),
                });
            }
            if !webhook_ids.insert(rule.id.as_str()) {
                return Err(ModelError::InvalidField {
                    field: "connect.webhooks",
                    message: format!("duplicate webhook rule id '{}'", rule.id),
                });
            }
            if rule.name.trim().is_empty() || rule.name.chars().count() > MAX_FORM_TITLE_CHARS {
                return Err(ModelError::InvalidField {
                    field: "connect.webhooks.name",
                    message: format!(
                        "webhook rule '{}' name must be 1..={MAX_FORM_TITLE_CHARS} characters",
                        rule.id
                    ),
                });
            }
            if has_header_control_chars(&rule.url) {
                return Err(ModelError::InvalidField {
                    field: "connect.webhooks.url",
                    message: format!(
                        "webhook rule '{}' URL cannot contain control characters",
                        rule.id
                    ),
                });
            }
            let Ok(parsed) = url::Url::parse(rule.url.trim()) else {
                return Err(ModelError::InvalidField {
                    field: "connect.webhooks.url",
                    message: format!("webhook rule '{}' has an invalid URL", rule.id),
                });
            };
            if !matches!(parsed.scheme(), "http" | "https")
                || !parsed.has_host()
                || !parsed.username().is_empty()
                || parsed.password().is_some()
                || parsed.port() == Some(0)
            {
                return Err(ModelError::InvalidField {
                    field: "connect.webhooks.url",
                    message: format!(
                        "webhook rule '{}' URL must use http(s):// without embedded credentials or port 0",
                        rule.id
                    ),
                });
            }
            if let Some(env_name) = rule.secret_env.as_deref()
                && !is_valid_webhook_secret_env(env_name)
            {
                return Err(ModelError::InvalidField {
                    field: "connect.webhooks.secret_env",
                    message: format!(
                        "secret_env '{env_name}' must be an allowed webhook secret env var (STOKE_FORM_*_SECRET[_KEY] or STOKE_WEBHOOK_*_SECRET[_KEY])"
                    ),
                });
            }
            if !(100..=30_000).contains(&rule.timeout_ms) {
                return Err(ModelError::InvalidField {
                    field: "connect.webhooks.timeout_ms",
                    message: "webhook timeout_ms must be between 100 and 30000".to_owned(),
                });
            }
        }

        Ok(())
    }
}

/// Validates a form handle (`^[a-z0-9][a-z0-9_]{0,63}$`, rejecting reserved handles like `_ephemeral`, `new`, `token`).
pub fn validate_form_handle(handle: &str) -> Result<(), ModelError> {
    if handle.len() > MAX_FORM_HANDLE_LEN
        || handle.starts_with('_')
        || matches!(handle, "_ephemeral" | "new" | "token")
    {
        return Err(ModelError::InvalidHandle {
            kind: "form",
            value: handle.to_owned(),
        });
    }
    validate_snake_handle("form", handle)
}

/// Built-in starter templates selectable when creating a new form (`F3` dialog & MCP).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormStarterPreset {
    /// Blank form with a single placeholder field section.
    Blank,
    /// Contact inquiry form (`name`, `email`, `topic`, `message`, `consent`).
    #[default]
    Contact,
    /// Entry-scoped event RSVP (`name`, `email`, `guests`, `dietary_notes`, `consent`).
    EventRsvp,
    /// Minimal newsletter signup (`email`, `name`, `consent`).
    NewsletterSignup,
}

impl FormStarterPreset {
    /// Builds a matching `(FormConfig, Blueprint)` pair for this starter preset.
    #[must_use]
    pub fn scaffold(
        self,
        handle: &str,
        title: &str,
        store: bool,
    ) -> (FormConfig, Blueprint) {
        let mut cfg = FormConfig::new(handle, title);
        cfg.store = store;

        let fields: Vec<BlueprintFieldEntry> = match self {
            Self::Blank => Vec::new(),
            Self::Contact => {
                cfg.submit_label = "Send message".to_owned();
                cfg.columns = vec![
                    "name".to_owned(),
                    "email".to_owned(),
                    "topic".to_owned(),
                    "message".to_owned(),
                ];
                cfg.automagic.enabled = true;
                cfg.automagic.title = Some(title.to_owned());
                cfg.automagic.intro = Some(
                    "Have a question, pitch, or partnership inquiry? Drop us a note below."
                        .to_owned(),
                );
                cfg.automagic.thank_you_title = Some("Message received".to_owned());
                cfg.automagic.thank_you_message = Some(
                    "Thanks for writing in. We'll follow up as soon as we can.".to_owned(),
                );
                vec![
                    BlueprintFieldEntry::Inline(FieldDefinition {
                        handle: "name".to_owned(),
                        display: "Name".to_owned(),
                        field_type: FieldType::Text,
                        instructions: None,
                        required: true,
                        localizable: false,
                        width: 50,
                        default: None,
                        validate: vec![ValidationRule::MaxLength { value: 120 }],
                        show_when: None,
                        hide_when: None,
                        config: IndexMap::from([
                            ("input_type".to_owned(), json!("text")),
                            ("placeholder".to_owned(), json!("Your name")),
                            ("autocomplete".to_owned(), json!("name")),
                        ]),
                    }),
                    BlueprintFieldEntry::Inline(FieldDefinition {
                        handle: "email".to_owned(),
                        display: "Email".to_owned(),
                        field_type: FieldType::Text,
                        instructions: None,
                        required: true,
                        localizable: false,
                        width: 50,
                        default: None,
                        validate: vec![ValidationRule::Email],
                        show_when: None,
                        hide_when: None,
                        config: IndexMap::from([
                            ("input_type".to_owned(), json!("email")),
                            ("placeholder".to_owned(), json!("you@example.com")),
                            ("autocomplete".to_owned(), json!("email")),
                        ]),
                    }),
                    BlueprintFieldEntry::Inline(FieldDefinition {
                        handle: "topic".to_owned(),
                        display: "Topic".to_owned(),
                        field_type: FieldType::Select,
                        instructions: None,
                        required: true,
                        localizable: false,
                        width: 100,
                        default: None,
                        validate: vec![],
                        show_when: None,
                        hide_when: None,
                        config: IndexMap::from([
                            ("display".to_owned(), json!("radio")),
                            (
                                "options".to_owned(),
                                json!(["General inquiry", "Partnerships", "Bug report"]),
                            ),
                        ]),
                    }),
                    BlueprintFieldEntry::Inline(FieldDefinition {
                        handle: "message".to_owned(),
                        display: "Message".to_owned(),
                        field_type: FieldType::Textarea,
                        instructions: None,
                        required: true,
                        localizable: false,
                        width: 100,
                        default: None,
                        validate: vec![
                            ValidationRule::MinLength { value: 10 },
                            ValidationRule::MaxLength { value: 5000 },
                        ],
                        show_when: None,
                        hide_when: None,
                        config: IndexMap::from([
                            ("rows".to_owned(), json!(5)),
                            ("placeholder".to_owned(), json!("How can we help?")),
                        ]),
                    }),
                    BlueprintFieldEntry::Inline(FieldDefinition {
                        handle: "consent".to_owned(),
                        display: "Privacy consent".to_owned(),
                        field_type: FieldType::Toggle,
                        instructions: Some(
                            "I agree to let this site use my message to reply to my inquiry."
                                .to_owned(),
                        ),
                        required: true,
                        localizable: false,
                        width: 100,
                        default: None,
                        validate: vec![ValidationRule::Accepted],
                        show_when: None,
                        hide_when: None,
                        config: IndexMap::from([("display".to_owned(), json!("consent"))]),
                    }),
                ]
            }
            Self::EventRsvp => {
                cfg.entry_scoped = true;
                cfg.submit_label = "Confirm RSVP".to_owned();
                cfg.columns = vec![
                    "name".to_owned(),
                    "email".to_owned(),
                    "guests".to_owned(),
                ];
                vec![
                    BlueprintFieldEntry::Inline(FieldDefinition {
                        handle: "name".to_owned(),
                        display: "Full name".to_owned(),
                        field_type: FieldType::Text,
                        instructions: None,
                        required: true,
                        localizable: false,
                        width: 50,
                        default: None,
                        validate: vec![ValidationRule::MaxLength { value: 120 }],
                        show_when: None,
                        hide_when: None,
                        config: IndexMap::from([("input_type".to_owned(), json!("text"))]),
                    }),
                    BlueprintFieldEntry::Inline(FieldDefinition {
                        handle: "email".to_owned(),
                        display: "Email".to_owned(),
                        field_type: FieldType::Text,
                        instructions: None,
                        required: true,
                        localizable: false,
                        width: 50,
                        default: None,
                        validate: vec![ValidationRule::Email],
                        show_when: None,
                        hide_when: None,
                        config: IndexMap::from([("input_type".to_owned(), json!("email"))]),
                    }),
                    BlueprintFieldEntry::Inline(FieldDefinition {
                        handle: "guests".to_owned(),
                        display: "Number of guests".to_owned(),
                        field_type: FieldType::Number,
                        instructions: None,
                        required: true,
                        localizable: false,
                        width: 50,
                        default: Some(crate::schema::FieldValue::Integer(1)),
                        validate: vec![
                            ValidationRule::Min { value: 1.0 },
                            ValidationRule::Max { value: 10.0 },
                        ],
                        show_when: None,
                        hide_when: None,
                        config: IndexMap::from([
                            ("integer".to_owned(), json!(true)),
                            ("display".to_owned(), json!("counter")),
                        ]),
                    }),
                    BlueprintFieldEntry::Inline(FieldDefinition {
                        handle: "notes".to_owned(),
                        display: "Dietary or accessibility notes".to_owned(),
                        field_type: FieldType::Textarea,
                        instructions: None,
                        required: false,
                        localizable: false,
                        width: 100,
                        default: None,
                        validate: vec![ValidationRule::MaxLength { value: 1000 }],
                        show_when: None,
                        hide_when: None,
                        config: IndexMap::from([("rows".to_owned(), json!(3))]),
                    }),
                ]
            }
            Self::NewsletterSignup => {
                cfg.submit_label = "Subscribe".to_owned();
                cfg.columns = vec!["email".to_owned(), "name".to_owned()];
                vec![
                    BlueprintFieldEntry::Inline(FieldDefinition {
                        handle: "email".to_owned(),
                        display: "Email address".to_owned(),
                        field_type: FieldType::Text,
                        instructions: None,
                        required: true,
                        localizable: false,
                        width: 100,
                        default: None,
                        validate: vec![ValidationRule::Email],
                        show_when: None,
                        hide_when: None,
                        config: IndexMap::from([
                            ("input_type".to_owned(), json!("email")),
                            ("placeholder".to_owned(), json!("you@example.com")),
                        ]),
                    }),
                    BlueprintFieldEntry::Inline(FieldDefinition {
                        handle: "name".to_owned(),
                        display: "First name".to_owned(),
                        field_type: FieldType::Text,
                        instructions: None,
                        required: false,
                        localizable: false,
                        width: 100,
                        default: None,
                        validate: vec![ValidationRule::MaxLength { value: 80 }],
                        show_when: None,
                        hide_when: None,
                        config: IndexMap::from([("input_type".to_owned(), json!("text"))]),
                    }),
                    BlueprintFieldEntry::Inline(FieldDefinition {
                        handle: "consent".to_owned(),
                        display: "I'd like to receive occasional email updates.".to_owned(),
                        field_type: FieldType::Toggle,
                        instructions: None,
                        required: true,
                        localizable: false,
                        width: 100,
                        default: None,
                        validate: vec![ValidationRule::Accepted],
                        show_when: None,
                        hide_when: None,
                        config: IndexMap::from([("display".to_owned(), json!("consent"))]),
                    }),
                ]
            }
        };

        let mut sections = IndexMap::new();
        sections.insert(
            "main".to_owned(),
            BlueprintSection {
                display: "Fields".to_owned(),
                placement: SectionPlacement::Main,
                fields,
            },
        );
        let blueprint = Blueprint {
            handle: handle.to_owned(),
            namespace: "forms".to_owned(),
            title: title.to_owned(),
            description: cfg.description.clone(),
            icon: None,
            color: None,
            sections,
        };

        (cfg, blueprint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_config_yaml_round_trip_is_zero_byte_deterministic() {
        let (cfg, _bp) = FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        let yaml1 = cfg.to_yaml_string().expect("serialize yaml");
        let parsed = FormConfig::from_yaml_str(&yaml1).expect("parse yaml");
        assert_eq!(parsed, cfg);
        let yaml2 = parsed.to_yaml_string().expect("re-serialize yaml");
        assert_eq!(yaml1, yaml2, "round-trip YAML must produce zero-byte diff");
    }

    #[test]
    fn raw_secrets_in_env_fields_are_rejected() {
        let mut cfg = FormConfig::new("contact", "Contact");
        cfg.connect.slack.push(FormSlackRule {
            id: "alerts".to_owned(),
            name: "Alerts".to_owned(),
            enabled: true,
            channel: Some("#general".to_owned()),
            webhook_env: Some("https://hooks.slack.com/services/T0/B0/SECRET".to_owned()),
            message: None,
            include_fields: true,
            send_when: None,
        });
        assert!(cfg.validate().is_err(), "raw Slack webhook URL must be rejected");

        cfg.connect.slack[0].webhook_env = Some("STOKE_SLACK_ALERTS_WEBHOOK".to_owned());
        assert!(cfg.validate().is_ok());

        cfg.spam.captcha.provider = CaptchaProvider::Turnstile;
        cfg.spam.captcha.secret_key_env = Some("0x4AAAAAAA_raw_secret".to_owned());
        assert!(cfg.validate().is_err(), "raw captcha secret must be rejected");

        cfg.spam.captcha.secret_key_env = Some("TURNSTILE_SECRET_KEY".to_owned());
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn form_runtime_status_derives_scheduled_closed_and_cap() {
        let now = Utc::now();
        let mut cfg = FormConfig::new("rsvp", "RSVP");
        assert_eq!(cfg.runtime_status(now, 0), FormRuntimeStatus::Open);

        cfg.limits.opens_at = Some(now + chrono::Duration::hours(1));
        assert_eq!(cfg.runtime_status(now, 0), FormRuntimeStatus::Scheduled);

        cfg.limits.opens_at = Some(now - chrono::Duration::hours(2));
        cfg.limits.closes_at = Some(now - chrono::Duration::hours(1));
        assert_eq!(cfg.runtime_status(now, 0), FormRuntimeStatus::Closed);

        cfg.limits.closes_at = Some(now + chrono::Duration::hours(2));
        cfg.limits.cap_mode = FormCapMode::Total;
        cfg.limits.cap_count = Some(10);
        assert_eq!(cfg.runtime_status(now, 9), FormRuntimeStatus::Open);
        assert_eq!(cfg.runtime_status(now, 10), FormRuntimeStatus::LimitReached);
    }
}
