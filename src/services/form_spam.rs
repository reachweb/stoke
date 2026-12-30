//! Stateless HMAC form tokens (`_stoke_form_sig`), signed one-shot PRG flash cookies
//! (`stoke_form_flash`), and the 5-layer Anti-Spam pipeline (`FormSpamGuard`)
//! (`T11.3`, `R11.1 §3 & §4`).

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::str::FromStr as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit as _, Mac as _};
use indexmap::IndexMap;
use laravel::cache;
use laravel::rate_limit::{self, Limit};
use laravel::time::ToSpan;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use sha2::{Digest as _, Sha256};
use stoke_core::models::{
    CaptchaProvider, FormConfig, is_valid_captcha_secret_key_env, is_valid_captcha_site_key_env,
};
use stoke_core::schema::FieldValue;
use stoke_templates::{FormFlashState, FormTokenSigner};
use subtle::ConstantTimeEq as _;
use url::Host;

use crate::services::form_submissions::{SpamReason, field_value_to_plain_text};
use crate::services::webhooks::validate_webhook_url_and_resolve_with_timeout;

type HmacSha256 = Hmac<Sha256>;

/// Cookie name used for one-shot signed PRG form error/old-input/success flashes.
pub const FORM_FLASH_COOKIE_NAME: &str = "stoke_form_flash";

/// Maximum accepted age of a signed `_stoke_form_sig` token (24 hours).
pub const FORM_TOKEN_TTL_SECS: i64 = 86_400;

/// Maximum forward clock skew tolerated on `_stoke_form_sig` tokens (5 seconds).
pub const FORM_TOKEN_FUTURE_SKEW_SECS: i64 = 5;

/// Lifetime of a signed PRG flash cookie in seconds (60 seconds).
pub const FORM_FLASH_TTL_SECS: i64 = 60;

/// Maximum serialized JSON byte size for a PRG flash cookie before truncating `old` values
/// (2,800 bytes JSON -> <= 3,734 base64url + 44 sig + ~90 cookie attrs <= 3,868 < 4,096 browser cap).
pub const MAX_FLASH_JSON_BYTES: usize = 2_800;

/// Hard maximum encoded signed flash cookie value length (leaving headroom for cookie attributes).
const MAX_SIGNED_FLASH_VALUE_BYTES: usize = 3_900;

/// Maximum bytes read from a remote CAPTCHA verification response (64 KiB).
const MAX_CAPTCHA_RESPONSE_BYTES: usize = 64 * 1024;

/// Default Cloudflare Turnstile verification endpoint.
pub const TURNSTILE_VERIFY_URL: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";

/// Default hCaptcha verification endpoint.
pub const HCAPTCHA_VERIFY_URL: &str = "https://api.hcaptcha.com/siteverify";

/// Replay-protection window for Altcha proof-of-work challenges (10 minutes).
const ALTCHA_REPLAY_TTL_SECS: i64 = 600;

/// Default Altcha PoW maxnumber (fast in browser ~30ms, still meaningful cost against floods).
const ALTCHA_MAX_NUMBER: u64 = 25_000;

/// Capacity of the process-local replay fallback cache (evicts earliest-expiring entry when full,
/// never silently failing open).
const LOCAL_REPLAY_CACHE_CAP: usize = 16_384;

// =============================================================================
// Domain-Separated Key Derivation & Stateless HMAC Tokens
// =============================================================================

fn derive_domain_key(master_key: &[u8], info: &[u8]) -> [u8; 32] {
    let mut mac =
        HmacSha256::new_from_slice(master_key).expect("HMAC-SHA256 accepts keys of any length");
    mac.update(info);
    mac.finalize().into_bytes().into()
}

fn sign_domain_payload(master_key: &[u8], domain: &[u8], payload: &[u8]) -> String {
    let key = derive_domain_key(master_key, domain);
    let mut mac = HmacSha256::new_from_slice(&key).expect("32-byte key valid");
    mac.update(payload);
    let sig = mac.finalize().into_bytes();
    format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(payload),
        URL_SAFE_NO_PAD.encode(sig)
    )
}

fn verify_domain_payload(master_key: &[u8], domain: &[u8], token: &str) -> Option<Vec<u8>> {
    if master_key.is_empty() {
        return None;
    }
    let (payload_b64, sig_b64) = token.trim().split_once('.')?;
    if sig_b64.contains('.') {
        return None;
    }
    let payload = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let provided_sig = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
    if provided_sig.len() != 32 {
        return None;
    }
    let key = derive_domain_key(master_key, domain);
    let mut mac = HmacSha256::new_from_slice(&key).expect("32-byte key valid");
    mac.update(&payload);
    let expected = mac.finalize().into_bytes();
    if expected.as_slice().ct_eq(&provided_sig).into() {
        Some(payload)
    } else {
        None
    }
}

/// Verified payload extracted from `_stoke_form_sig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedFormToken {
    pub form_handle: String,
    pub entry_id: Option<String>,
    pub issued_at: i64,
    pub nonce: String,
    pub elapsed_ms: u64,
}

/// Mints a stateless HMAC-SHA256 `_stoke_form_sig` token (`R11.1 §3.1`).
#[must_use]
pub fn sign_form_token(
    master_key: &[u8],
    form_handle: &str,
    entry_id: Option<&str>,
    issued_at: DateTime<Utc>,
) -> Option<String> {
    if master_key.is_empty() {
        return None;
    }
    let mut nonce_bytes = [0u8; 8];
    getrandom::fill(&mut nonce_bytes).ok()?;
    let nonce_hex = hex::encode(nonce_bytes);
    let entry_part = entry_id.map(str::trim).unwrap_or("");
    let ts = issued_at.timestamp();
    let payload = format!("v1|{form_handle}|{entry_part}|{ts}|{nonce_hex}");
    Some(sign_domain_payload(
        master_key,
        b"stoke:form-token:v1",
        payload.as_bytes(),
    ))
}

/// Verifies `_stoke_form_sig` in constant time against `expected_handle` and `now`.
#[must_use]
pub fn verify_form_token(
    master_key: &[u8],
    token: &str,
    expected_handle: &str,
    now: DateTime<Utc>,
) -> Option<VerifiedFormToken> {
    let raw = verify_domain_payload(master_key, b"stoke:form-token:v1", token)?;
    let text = std::str::from_utf8(&raw).ok()?;
    let mut parts = text.split('|');
    let version = parts.next()?;
    let handle = parts.next()?;
    let entry_part = parts.next()?;
    let issued_str = parts.next()?;
    let nonce = parts.next()?;
    if parts.next().is_some() || version != "v1" || handle != expected_handle {
        return None;
    }
    if nonce.len() != 16 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let issued_at = issued_str.parse::<i64>().ok()?;
    let now_ts = now.timestamp();
    if issued_at > now_ts + FORM_TOKEN_FUTURE_SKEW_SECS {
        return None;
    }
    let age_secs = now_ts.saturating_sub(issued_at);
    if age_secs > FORM_TOKEN_TTL_SECS {
        return None;
    }
    let elapsed_ms = u64::try_from(age_secs.max(0))
        .unwrap_or(0)
        .saturating_mul(1000);
    let entry_id = (!entry_part.is_empty()).then(|| entry_part.to_owned());

    Some(VerifiedFormToken {
        form_handle: handle.to_owned(),
        entry_id,
        issued_at,
        nonce: nonce.to_ascii_lowercase(),
        elapsed_ms,
    })
}

/// Inserts a key into a bounded in-memory replay map, returning `false` if already present and
/// unexpired. When full, evicts the earliest-expiring entry (never silently failing open).
fn insert_local_replay_key(
    cache_mutex: &Mutex<HashMap<String, i64>>,
    normalized_key: String,
    now_ts: i64,
    exp_ts: i64,
) -> bool {
    let mut guard = cache_mutex.lock().unwrap_or_else(PoisonError::into_inner);
    guard.retain(|_, exp| *exp > now_ts);
    if guard.contains_key(&normalized_key) {
        return false;
    }
    if guard.len() >= LOCAL_REPLAY_CACHE_CAP
        && let Some(oldest_key) = guard
            .iter()
            .min_by_key(|(_, exp)| **exp)
            .map(|(k, _)| k.clone())
    {
        guard.remove(&oldest_key);
    }
    guard.insert(normalized_key, exp_ts);
    true
}

/// Claims a single-use replay key across distributed `laravel::cache` (falling back to bounded
/// local memory if cache is uninitialized in standalone unit tests). Returns `true` iff this
/// caller is the first to redeem `key`.
async fn claim_single_use_key(
    cache_key: &str,
    ttl_secs: i64,
    now_ts: i64,
    local_fallback: &Mutex<HashMap<String, i64>>,
) -> bool {
    let bounded_ttl = ttl_secs.clamp(1, FORM_TOKEN_TTL_SECS);
    // Check/record in distributed cache first when available (`cache::add` is atomic).
    match cache::add(cache_key, true, bounded_ttl.seconds()).await {
        Ok(inserted) => {
            if !inserted {
                return false;
            }
            // Mirror into local map for deterministic defense-in-depth within this process.
            let _ = insert_local_replay_key(
                local_fallback,
                cache_key.to_owned(),
                now_ts,
                now_ts.saturating_add(bounded_ttl),
            );
            true
        }
        Err(_) => insert_local_replay_key(
            local_fallback,
            cache_key.to_owned(),
            now_ts,
            now_ts.saturating_add(bounded_ttl),
        ),
    }
}

// =============================================================================
// Signed One-Shot PRG Flash Cookie (`stoke_form_flash`)
// =============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SignedFlashEnvelope {
    exp: i64,
    flash: FormFlashState,
}

/// Serializes and HMAC-signs a [`FormFlashState`] for the 60-second `stoke_form_flash` cookie,
/// guaranteeing the final encoded value stays strictly below browsers' 4,096-byte cookie ceiling.
#[must_use]
pub fn sign_flash_cookie(
    master_key: &[u8],
    mut flash: FormFlashState,
    now: DateTime<Utc>,
) -> Option<String> {
    if master_key.is_empty() {
        return None;
    }
    let exp = now.timestamp() + FORM_FLASH_TTL_SECS;

    let mut payload = serde_json::to_vec(&SignedFlashEnvelope {
        exp,
        flash: flash.clone(),
    })
    .ok()?;

    if payload.len() > MAX_FLASH_JSON_BYTES {
        for val in flash.old.values_mut() {
            if let JsonValue::String(s) = val
                && s.chars().count() > 256
            {
                *s = s.chars().take(256).collect();
            }
        }
        payload = serde_json::to_vec(&SignedFlashEnvelope {
            exp,
            flash: flash.clone(),
        })
        .ok()?;
    }

    if payload.len() > MAX_FLASH_JSON_BYTES {
        flash.old.clear();
        payload = serde_json::to_vec(&SignedFlashEnvelope {
            exp,
            flash: flash.clone(),
        })
        .ok()?;
    }

    if payload.len() > MAX_FLASH_JSON_BYTES {
        let truncated_errors: BTreeMap<String, Vec<String>> = flash
            .errors
            .into_iter()
            .take(10)
            .map(|(k, msgs)| {
                let capped = msgs
                    .into_iter()
                    .take(2)
                    .map(|m| m.chars().take(160).collect())
                    .collect();
                (k, capped)
            })
            .collect();
        flash.errors = truncated_errors;
        payload = serde_json::to_vec(&SignedFlashEnvelope {
            exp,
            flash: flash.clone(),
        })
        .ok()?;
    }

    let mut signed = sign_domain_payload(master_key, b"stoke:form-flash:v1", &payload);
    if signed.len() > MAX_SIGNED_FLASH_VALUE_BYTES {
        // Hard safety floor: drop per-field errors and cap top-level message so browsers never drop the cookie.
        flash.errors.clear();
        flash.message = flash.message.chars().take(240).collect();
        let minimal = serde_json::to_vec(&SignedFlashEnvelope { exp, flash }).ok()?;
        signed = sign_domain_payload(master_key, b"stoke:form-flash:v1", &minimal);
    }

    Some(signed)
}

/// Verifies a signed `stoke_form_flash` cookie value in constant time and checks expiry.
#[must_use]
pub fn verify_flash_cookie(
    master_key: &[u8],
    raw_cookie_value: &str,
    now: DateTime<Utc>,
) -> Option<FormFlashState> {
    let raw = verify_domain_payload(master_key, b"stoke:form-flash:v1", raw_cookie_value)?;
    let env: SignedFlashEnvelope = serde_json::from_slice(&raw).ok()?;
    if now.timestamp() > env.exp {
        return None;
    }
    Some(env.flash)
}

/// Extracts a raw cookie value by name from an HTTP `Cookie` header without running `StartSession`.
#[must_use]
pub fn extract_raw_cookie(headers: &laravel::http::HeaderMap, name: &str) -> Option<String> {
    for val in headers.get_all(laravel::http::header::COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let trimmed = pair.trim();
            if let Some((k, v)) = trimmed.split_once('=')
                && k.trim() == name
            {
                return Some(v.trim().to_owned());
            }
        }
    }
    None
}

// =============================================================================
// Altcha Pure-Rust SHA-256 PoW Challenge & Verification
// =============================================================================

/// Altcha PoW challenge returned by `GET /forms/{handle}/token` and embedded in forms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AltchaChallenge {
    pub algorithm: String,
    pub challenge: String,
    pub maxnumber: u64,
    pub salt: String,
    pub signature: String,
}

/// Decoded Altcha response payload submitted by the client (`base64(json)`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AltchaSolution {
    pub algorithm: String,
    pub challenge: String,
    pub number: u64,
    pub salt: String,
    pub signature: String,
}

/// Generates a signed Altcha SHA-256 PoW challenge using `secret_key` with disjoint random bytes
/// for the public salt and secret PoW number, optionally bound to `form_handle`.
#[must_use]
pub fn generate_altcha_challenge(
    secret_key: &[u8],
    max_number: u64,
    now: DateTime<Utc>,
) -> Option<AltchaChallenge> {
    generate_altcha_challenge_for_form(secret_key, None, max_number, now)
}

/// Generates a signed Altcha SHA-256 PoW challenge bound to an optional `form_handle`.
#[must_use]
pub fn generate_altcha_challenge_for_form(
    secret_key: &[u8],
    form_handle: Option<&str>,
    max_number: u64,
    now: DateTime<Utc>,
) -> Option<AltchaChallenge> {
    if secret_key.is_empty() {
        return None;
    }
    // 20 disjoint random bytes: [0..12] for public salt, [12..20] exclusively for secret_number.
    let mut rnd = [0u8; 20];
    getrandom::fill(&mut rnd).ok()?;
    let salt_hex = hex::encode(&rnd[..12]);
    let exp = now.timestamp() + ALTCHA_REPLAY_TTL_SECS;
    let salt = match form_handle.map(str::trim).filter(|s| !s.is_empty()) {
        Some(handle) => format!("{salt_hex}?expires={exp}&form={handle}"),
        None => format!("{salt_hex}?expires={exp}"),
    };

    let n_raw = u64::from_le_bytes([
        rnd[12], rnd[13], rnd[14], rnd[15], rnd[16], rnd[17], rnd[18], rnd[19],
    ]);
    let secret_number = n_raw % (max_number.max(1) + 1);

    let challenge = compute_altcha_challenge_hash(&salt, secret_number);
    let signature = compute_altcha_signature(secret_key, &challenge);

    Some(AltchaChallenge {
        algorithm: "SHA-256".to_owned(),
        challenge,
        maxnumber: max_number.max(1),
        salt,
        signature,
    })
}

/// Computes `hex(SHA-256(salt || number))` per the Altcha specification.
#[must_use]
pub fn compute_altcha_challenge_hash(salt: &str, number: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(salt.as_bytes());
    hasher.update(number.to_string().as_bytes());
    hex::encode(hasher.finalize())
}

/// Computes `hex(HMAC-SHA256(secret, challenge))` per the Altcha specification.
#[must_use]
pub fn compute_altcha_signature(secret_key: &[u8], challenge: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret_key).expect("HMAC-SHA256 accepts keys of any length");
    mac.update(challenge.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn validate_altcha_crypto(
    secret_key: &[u8],
    payload_b64: &str,
    expected_form_handle: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(String, i64), String> {
    if secret_key.is_empty() {
        return Err("Altcha secret key is not configured".to_owned());
    }
    let trimmed = payload_b64.trim();
    if trimmed.is_empty() {
        return Err("missing Altcha challenge payload".to_owned());
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .or_else(|_| URL_SAFE_NO_PAD.decode(trimmed))
        .map_err(|_| "invalid Base64 Altcha payload".to_owned())?;
    let solution: AltchaSolution =
        serde_json::from_slice(&decoded).map_err(|_| "invalid JSON Altcha payload".to_owned())?;

    if !solution.algorithm.eq_ignore_ascii_case("SHA-256") {
        return Err("unsupported Altcha algorithm".to_owned());
    }

    // Check embedded expiry (`salt?expires=<unix>[&form=<handle>]`).
    let mut expiry_ts = now.timestamp() + ALTCHA_REPLAY_TTL_SECS;
    if let Some((_, query)) = solution.salt.split_once('?') {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "expires" {
                    let exp = v
                        .parse::<i64>()
                        .map_err(|_| "invalid Altcha expiry".to_owned())?;
                    if now.timestamp() > exp {
                        return Err("Altcha challenge has expired".to_owned());
                    }
                    expiry_ts = exp;
                } else if k == "form"
                    && let Some(expected) = expected_form_handle
                    && v != expected
                {
                    return Err("Altcha challenge is bound to a different form".to_owned());
                }
            }
        }
    }

    let challenge_lower = solution.challenge.to_ascii_lowercase();
    let expected_sig = compute_altcha_signature(secret_key, &challenge_lower);
    if !bool::from(
        expected_sig
            .as_bytes()
            .ct_eq(solution.signature.to_ascii_lowercase().as_bytes()),
    ) {
        return Err("Altcha signature verification failed".to_owned());
    }

    let expected_hash = compute_altcha_challenge_hash(&solution.salt, solution.number);
    if !bool::from(expected_hash.as_bytes().ct_eq(challenge_lower.as_bytes())) {
        return Err("Altcha proof-of-work verification failed".to_owned());
    }

    Ok((challenge_lower, expiry_ts))
}

/// Verifies a Base64-encoded Altcha solution payload in constant time (algorithm, expiry,
/// HMAC signature, SHA-256 proof-of-work, and case-normalized single-use replay protection).
pub fn verify_altcha_payload(
    secret_key: &[u8],
    payload_b64: &str,
    now: DateTime<Utc>,
    replay_cache: &Mutex<HashMap<String, i64>>,
) -> Result<(), String> {
    let (challenge_lower, expiry_ts) = validate_altcha_crypto(secret_key, payload_b64, None, now)?;
    let now_ts = now.timestamp();
    if !insert_local_replay_key(
        replay_cache,
        challenge_lower,
        now_ts,
        expiry_ts.max(now_ts + 1),
    ) {
        return Err("Altcha challenge has already been redeemed".to_owned());
    }
    Ok(())
}

async fn verify_altcha_payload_distributed(
    secret_key: &[u8],
    payload_b64: &str,
    form_handle: &str,
    now: DateTime<Utc>,
    replay_cache: &Mutex<HashMap<String, i64>>,
) -> Result<(), String> {
    let (challenge_lower, expiry_ts) =
        validate_altcha_crypto(secret_key, payload_b64, Some(form_handle), now)?;
    let now_ts = now.timestamp();
    let ttl_secs = (expiry_ts - now_ts).clamp(1, ALTCHA_REPLAY_TTL_SECS);
    let cache_key = format!("stoke:altcha:{challenge_lower}");
    if !claim_single_use_key(&cache_key, ttl_secs, now_ts, replay_cache).await {
        return Err("Altcha challenge has already been redeemed".to_owned());
    }
    Ok(())
}

// =============================================================================
// FormTokenSigner Implementation for `TemplateEngine`
// =============================================================================

/// Concrete HMAC-SHA256 [`FormTokenSigner`] wired into `AppState`'s [`stoke_templates::TemplateEngine`].
#[derive(Debug, Clone)]
pub struct HmacFormTokenSigner {
    signing_key: Arc<[u8]>,
}

impl HmacFormTokenSigner {
    /// Creates a signer backed by the application's HMAC signing key.
    #[must_use]
    pub fn new(signing_key: Arc<[u8]>) -> Self {
        Self { signing_key }
    }
}

impl FormTokenSigner for HmacFormTokenSigner {
    fn sign_form_token(
        &self,
        form_handle: &str,
        entry_id: Option<&str>,
        issued_at: DateTime<Utc>,
    ) -> Option<String> {
        sign_form_token(&self.signing_key, form_handle, entry_id, issued_at)
    }

    fn resolve_captcha_site_key(&self, env_var: &str) -> Option<String> {
        if !is_valid_captcha_site_key_env(env_var) {
            return None;
        }
        std::env::var(env_var)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    }

    fn generate_altcha_challenge_json(
        &self,
        form_handle: &str,
        secret_key_env: Option<&str>,
    ) -> Option<String> {
        let key = if let Some(env_name) = secret_key_env
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !is_valid_captcha_secret_key_env(env_name) {
                return None;
            }
            std::env::var(env_name)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())?
                .into_bytes()
        } else {
            std::env::var("ALTCHA_HMAC_KEY")
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
                .map(String::into_bytes)
                .unwrap_or_else(|| derive_domain_key(&self.signing_key, b"stoke:altcha:v1").to_vec())
        };
        let now = crate::compat::workflow::jiff_to_chrono(laravel::now().timestamp())
            .unwrap_or_else(|_| Utc::now());
        let challenge =
            generate_altcha_challenge_for_form(&key, Some(form_handle), ALTCHA_MAX_NUMBER, now)?;
        serde_json::to_string(&challenge).ok()
    }
}

// =============================================================================
// 5-Layer FormSpamGuard & Test Configuration
// =============================================================================

/// Runtime configuration for [`FormSpamGuard`] (injectable via container for deterministic tests).
#[derive(Debug, Clone)]
pub struct FormSpamConfig {
    pub turnstile_verify_url: String,
    pub hcaptcha_verify_url: String,
    pub allow_loopback_for_tests: bool,
    env_overrides: Arc<Mutex<HashMap<String, String>>>,
    altcha_replay_cache: Arc<Mutex<HashMap<String, i64>>>,
    token_nonce_cache: Arc<Mutex<HashMap<String, i64>>>,
}

impl Default for FormSpamConfig {
    fn default() -> Self {
        Self {
            turnstile_verify_url: TURNSTILE_VERIFY_URL.to_owned(),
            hcaptcha_verify_url: HCAPTCHA_VERIFY_URL.to_owned(),
            allow_loopback_for_tests: false,
            env_overrides: Arc::new(Mutex::new(HashMap::new())),
            altcha_replay_cache: Arc::new(Mutex::new(HashMap::new())),
            token_nonce_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl FormSpamConfig {
    /// Overrides the Cloudflare Turnstile verification URL (for integration test mocks).
    #[must_use]
    pub fn with_turnstile_verify_url(mut self, url: impl Into<String>) -> Self {
        self.turnstile_verify_url = url.into();
        self
    }

    /// Overrides the hCaptcha verification URL (for integration test mocks).
    #[must_use]
    pub fn with_hcaptcha_verify_url(mut self, url: impl Into<String>) -> Self {
        self.hcaptcha_verify_url = url.into();
        self
    }

    /// Allows loopback HTTP calls during integration tests.
    #[must_use]
    pub const fn with_allow_loopback_for_tests(mut self, allow: bool) -> Self {
        self.allow_loopback_for_tests = allow;
        self
    }

    /// Sets an in-memory env override for CAPTCHA secrets in tests.
    pub fn set_env_override(&self, key: impl Into<String>, value: impl Into<String>) {
        self.env_overrides
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.into(), value.into());
    }

    fn get_env_raw(&self, key: &str) -> Option<String> {
        if let Some(v) = self
            .env_overrides
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
        {
            return (!v.trim().is_empty()).then(|| v.clone());
        }
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    }

    /// Resolves an allowlisted public CAPTCHA site key env var (never arbitrary server secrets).
    #[must_use]
    pub fn get_captcha_site_key(&self, key: &str) -> Option<String> {
        if !is_valid_captcha_site_key_env(key) {
            return None;
        }
        self.get_env_raw(key)
    }

    /// Resolves an allowlisted CAPTCHA secret env var (never arbitrary server secrets).
    #[must_use]
    pub fn get_captcha_secret(&self, key: &str) -> Option<String> {
        if !is_valid_captcha_secret_key_env(key) {
            return None;
        }
        self.get_env_raw(key)
    }

    /// Claims a verified `_stoke_form_sig` nonce for single-use replay prevention.
    /// Returns `true` iff this nonce has NOT been redeemed before.
    pub async fn redeem_form_token_nonce(
        &self,
        token: &VerifiedFormToken,
        now: DateTime<Utc>,
    ) -> bool {
        let now_ts = now.timestamp();
        let remaining_ttl = (token.issued_at + FORM_TOKEN_TTL_SECS - now_ts).max(60);
        let cache_key = format!("stoke:form:nonce:{}:{}", token.form_handle, token.nonce);
        claim_single_use_key(&cache_key, remaining_ttl, now_ts, &self.token_nonce_cache).await
    }

    /// Generates an Altcha challenge JSON object for `GET /forms/{handle}/token`.
    #[must_use]
    pub fn generate_altcha_for_form(
        &self,
        form: &FormConfig,
        master_key: &[u8],
        now: DateTime<Utc>,
    ) -> Option<AltchaChallenge> {
        let key_bytes = self.resolve_altcha_secret(form, master_key)?;
        generate_altcha_challenge_for_form(&key_bytes, Some(&form.handle), ALTCHA_MAX_NUMBER, now)
    }

    fn resolve_altcha_secret(&self, form: &FormConfig, master_key: &[u8]) -> Option<Vec<u8>> {
        if let Some(env_name) = form
            .spam
            .captcha
            .secret_key_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return self.get_captcha_secret(env_name).map(String::into_bytes);
        }
        if let Some(v) = self.get_captcha_secret("ALTCHA_HMAC_KEY") {
            return Some(v.into_bytes());
        }
        (!master_key.is_empty())
            .then(|| derive_domain_key(master_key, b"stoke:altcha:v1").to_vec())
    }
}

/// Outcome of running the 5-layer [`FormSpamGuard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpamVerdict {
    /// Clean submission; proceed normally.
    Clean,
    /// Layer 3 rate limit exceeded (`429 Too Many Requests`); do not persist.
    RateLimited { retry_after_secs: u64 },
    /// Quarantined as spam (`status = 'spam'`), skipping Connect deliveries.
    Quarantine {
        reasons: Vec<SpamReason>,
        silent_fake_success: bool,
    },
    /// Hard rejection (`422 Unprocessable Entity`), e.g. failed CAPTCHA when `quarantine_on_failure == false`.
    Reject { message: String, field: Option<String> },
}

/// Context passed into [`FormSpamGuard::evaluate`].
pub struct SpamCheckInput<'a> {
    pub form: &'a FormConfig,
    pub honeypot_value: Option<&'a str>,
    pub verified_token: Option<&'a VerifiedFormToken>,
    pub rate_limit_bucket: &'a str,
    pub exact_client_ip: Option<&'a str>,
    pub data: &'a IndexMap<String, FieldValue>,
    pub captcha_response: Option<&'a str>,
    pub master_signing_key: &'a [u8],
    pub allowed_hostnames: &'a [String],
    pub now: DateTime<Utc>,
    /// Set to `true` when Layer 3 rate limit was already checked earlier (before body buffering).
    pub rate_limit_already_checked: bool,
}

/// 5-layer anti-spam guard (`R11.1 §4`).
pub struct FormSpamGuard;

impl FormSpamGuard {
    /// Checks Layer 3 IPv6 `/64` per-form rate limit independently (allowing callers to fail fast
    /// BEFORE buffering large multipart uploads).
    pub async fn check_rate_limit(
        form: &FormConfig,
        rate_limit_bucket: &str,
    ) -> Result<(), u64> {
        let spam = &form.spam;
        if spam.rate_limit_max == 0 || spam.rate_limit_window_minutes == 0 {
            return Ok(());
        }
        let rl_key = format!("stoke:form:{}:{rate_limit_bucket}", form.handle);
        let max_hits = spam.rate_limit_max;
        let window = i64::from(spam.rate_limit_window_minutes).minutes();
        let limit = Limit::per(max_hits, window);
        match rate_limit::attempt(&rl_key, limit).await {
            Ok(Err(_too_many)) => {
                let retry_after = u64::from(spam.rate_limit_window_minutes).saturating_mul(60);
                Err(retry_after.max(1))
            }
            Ok(Ok(_)) => Ok(()),
            Err(err) => {
                tracing::warn!(error = %err, form = %form.handle, "form rate limiter error; failing open to next spam layers");
                Ok(())
            }
        }
    }

    /// Evaluates Layers 1–5 in strict order:
    /// 1. Honeypot
    /// 2. Signed minimum fill-time
    /// 3. IPv6 `/64` per-form rate limit (unless already enforced before body parsing)
    /// 4. Keyword / email / IP+CIDR blocklist
    /// 5. Pluggable CAPTCHA (Turnstile / hCaptcha / Altcha)
    pub async fn evaluate(cfg: &FormSpamConfig, input: &SpamCheckInput<'_>) -> SpamVerdict {
        let spam = &input.form.spam;
        let mut quarantine_reasons: Vec<SpamReason> = Vec::new();
        let mut silent_fake_success = false;

        // Layer 3 runs BEFORE storing spam rows so floods cannot fill the DB.
        if !input.rate_limit_already_checked
            && let Err(retry_after_secs) =
                Self::check_rate_limit(input.form, input.rate_limit_bucket).await
        {
            return SpamVerdict::RateLimited { retry_after_secs };
        }

        // Layer 1: Honeypot
        if spam.honeypot_enabled
            && input
                .honeypot_value
                .is_some_and(|v| !v.trim().is_empty())
        {
            quarantine_reasons.push(SpamReason::Honeypot);
            if spam.honeypot_silent_success {
                silent_fake_success = true;
            }
        }

        // Layer 2: Signed minimum fill-time
        if spam.min_fill_seconds > 0
            && let Some(token) = input.verified_token
        {
            let min_ms = u64::from(spam.min_fill_seconds).saturating_mul(1000);
            if token.elapsed_ms < min_ms {
                quarantine_reasons.push(SpamReason::TooFast {
                    elapsed_ms: token.elapsed_ms,
                    min_seconds: spam.min_fill_seconds,
                });
            }
        }

        // Layer 4: Keyword / Email / IP+CIDR blocklist
        if let Some(ip_str) = input.exact_client_ip
            && ip_matches_blocklist(ip_str, &spam.blocked_ips)
        {
            quarantine_reasons.push(SpamReason::BlockedIp);
        }

        if !spam.blocked_emails.is_empty()
            && data_matches_blocked_emails(input.data, &spam.blocked_emails)
        {
            quarantine_reasons.push(SpamReason::BlockedEmail);
        }

        if !spam.blocked_keywords.is_empty()
            && let Some(matched_kw) =
                data_matches_blocked_keywords(input.data, &spam.blocked_keywords)
        {
            quarantine_reasons.push(SpamReason::BlockedKeyword {
                keyword: matched_kw,
            });
        }

        // If Layers 1/2/4 already quarantined, short-circuit before spending an external CAPTCHA RTT.
        if !quarantine_reasons.is_empty() {
            return SpamVerdict::Quarantine {
                reasons: quarantine_reasons,
                silent_fake_success,
            };
        }

        // Layer 5: Pluggable CAPTCHA (fail-closed)
        match spam.captcha.provider {
            CaptchaProvider::None => SpamVerdict::Clean,
            CaptchaProvider::Turnstile => {
                match verify_remote_captcha(
                    cfg,
                    &cfg.turnstile_verify_url,
                    spam.captcha
                        .secret_key_env
                        .as_deref()
                        .unwrap_or("TURNSTILE_SECRET_KEY"),
                    input.captcha_response,
                    input.exact_client_ip,
                    input.allowed_hostnames,
                )
                .await
                {
                    Ok(()) => SpamVerdict::Clean,
                    Err(detail) => captcha_failure_verdict(
                        "Turnstile",
                        detail,
                        spam.captcha.quarantine_on_failure,
                    ),
                }
            }
            CaptchaProvider::Hcaptcha => {
                match verify_remote_captcha(
                    cfg,
                    &cfg.hcaptcha_verify_url,
                    spam.captcha
                        .secret_key_env
                        .as_deref()
                        .unwrap_or("HCAPTCHA_SECRET_KEY"),
                    input.captcha_response,
                    input.exact_client_ip,
                    input.allowed_hostnames,
                )
                .await
                {
                    Ok(()) => SpamVerdict::Clean,
                    Err(detail) => captcha_failure_verdict(
                        "hCaptcha",
                        detail,
                        spam.captcha.quarantine_on_failure,
                    ),
                }
            }
            CaptchaProvider::Altcha => {
                let secret = cfg.resolve_altcha_secret(input.form, input.master_signing_key);
                let result = match (secret.as_deref(), input.captcha_response) {
                    (Some(sec), Some(payload)) => {
                        verify_altcha_payload_distributed(
                            sec,
                            payload,
                            &input.form.handle,
                            input.now,
                            &cfg.altcha_replay_cache,
                        )
                        .await
                    }
                    (None, _) => Err("Altcha secret key is not configured".to_owned()),
                    (_, None) => Err("missing Altcha verification token".to_owned()),
                };
                match result {
                    Ok(()) => SpamVerdict::Clean,
                    Err(detail) => captcha_failure_verdict(
                        "Altcha",
                        detail,
                        spam.captcha.quarantine_on_failure,
                    ),
                }
            }
        }
    }
}

fn captcha_failure_verdict(
    provider: &str,
    detail: String,
    quarantine_on_failure: bool,
) -> SpamVerdict {
    if quarantine_on_failure {
        SpamVerdict::Quarantine {
            reasons: vec![SpamReason::CaptchaFailed {
                provider: provider.to_owned(),
                detail,
            }],
            silent_fake_success: false,
        }
    } else {
        SpamVerdict::Reject {
            message: format!("Verification failed ({provider}). Please try again."),
            field: Some("_captcha".to_owned()),
        }
    }
}

async fn read_capped_response_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| format!("failed reading CAPTCHA response: {}", err.without_url()))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err("CAPTCHA provider response exceeded size limit".to_owned());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn verify_remote_captcha(
    cfg: &FormSpamConfig,
    verify_url: &str,
    secret_env_name: &str,
    token: Option<&str>,
    remote_ip: Option<&str>,
    allowed_hostnames: &[String],
) -> Result<(), String> {
    let secret = cfg
        .get_captcha_secret(secret_env_name)
        .ok_or_else(|| format!("missing or disallowed secret env var '{secret_env_name}'"))?;
    let response_token = token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing CAPTCHA response token".to_owned())?;

    let validated = validate_webhook_url_and_resolve_with_timeout(
        verify_url,
        cfg.allow_loopback_for_tests,
        Duration::from_secs(5),
    )
    .await
    .map_err(|err| format!("CAPTCHA endpoint rejected: {err}"))?;

    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }

    let mut builder = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(8))
        .no_proxy();
    if matches!(validated.url.host(), Some(Host::Domain(_))) {
        builder = builder.resolve_to_addrs(&validated.host, &validated.resolved_addrs);
    }
    let client = builder
        .build()
        .map_err(|err| format!("HTTP client error: {err}"))?;

    let mut params = vec![("secret", secret.as_str()), ("response", response_token)];
    if let Some(ip) = remote_ip.filter(|s| !s.trim().is_empty()) {
        params.push(("remoteip", ip));
    }

    let encoded_form = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params)
        .finish();

    let resp = client
        .post(validated.url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(encoded_form)
        .send()
        .await
        .map_err(|err| format!("CAPTCHA request failed: {}", err.without_url()))?;

    if !resp.status().is_success() {
        return Err(format!("CAPTCHA provider returned HTTP {}", resp.status()));
    }

    let raw_bytes = read_capped_response_bytes(resp, MAX_CAPTCHA_RESPONSE_BYTES).await?;
    let body: JsonValue = serde_json::from_slice(&raw_bytes)
        .map_err(|err| format!("invalid CAPTCHA JSON response: {err}"))?;

    if body.get("success").and_then(JsonValue::as_bool) != Some(true) {
        let codes = body
            .get("error-codes")
            .and_then(JsonValue::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(JsonValue::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_else(|| "rejected".to_owned());
        return Err(codes);
    }

    // Validate provider-attested hostname against active site/request hostnames when present
    // (skipped in loopback integration tests with mock endpoints).
    if !cfg.allow_loopback_for_tests
        && !allowed_hostnames.is_empty()
        && let Some(returned_host) = body
            .get("hostname")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let matched = allowed_hostnames
            .iter()
            .any(|h| h.eq_ignore_ascii_case(returned_host));
        if !matched {
            return Err("CAPTCHA hostname mismatch".to_owned());
        }
    }

    Ok(())
}

/// Checks if `client_ip` matches any exact IP or IPv4/IPv6 CIDR entry in `blocked_ips`.
#[must_use]
pub fn ip_matches_blocklist(client_ip: &str, blocked_ips: &[String]) -> bool {
    let Ok(ip) = IpAddr::from_str(client_ip.trim()) else {
        return false;
    };
    for rule in blocked_ips {
        let trimmed = rule.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((net_str, prefix_str)) = trimmed.split_once('/') {
            let Ok(net_ip) = IpAddr::from_str(net_str.trim()) else {
                continue;
            };
            let Ok(prefix) = prefix_str.trim().parse::<u8>() else {
                continue;
            };
            if ip_in_cidr(ip, net_ip, prefix) {
                return true;
            }
        } else if let Ok(exact) = IpAddr::from_str(trimmed)
            && exact == ip
        {
            return true;
        }
    }
    false
}

fn ip_in_cidr(ip: IpAddr, network: IpAddr, prefix: u8) -> bool {
    match (ip, network) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            if prefix > 32 {
                return false;
            }
            if prefix == 0 {
                return true;
            }
            let mask = u32::MAX << (32 - u32::from(prefix));
            (u32::from(a) & mask) == (u32::from(b) & mask)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            if prefix > 128 {
                return false;
            }
            if prefix == 0 {
                return true;
            }
            let mask = u128::MAX << (128 - u32::from(prefix));
            (u128::from(a) & mask) == (u128::from(b) & mask)
        }
        _ => false,
    }
}

fn value_matches_blocked_emails(val: &FieldValue, lower_rules: &[String]) -> bool {
    match val {
        FieldValue::String(s) => {
            let text = s.trim().to_ascii_lowercase();
            if !text.contains('@') {
                return false;
            }
            for rule in lower_rules {
                if let Some(domain_pat) = rule.strip_prefix("*@") {
                    if let Some((_, domain)) = text.rsplit_once('@')
                        && domain == domain_pat
                    {
                        return true;
                    }
                } else if text == *rule {
                    return true;
                }
            }
            false
        }
        FieldValue::List(items) => items
            .iter()
            .any(|item| value_matches_blocked_emails(item, lower_rules)),
        FieldValue::Map(map) => map
            .values()
            .any(|inner| value_matches_blocked_emails(inner, lower_rules)),
        _ => false,
    }
}

fn data_matches_blocked_emails(
    data: &IndexMap<String, FieldValue>,
    blocked_emails: &[String],
) -> bool {
    let lower_rules: Vec<String> = blocked_emails
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if lower_rules.is_empty() {
        return false;
    }

    data.values()
        .any(|val| value_matches_blocked_emails(val, &lower_rules))
}

fn data_matches_blocked_keywords(
    data: &IndexMap<String, FieldValue>,
    blocked_keywords: &[String],
) -> Option<String> {
    let haystack = data
        .values()
        .map(field_value_to_plain_text)
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();

    for kw in blocked_keywords {
        let clean = kw.trim();
        if !clean.is_empty() && haystack.contains(&clean.to_ascii_lowercase()) {
            return Some(clean.to_owned());
        }
    }
    None
}

/// Builds the JSON summary of public CAPTCHA config returned by `GET /forms/{handle}/token`.
#[must_use]
pub fn captcha_token_metadata(
    spam_cfg: &FormSpamConfig,
    form: &FormConfig,
    master_key: &[u8],
    now: DateTime<Utc>,
) -> JsonValue {
    match form.spam.captcha.provider {
        CaptchaProvider::None => json!({ "provider": "none" }),
        CaptchaProvider::Turnstile => {
            let site_key = form
                .spam
                .captcha
                .site_key_env
                .as_deref()
                .and_then(|k| spam_cfg.get_captcha_site_key(k));
            json!({
                "provider": "turnstile",
                "site_key": site_key,
            })
        }
        CaptchaProvider::Hcaptcha => {
            let site_key = form
                .spam
                .captcha
                .site_key_env
                .as_deref()
                .and_then(|k| spam_cfg.get_captcha_site_key(k));
            json!({
                "provider": "hcaptcha",
                "site_key": site_key,
            })
        }
        CaptchaProvider::Altcha => {
            let challenge = spam_cfg.generate_altcha_for_form(form, master_key, now);
            json!({
                "provider": "altcha",
                "altcha_challenge": challenge,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_token_and_flash_cookie_round_trip_and_reject_tampering() {
        let key = b"test-signing-key-32-bytes-minimum!!";
        let now = Utc::now();

        let tok = sign_form_token(key, "contact", Some("ent_01"), now).expect("sign");
        let verified = verify_form_token(key, &tok, "contact", now + chrono::Duration::seconds(5))
            .expect("verify");
        assert_eq!(verified.form_handle, "contact");
        assert_eq!(verified.entry_id.as_deref(), Some("ent_01"));
        assert_eq!(verified.elapsed_ms, 5000);

        // Wrong handle or expired fails closed.
        assert!(verify_form_token(key, &tok, "other", now).is_none());
        assert!(
            verify_form_token(
                key,
                &tok,
                "contact",
                now + chrono::Duration::seconds(FORM_TOKEN_TTL_SECS + 10)
            )
            .is_none()
        );

        let flash = FormFlashState {
            form: "contact".to_owned(),
            status: "error".to_owned(),
            message: "Fix errors".to_owned(),
            submission_id: None,
            errors: BTreeMap::from([("email".to_owned(), vec!["Invalid email".to_owned()])]),
            old: BTreeMap::from([("name".to_owned(), json!("Clara"))]),
        };
        let signed = sign_flash_cookie(key, flash.clone(), now).expect("sign flash");
        assert!(signed.len() <= MAX_SIGNED_FLASH_VALUE_BYTES);
        let parsed = verify_flash_cookie(key, &signed, now + chrono::Duration::seconds(10))
            .expect("verify flash");
        assert_eq!(parsed, flash);

        // Tampered or expired flash fails closed.
        assert!(verify_flash_cookie(key, &format!("{signed}x"), now).is_none());
        assert!(
            verify_flash_cookie(key, &signed, now + chrono::Duration::seconds(120)).is_none()
        );
    }

    #[test]
    fn altcha_pow_verifies_valid_solution_and_blocks_case_variant_replay() {
        let secret = b"altcha-test-secret";
        let now = Utc::now();
        let challenge = generate_altcha_challenge(secret, 500, now).expect("challenge");

        let mut solved_number = None;
        for n in 0..=challenge.maxnumber {
            if compute_altcha_challenge_hash(&challenge.salt, n) == challenge.challenge {
                solved_number = Some(n);
                break;
            }
        }
        let number = solved_number.expect("must find solution");

        let solution = AltchaSolution {
            algorithm: challenge.algorithm.clone(),
            challenge: challenge.challenge.clone(),
            number,
            salt: challenge.salt.clone(),
            signature: challenge.signature.clone(),
        };
        let payload_b64 = base64::engine::general_purpose::STANDARD
            .encode(serde_json::to_vec(&solution).unwrap());
        let replay = Mutex::new(HashMap::new());

        assert!(verify_altcha_payload(secret, &payload_b64, now, &replay).is_ok());

        // Uppercase hex variant of the same challenge MUST also be blocked as replay!
        let upper_solution = AltchaSolution {
            algorithm: challenge.algorithm,
            challenge: challenge.challenge.to_ascii_uppercase(),
            number,
            salt: challenge.salt,
            signature: challenge.signature,
        };
        let upper_b64 = base64::engine::general_purpose::STANDARD
            .encode(serde_json::to_vec(&upper_solution).unwrap());
        let replay_err = verify_altcha_payload(secret, &upper_b64, now, &replay)
            .expect_err("case-variant replay must be blocked");
        assert!(replay_err.contains("redeemed"));
    }

    #[test]
    fn cidr_and_ip_blocklist_matches_ipv4_and_ipv6() {
        let rules = vec![
            "203.0.113.42".to_owned(),
            "198.51.100.0/24".to_owned(),
            "2001:db8:abcd::/48".to_owned(),
        ];
        assert!(ip_matches_blocklist("203.0.113.42", &rules));
        assert!(ip_matches_blocklist("198.51.100.77", &rules));
        assert!(!ip_matches_blocklist("198.51.101.1", &rules));
        assert!(ip_matches_blocklist("2001:db8:abcd:0001::9", &rules));
        assert!(!ip_matches_blocklist("2001:db8:ffff::1", &rules));
    }

    #[test]
    fn captcha_env_getters_block_arbitrary_server_secrets() {
        let cfg = FormSpamConfig::default();
        cfg.set_env_override("APP_KEY", "base64:super-secret");
        cfg.set_env_override("TURNSTILE_SITE_KEY", "1x00000000000000000000AA");
        cfg.set_env_override("TURNSTILE_SECRET_KEY", "1x0000000000000000000000000000000AA");

        assert!(cfg.get_captcha_site_key("APP_KEY").is_none());
        assert!(cfg.get_captcha_site_key("TURNSTILE_SECRET_KEY").is_none());
        assert!(cfg.get_captcha_secret("APP_KEY").is_none());
        assert!(cfg.get_captcha_site_key("TURNSTILE_SITE_KEY").is_some());
        assert!(cfg.get_captcha_secret("TURNSTILE_SECRET_KEY").is_some());
    }
}
