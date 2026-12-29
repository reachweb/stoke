//! Editorial AI agents, multimodal media intelligence, and calibrated classification services
//! (`R8.1` Wave 3).
//!
//! All `laravel::ai` invocations in Stoke flow through these services and [`crate::compat::ai`]
//! so domain crates (`crates/stoke-*`) remain 100% free of `laravel-rust`, capability guards
//! fail closed (`503 ai_not_configured` / `403 ai_capability_disabled`), and token budgets are
//! enforced uniformly via [`crate::compat::ai::StokeTokenBudgetMiddleware`].

pub mod agents;
pub mod classify;
pub mod media;
pub mod tools;

use laravel::ai::Usage;
use laravel::http::{Response, StatusCode};
use serde_json::{Map, Value, json};
use stoke_core::validation::ValidationDiagnostic;
use stoke_media::MediaError;
use thiserror::Error;

use crate::compat::ai::{AiAttachmentError, AiUnavailable, has_daily_token_budget_remaining};
use crate::http::errors::{cp_json_error, cp_json_error_with};

/// Unified error type shared across Wave 3 AI agents, media services, classification services,
/// durable workflows, and CP JSON handlers.
#[derive(Debug, Error)]
pub enum AiServiceError {
    /// Master AI switch off, provider credentials missing (`503`), or capability toggle off (`403`).
    #[error(transparent)]
    Unavailable(#[from] AiUnavailable),

    /// Asset attachment validation/loading failure (`400`/`404`/`413`/`422`).
    #[error(transparent)]
    Attachment(#[from] AiAttachmentError),

    /// Media storage or sniff/dimension-cap failure (`400`/`404`/`409`/`413`/`422`).
    #[error(transparent)]
    Media(#[from] MediaError),

    /// Workspace daily AI token budget exhausted (`StokeTokenBudgetMiddleware` halted execution).
    #[error("daily workspace AI token budget exhausted")]
    BudgetExhausted,

    /// Invalid caller input (`422 Unprocessable Entity`).
    #[error("{message}")]
    InvalidInput {
        /// Optional field path associated with the invalid input.
        field: Option<String>,
        /// Client-safe validation message.
        message: String,
    },

    /// Requested target resource was not found (`404 Not Found`).
    #[error("{message}")]
    NotFound {
        /// Client-safe not-found message.
        message: String,
    },

    /// Conflict with existing CMS state, e.g. duplicate localization (`409 Conflict`).
    #[error("{message}")]
    Conflict {
        /// Canonical snake_case error code.
        code: &'static str,
        /// Client-safe conflict description.
        message: String,
        /// Optional existing resource ID.
        existing_id: Option<String>,
    },

    /// Blueprint or V2.4 readback validation failed even after self-healing retry (`422`).
    #[error("{message}")]
    ValidationFailed {
        /// Summary description.
        message: String,
        /// Structured `stoke-core` validation diagnostics.
        diagnostics: Vec<ValidationDiagnostic>,
    },

    /// Underlying `laravel::ai` provider, schema decoding, or runtime failure.
    #[error("AI provider request failed: {0}")]
    Provider(String),

    /// Content store or operational persistence error.
    #[error("CMS persistence failed: {0}")]
    Internal(String),
}

impl AiServiceError {
    /// Constructs a `422` invalid-input error.
    #[must_use]
    pub fn invalid_input(field: Option<&str>, message: impl Into<String>) -> Self {
        Self::InvalidInput {
            field: field.map(str::to_owned),
            message: message.into(),
        }
    }

    /// Constructs a `404` not-found error.
    #[must_use]
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound {
            message: message.into(),
        }
    }

    /// Constructs a redacted upstream provider error so secrets (Bearer tokens, API keys,
    /// URL userinfo, or credential headers) never leak into logs, workflow tables, or CLI output.
    #[must_use]
    pub fn provider(err: impl std::fmt::Display) -> Self {
        Self::Provider(crate::services::ai_audit::sanitize_error(&err.to_string()))
    }

    /// Maps this error to a private, non-cacheable CP JSON error response
    /// (`Cache-Control: private, no-store`, `X-Content-Type-Options: nosniff`) without leaking
    /// provider secrets or internal stack details.
    pub fn into_cp_response(&self) -> Response {
        match self {
            Self::Unavailable(err) => err.into_cp_response(),
            Self::Attachment(err) => {
                cp_json_error(err.status_code(), err.error_code(), err.to_string())
            }
            Self::Media(err) => map_media_error_to_cp_response(err),
            Self::BudgetExhausted => cp_json_error(
                StatusCode::TOO_MANY_REQUESTS,
                "ai_budget_exhausted",
                "The workspace daily AI token budget has been exhausted.",
            ),
            Self::InvalidInput { field, message } => {
                let mut extra = Map::new();
                if let Some(f) = field {
                    extra.insert("field".to_owned(), Value::String(f.clone()));
                }
                cp_json_error_with(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_input",
                    message.clone(),
                    extra,
                )
            }
            Self::NotFound { message } => {
                cp_json_error(StatusCode::NOT_FOUND, "not_found", message.clone())
            }
            Self::Conflict {
                code,
                message,
                existing_id,
            } => {
                let mut extra = Map::new();
                if let Some(id) = existing_id {
                    extra.insert("existingEntryId".to_owned(), Value::String(id.clone()));
                }
                cp_json_error_with(StatusCode::CONFLICT, code, message.clone(), extra)
            }
            Self::ValidationFailed {
                message,
                diagnostics,
            } => {
                let mut extra = Map::new();
                extra.insert(
                    "diagnostics".to_owned(),
                    serde_json::to_value(diagnostics).unwrap_or_else(|_| json!([])),
                );
                cp_json_error_with(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "blueprint_validation_failed",
                    message.clone(),
                    extra,
                )
            }
            Self::Provider(err) => {
                let safe = crate::services::ai_audit::sanitize_error(err);
                tracing::warn!(target: "stoke::ai", error = %safe, "AI provider error");
                cp_json_error(
                    StatusCode::BAD_GATEWAY,
                    "ai_provider_error",
                    "The configured AI provider failed to complete the request.",
                )
            }
            Self::Internal(err) => {
                let safe = crate::services::ai_audit::sanitize_error(err);
                tracing::error!(target: "stoke::ai", error = %safe, "AI service internal error");
                cp_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "An internal error occurred while processing the AI request.",
                )
            }
        }
    }
}

fn map_media_error_to_cp_response(err: &MediaError) -> Response {
    match err {
        MediaError::InvalidPath(_) => {
            cp_json_error(StatusCode::BAD_REQUEST, "invalid_path", err.to_string())
        }
        MediaError::AssetNotFound(_) => {
            cp_json_error(StatusCode::NOT_FOUND, "asset_not_found", err.to_string())
        }
        MediaError::FileTooLarge { .. } => cp_json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            err.to_string(),
        ),
        MediaError::EmptyUpload => cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "empty_upload",
            err.to_string(),
        ),
        MediaError::DisallowedMimeType { .. } => cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "disallowed_mime_type",
            err.to_string(),
        ),
        MediaError::MimeMismatch { .. } => cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "mime_mismatch",
            err.to_string(),
        ),
        MediaError::UnsafeSvg(_) => cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsafe_svg",
            err.to_string(),
        ),
        MediaError::DimensionsExceeded { .. } => cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "dimensions_exceeded",
            err.to_string(),
        ),
        MediaError::UnsupportedImageDimensions(_) => cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_image_dimensions",
            err.to_string(),
        ),
        MediaError::AssetAlreadyExists(_) => cp_json_error(
            StatusCode::CONFLICT,
            "asset_already_exists",
            err.to_string(),
        ),
        MediaError::InvalidFocalPoint { .. } | MediaError::SidecarParse(_) => cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_metadata",
            err.to_string(),
        ),
        MediaError::AssetReferenced { .. } => {
            cp_json_error(StatusCode::CONFLICT, "asset_referenced", err.to_string())
        }
        MediaError::EtagMismatch { .. } => cp_json_error(
            StatusCode::CONFLICT,
            "etag_mismatch",
            "Asset metadata was modified concurrently; please refresh and retry.".to_owned(),
        ),
        MediaError::SidecarSerialize(_) | MediaError::Storage(_) | MediaError::Io(_) => {
            tracing::error!(target: "stoke::ai::media", error = %err, "AI media storage error");
            cp_json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "media_storage_error",
                "Failed to persist media asset.",
            )
        }
    }
}

/// Fails fast with [`AiServiceError::BudgetExhausted`] when today's recorded workspace token
/// spend has already reached `config.daily_token_budget`, avoiding wasted prompts across agents,
/// classifiers, and multimodal providers (while [`crate::compat::ai::StokeTokenBudgetMiddleware`]
/// continues enforcing per-step ceilings and mid-run halts inside `Agent` loops).
pub(crate) async fn ensure_daily_budget_available(
    config: &stoke_core::config::AiConfig,
) -> Result<(), AiServiceError> {
    match has_daily_token_budget_remaining(config).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(AiServiceError::BudgetExhausted),
        Err(err) => Err(AiServiceError::Internal(format!(
            "failed to check daily AI token budget: {err}"
        ))),
    }
}

/// Truncates `text` cleanly on a Unicode scalar boundary to at most `max_chars` characters,
/// appending an ellipsis marker if truncated.
pub(crate) fn truncate_prompt_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// Normalizes a candidate slug/filename stem into lowercase ASCII `[a-z0-9-]` without
/// leading, trailing, or consecutive hyphens, returning `None` if empty or over 160 chars.
#[must_use]
pub fn sanitize_slug(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch.is_whitespace())
            && !out.is_empty()
            && !out.ends_with('-')
        {
            out.push('-');
        }
    }
    let cleaned = out.trim_matches('-').to_owned();
    if cleaned.is_empty() || cleaned.len() > 160 {
        None
    } else {
        Some(cleaned)
    }
}

/// Resolves the effective primary text provider and ordered fallback provider list from live
/// workspace [`stoke_core::config::AiConfig`] and an optional [`laravel::config::ai::Ai`], never
/// returning the synthetic `"stoke-default"` failover name so runtime provider switches resolve
/// cleanly against the boot-time [`laravel::ai::Registry`].
///
/// Works seamlessly with `laravel::ai::fake()` / `Agent::fake()` because active test fakes
/// intercept prompts before provider registry resolution.
#[must_use]
pub(crate) fn resolve_agent_provider_and_fallbacks(
    stoke_ai: &stoke_core::config::AiConfig,
    ai_config: Option<&laravel::config::ai::Ai>,
) -> (Option<String>, Vec<String>) {
    let mut primary: Option<String> = stoke_ai
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != stoke_core::config::INTERNAL_AI_FAILOVER_PROVIDER_NAME)
        .map(str::to_owned);

    let mut fallbacks: Vec<String> = Vec::new();

    if primary.is_none()
        && let Some(ai_cfg) = ai_config
    {
        let default_name = ai_cfg.default.trim();
        if let Some(laravel::config::ai::ProviderConfig::Failover(failover)) =
            ai_cfg.provider(default_name)
        {
            for target in failover.providers.iter().map(|s| s.trim()).filter(|s| {
                !s.is_empty() && *s != stoke_core::config::INTERNAL_AI_FAILOVER_PROVIDER_NAME
            }) {
                if primary.is_none() {
                    primary = Some(target.to_owned());
                } else if primary.as_deref() != Some(target)
                    && !fallbacks.iter().any(|seen| seen == target)
                {
                    fallbacks.push(target.to_owned());
                }
            }
        } else if !default_name.is_empty()
            && default_name != stoke_core::config::INTERNAL_AI_FAILOVER_PROVIDER_NAME
        {
            primary = Some(default_name.to_owned());
        }
    }

    for fb in &stoke_ai.fallback_providers {
        let trimmed = fb.trim();
        if !trimmed.is_empty()
            && trimmed != stoke_core::config::INTERNAL_AI_FAILOVER_PROVIDER_NAME
            && primary.as_deref() != Some(trimmed)
            && !fallbacks.iter().any(|seen| seen == trimmed)
        {
            fallbacks.push(trimmed.to_owned());
        }
    }

    (primary, fallbacks)
}

/// Resolves the live workspace's effective primary text provider and ordered fallback providers by
/// deriving an updated [`laravel::config::ai::Ai`] from the booted env baseline (when inside a
/// `laravel::context::Context`) and `stoke_config`.
#[must_use]
pub(crate) fn resolve_live_agent_provider_and_fallbacks(
    stoke_config: &stoke_core::config::StokeConfig,
) -> (Option<String>, Vec<String>) {
    let effective_ai = if laravel::context::Context::current().is_some() {
        let app_cfg = laravel::config();
        let boot_ai = app_cfg.section::<laravel::config::ai::Ai>();
        Some(
            crate::compat::ai::build_ai_config_for_workspace(boot_ai, stoke_config)
                .unwrap_or_else(|_| boot_ai.clone()),
        )
    } else {
        None
    };
    resolve_agent_provider_and_fallbacks(&stoke_config.ai, effective_ai.as_ref())
}

/// Applies resolved primary provider and ordered fallback providers onto
/// [`laravel::ai::AgentOptions`].
#[must_use]
pub(crate) fn apply_provider_to_agent_options(
    mut opts: laravel::ai::AgentOptions,
    provider: Option<&str>,
    fallbacks: &[String],
) -> laravel::ai::AgentOptions {
    if let Some(p) = provider
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != stoke_core::config::INTERNAL_AI_FAILOVER_PROVIDER_NAME)
    {
        opts = opts.provider(p.to_owned());
    }
    for fb in fallbacks {
        let trimmed = fb.trim();
        if !trimmed.is_empty() && trimmed != stoke_core::config::INTERNAL_AI_FAILOVER_PROVIDER_NAME
        {
            opts = opts.fallback(trimmed.to_owned());
        }
    }
    opts
}

/// Resolves an explicit provider override for a capability (`Classification`, `Images`, `Audio`,
/// `Transcription`) from `ai_config` whenever it differs from the booted
/// `laravel::config().section::<Ai>()` default, never returning the synthetic `"stoke-default"`
/// failover name.
#[must_use]
pub(crate) fn resolve_capability_provider(
    ai_config: &laravel::config::ai::Ai,
    capability: crate::compat::ai::AiCapability,
) -> Option<String> {
    let raw = crate::compat::ai::provider_name_for_capability(ai_config, capability).trim();
    if raw.is_empty() {
        return None;
    }

    let resolved = if raw == stoke_core::config::INTERNAL_AI_FAILOVER_PROVIDER_NAME {
        match ai_config.provider(raw) {
            Some(laravel::config::ai::ProviderConfig::Failover(failover)) => failover
                .providers
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .find(|name| {
                    !name.is_empty()
                        && *name != stoke_core::config::INTERNAL_AI_FAILOVER_PROVIDER_NAME
                        && crate::compat::ai::ai_provider_supports_capability(
                            ai_config, name, capability,
                        )
                })
                .map(str::to_owned),
            _ => None,
        }
    } else {
        Some(raw.to_owned())
    }?;

    if laravel::context::Context::current().is_some() {
        let app_cfg = laravel::config();
        let boot_ai = app_cfg.section::<laravel::config::ai::Ai>();
        let boot_provider =
            crate::compat::ai::provider_name_for_capability(boot_ai, capability).trim();
        if resolved == boot_provider {
            return None;
        }
    }

    Some(resolved)
}

/// Accumulates token usage from `delta` into `acc` using saturating arithmetic.
pub(crate) fn merge_usage(acc: &mut Usage, delta: &Usage) {
    acc.input_tokens = acc.input_tokens.saturating_add(delta.input_tokens);
    acc.output_tokens = acc.output_tokens.saturating_add(delta.output_tokens);
    if let Some(cr) = delta.cache_read_input_tokens {
        acc.cache_read_input_tokens =
            Some(acc.cache_read_input_tokens.unwrap_or(0).saturating_add(cr));
    }
    if let Some(cw) = delta.cache_write_input_tokens {
        acc.cache_write_input_tokens =
            Some(acc.cache_write_input_tokens.unwrap_or(0).saturating_add(cw));
    }
    if let Some(rt) = delta.reasoning_tokens {
        acc.reasoning_tokens = Some(acc.reasoning_tokens.unwrap_or(0).saturating_add(rt));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laravel::config::ai::{Ai, ProviderConfig};
    use stoke_core::config::{AiConfig, INTERNAL_AI_FAILOVER_PROVIDER_NAME};

    #[test]
    fn resolve_agent_provider_preserves_failover_secondary_targets_before_stoke_fallbacks() {
        let mut ai_cfg = Ai {
            default: INTERNAL_AI_FAILOVER_PROVIDER_NAME.to_owned(),
            ..Ai::default()
        };
        ai_cfg.add_provider(
            INTERNAL_AI_FAILOVER_PROVIDER_NAME,
            ProviderConfig::failover(vec![
                "anthropic".to_owned(),
                "openai".to_owned(),
                "anthropic".to_owned(),
                INTERNAL_AI_FAILOVER_PROVIDER_NAME.to_owned(),
            ]),
        );

        let stoke_ai = AiConfig {
            provider: None,
            fallback_providers: vec!["openai".to_owned(), "gemini".to_owned()],
            ..AiConfig::default()
        };

        let (primary, fallbacks) = resolve_agent_provider_and_fallbacks(&stoke_ai, Some(&ai_cfg));
        assert_eq!(primary.as_deref(), Some("anthropic"));
        assert_eq!(fallbacks, vec!["openai".to_owned(), "gemini".to_owned()]);
    }

    #[test]
    fn resolve_agent_provider_unpacks_named_failover_default_provider() {
        let mut ai_cfg = Ai {
            default: "primary_failover".to_owned(),
            ..Ai::default()
        };
        ai_cfg.add_provider(
            "primary_failover",
            ProviderConfig::failover(vec!["anthropic".to_owned(), "openai".to_owned()]),
        );

        let stoke_ai = AiConfig {
            provider: None,
            fallback_providers: vec!["gemini".to_owned()],
            ..AiConfig::default()
        };

        let (primary, fallbacks) = resolve_agent_provider_and_fallbacks(&stoke_ai, Some(&ai_cfg));
        assert_eq!(primary.as_deref(), Some("anthropic"));
        assert_eq!(fallbacks, vec!["openai".to_owned(), "gemini".to_owned()]);
    }
}
