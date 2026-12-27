//! Compatibility adapter isolating Stoke from `laravel::ai` `0.7.x` APIs.
//!
//! All built-in AI capability checks, provider readiness inspection, daily token budget
//! enforcement, per-user shared-store rate limiting, bounded media attachments, and
//! `laravel::config::ai::Ai` boot wiring live here so Stoke's domain crates (`stoke-core`,
//! `stoke-media`, `stoke-mcp`, `stoke-templates`, `stoke-git`) stay 100% free of `laravel-rust`.
//!
//! Security & zero-key invariants:
//! - Never logs, formats, or serializes provider API keys.
//! - Fails closed (`503 ai_not_configured` / `403 ai_capability_disabled`) instead of leaking
//!   upstream provider auth errors.
//! - Reads asset attachments strictly through `MediaService` + `SafePath` (offloaded to
//!   `spawn_blocking`) with hard byte caps and magic-byte sniffing into `Attachment::from_bytes`,
//!   unconditionally blocking SVGs, path traversal, symlink escapes, sidecar files, and oversized
//!   payloads.

mod attachment;
mod budget;
mod config;
mod status;

pub use attachment::{AiAttachmentError, safe_asset_attachment};
pub use budget::{
    DAILY_TOKEN_BUDGET_KEY_PREFIX, StokeTokenBudgetMiddleware, check_ai_user_rate_limit,
    daily_token_budget_date_utc, daily_token_budget_key, daily_token_budget_key_for_date,
    daily_token_usage, has_daily_token_budget_remaining, record_daily_token_usage,
};
pub use config::{
    AiCapability, AiEnvBaseline, AiUnavailable, ai_provider_supports_capability,
    build_ai_config_for_workspace, build_ai_config_from_baseline, capability_policy_enabled,
    current_ai_env_baseline, ensure_ai_alt_text_enabled, ensure_ai_capability,
    is_provider_configured, model_tier_to_laravel, provider_name_for_capability,
    provider_supports_capability, resolve_live_ai_config,
};
pub(crate) use config::{configure_laravel_ai_from_stoke, sanitize_unregistered_ai_defaults};
pub use status::{
    AiCapabilityStatus, AiProviderStatus, AiStatusReport, AiTokenBudgetStatus,
    build_ai_status_report, configured_capabilities_map, read_daily_token_usage_readonly,
};
