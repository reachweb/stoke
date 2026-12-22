//! `laravel::config::ai::Ai` boot wiring, provider capability inspection, and fail-closed guards.

use std::collections::BTreeMap;
use std::fmt;

use laravel::ai::Model;
use laravel::config::ai::{Ai, ProviderConfig};
use laravel::config::{Config, Env};
use laravel::http::{IntoResponse, Response, StatusCode};
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use stoke_core::config::{
    AiConfig, AiModelTier, INTERNAL_AI_FAILOVER_PROVIDER_NAME, MAX_AI_EMBEDDING_CACHE_TTL_DAYS,
    StokeConfig,
};
use thiserror::Error;

use crate::http::errors::cp_json_error;

/// Default Ollama base URL used by `laravel::config::ai::OpenAiCompatible::ollama()`.
const DEFAULT_OLLAMA_BASE_URL: &str = "http://localhost:11434/v1";

/// Default Ollama model used by `laravel::config::ai::OpenAiCompatible::ollama()`.
const DEFAULT_OLLAMA_MODEL: &str = "llama3.2";

/// High-level AI capability categories guarded by [`ensure_ai_capability`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiCapability {
    /// Text generation, structured output, and tool-using agents.
    Text,
    /// Vector embeddings generation for semantic/hybrid search.
    Embeddings,
    /// Calibrated classification, scoring, and taxonomy suggestions.
    Classification,
    /// AI image generation.
    Images,
    /// Speech / article audio narration synthesis (TTS).
    Audio,
    /// Audio transcription (STT).
    Transcription,
}

impl AiCapability {
    /// All supported capabilities in deterministic display order.
    pub const ALL: [Self; 6] = [
        Self::Text,
        Self::Embeddings,
        Self::Classification,
        Self::Images,
        Self::Audio,
        Self::Transcription,
    ];

    /// Canonical snake_case identifier for this capability.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Embeddings => "embeddings",
            Self::Classification => "classification",
            Self::Images => "images",
            Self::Audio => "audio",
            Self::Transcription => "transcription",
        }
    }
}

impl fmt::Display for AiCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Converts Stoke's context-free [`AiModelTier`] into `laravel::ai::Model`.
#[must_use]
pub const fn model_tier_to_laravel(tier: AiModelTier) -> Model {
    match tier {
        AiModelTier::Cheapest => Model::Cheapest,
        AiModelTier::Balanced => Model::Balanced,
        AiModelTier::Smartest => Model::Smartest,
    }
}

/// Fail-closed error returned by [`ensure_ai_capability`] and [`ensure_ai_alt_text_enabled`]
/// when AI or a specific capability is disabled or lacks configured provider credentials.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AiUnavailable {
    /// AI is disabled globally or the selected provider for `capability` has no credentials.
    #[error("{message}")]
    NotConfigured {
        /// Capability that was requested.
        capability: AiCapability,
        /// Configured provider name for this capability.
        provider: String,
        /// Safe client-facing explanation (never contains secrets).
        message: String,
    },

    /// AI is enabled globally, but the specific capability is disabled by workspace policy.
    #[error("{message}")]
    CapabilityDisabled {
        /// Capability blocked by `config/stoke.yaml` / `STOKE_AI_*`.
        capability: AiCapability,
        /// Safe client-facing explanation.
        message: String,
    },
}

impl AiUnavailable {
    /// HTTP status code (`503` for `ai_not_configured`, `403` for `ai_capability_disabled`).
    #[must_use]
    pub const fn status_code(&self) -> StatusCode {
        match self {
            Self::NotConfigured { .. } => StatusCode::SERVICE_UNAVAILABLE,
            Self::CapabilityDisabled { .. } => StatusCode::FORBIDDEN,
        }
    }

    /// Canonical snake_case JSON error code (`"ai_not_configured"` or `"ai_capability_disabled"`).
    #[must_use]
    pub const fn error_code(&self) -> &'static str {
        match self {
            Self::NotConfigured { .. } => "ai_not_configured",
            Self::CapabilityDisabled { .. } => "ai_capability_disabled",
        }
    }

    /// Safe client-facing message.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::NotConfigured { message, .. } | Self::CapabilityDisabled { message, .. } => {
                message
            }
        }
    }

    /// Converts this error into Stoke's standard Control Panel JSON error response
    /// (`Cache-Control: private, no-store`, `X-Content-Type-Options: nosniff`).
    pub fn into_cp_response(&self) -> Response {
        cp_json_error(self.status_code(), self.error_code(), self.message())
    }

    /// Converts this error into a status-preserving [`laravel::Error`] (`503` or `403`).
    pub fn into_laravel_error(self) -> laravel::Error {
        laravel::Error::new(self.status_code().as_u16(), self)
    }
}

impl IntoResponse for AiUnavailable {
    fn into_response(self) -> Response {
        self.into_cp_response()
    }
}

/// Wires `laravel::config::ai::Ai::from_env(env)` together with Stoke's `config/stoke.yaml` /
/// `STOKE_AI_*` settings (primary provider override, automatic `ProviderConfig::failover(...)`
/// under `"stoke-default"`, and `embeddings_cache`), never logging or serializing API keys.
pub(crate) fn configure_laravel_ai_from_stoke(
    config: &mut Config,
    env: &Env,
    stoke_config: &StokeConfig,
) -> Result<(), String> {
    let mut ai = Ai::from_env(env);
    apply_stoke_ai_overrides(&mut ai, stoke_config, |key| {
        env.get::<String>(key)
            .map(|val| val.trim().is_empty())
            .unwrap_or(true)
    })?;
    config.set(ai);
    Ok(())
}

/// Derives an [`Ai`] provider configuration for an explicitly loaded workspace (`--path <DIR>`)
/// by overlaying `stoke_config.ai` (primary provider, fallback chain, capability routing, and
/// embeddings cache) onto a clone of the process's env-loaded `base` [`Ai`] config without
/// touching global process state or exposing secrets.
pub fn build_ai_config_for_workspace(
    base: &Ai,
    stoke_config: &StokeConfig,
) -> Result<Ai, String> {
    let mut ai = base.clone();
    let base_default = base.default.clone();
    apply_stoke_ai_overrides(&mut ai, stoke_config, |key| match key {
        "AI_EMBEDDINGS_PROVIDER" => base.default_embeddings == base_default,
        "AI_CLASSIFICATION_PROVIDER" => base.default_classification == base_default,
        "AI_IMAGES_PROVIDER" => base.default_images == base_default,
        "AI_AUDIO_PROVIDER" => base.default_audio == base_default,
        "AI_TRANSCRIPTION_PROVIDER" => base.default_transcription == base_default,
        _ => true,
    })?;
    Ok(ai)
}

fn apply_stoke_ai_overrides(
    ai: &mut Ai,
    stoke_config: &StokeConfig,
    capability_uses_default: impl Fn(&str) -> bool,
) -> Result<(), String> {
    if let Some(ref primary) = stoke_config.ai.provider {
        if !ai.providers.contains_key(primary) {
            return Err(format!(
                "invalid Stoke AI configuration: unknown primary provider '{primary}'"
            ));
        }
        if matches!(ai.provider(primary), Some(ProviderConfig::Failover(_))) {
            return Err(format!(
                "invalid Stoke AI configuration: primary provider '{primary}' cannot be a failover provider"
            ));
        }
    }

    for fallback in &stoke_config.ai.fallback_providers {
        if !ai.providers.contains_key(fallback) {
            return Err(format!(
                "invalid Stoke AI configuration: unknown fallback provider '{fallback}'"
            ));
        }
        if matches!(ai.provider(fallback), Some(ProviderConfig::Failover(_))) {
            return Err(format!(
                "invalid Stoke AI configuration: fallback provider '{fallback}' cannot be a failover provider"
            ));
        }
    }

    let effective_primary = stoke_config
        .ai
        .provider
        .as_deref()
        .unwrap_or(ai.default.as_str())
        .to_owned();

    if !ai.providers.contains_key(&effective_primary) {
        return Err(format!(
            "invalid Stoke AI configuration: unknown default provider '{effective_primary}'"
        ));
    }

    if !stoke_config.ai.fallback_providers.is_empty() {
        let mut chain = Vec::with_capacity(1 + stoke_config.ai.fallback_providers.len());
        if let Some(ProviderConfig::Failover(existing)) = ai.provider(&effective_primary) {
            for target in &existing.providers {
                if !chain.iter().any(|seen| seen == target) {
                    chain.push(target.clone());
                }
            }
        } else {
            chain.push(effective_primary.clone());
        }

        for fallback in &stoke_config.ai.fallback_providers {
            if !chain.iter().any(|seen| seen == fallback) {
                chain.push(fallback.clone());
            }
        }

        if chain.len() > 1 {
            ai.add_provider(
                INTERNAL_AI_FAILOVER_PROVIDER_NAME,
                ProviderConfig::failover(chain),
            );
            ai.default = INTERNAL_AI_FAILOVER_PROVIDER_NAME.to_owned();
        } else {
            ai.default = effective_primary.clone();
        }
    } else if stoke_config.ai.provider.is_some() {
        ai.default = effective_primary.clone();
    }

    if let Some(ref primary) = stoke_config.ai.provider
        && let Some(primary_cfg) = ai.providers.get(primary)
    {
        if capability_uses_default("AI_EMBEDDINGS_PROVIDER")
            && provider_supports_capability(primary_cfg, AiCapability::Embeddings, &ai.providers)
        {
            ai.default_embeddings = primary.clone();
        }
        if capability_uses_default("AI_CLASSIFICATION_PROVIDER")
            && provider_supports_capability(
                primary_cfg,
                AiCapability::Classification,
                &ai.providers,
            )
        {
            ai.default_classification = primary.clone();
        }
        if capability_uses_default("AI_IMAGES_PROVIDER")
            && provider_supports_capability(primary_cfg, AiCapability::Images, &ai.providers)
        {
            ai.default_images = primary.clone();
        }
        if capability_uses_default("AI_AUDIO_PROVIDER")
            && provider_supports_capability(primary_cfg, AiCapability::Audio, &ai.providers)
        {
            ai.default_audio = primary.clone();
        }
        if capability_uses_default("AI_TRANSCRIPTION_PROVIDER")
            && provider_supports_capability(
                primary_cfg,
                AiCapability::Transcription,
                &ai.providers,
            )
        {
            ai.default_transcription = primary.clone();
        }
    }

    let ttl_days = stoke_config.ai.embeddings.cache_ttl_days;
    if ttl_days > 0 {
        let clamped_days = i64::from(ttl_days.min(MAX_AI_EMBEDDING_CACHE_TTL_DAYS));
        ai.embeddings_cache = ai.embeddings_cache.clone().ttl(clamped_days.days());
    }
    if stoke_config.ai.embeddings.enabled {
        if ttl_days > 0 {
            ai.embeddings_cache = ai
                .embeddings_cache
                .clone()
                .enabled(true)
                .individually(true);
        } else {
            ai.embeddings_cache = ai.embeddings_cache.clone().enabled(false);
        }
    }

    Ok(())
}

/// Returns the active provider name configured in `ai_config` for `capability`.
#[must_use]
pub fn provider_name_for_capability(ai_config: &Ai, capability: AiCapability) -> &str {
    match capability {
        AiCapability::Text => &ai_config.default,
        AiCapability::Embeddings => &ai_config.default_embeddings,
        AiCapability::Classification => &ai_config.default_classification,
        AiCapability::Images => &ai_config.default_images,
        AiCapability::Audio => &ai_config.default_audio,
        AiCapability::Transcription => &ai_config.default_transcription,
    }
}

/// Returns `true` when `stoke_ai` policy allows `capability` (assuming master `enabled` is on).
#[must_use]
pub const fn capability_policy_enabled(stoke_ai: &AiConfig, capability: AiCapability) -> bool {
    match capability {
        AiCapability::Text | AiCapability::Classification => true,
        AiCapability::Embeddings => stoke_ai.embeddings.enabled,
        AiCapability::Images => stoke_ai.media.image_generation_enabled,
        AiCapability::Audio => stoke_ai.media.audio_narration_enabled,
        AiCapability::Transcription => stoke_ai.media.transcription_enabled,
    }
}

/// Returns `true` if `provider_cfg` supports `capability` by delegating to `laravel-rust`'s
/// own [`ProviderConfig`] model accessors (preventing capability-matrix drift across upstream
/// `0.5.x` releases).
#[must_use]
pub fn provider_supports_capability(
    provider_cfg: &ProviderConfig,
    capability: AiCapability,
    all_providers: &BTreeMap<String, ProviderConfig>,
) -> bool {
    if let ProviderConfig::Failover(failover) = provider_cfg {
        // Upstream `laravel::ai` rejects failover providers for embeddings so document/query
        // vector spaces stay consistent on one embedding model.
        if capability == AiCapability::Embeddings {
            return false;
        }
        return failover.providers.iter().any(|target| {
            all_providers.get(target).is_some_and(|cfg| {
                !matches!(cfg, ProviderConfig::Failover(_))
                    && provider_supports_capability(cfg, capability, all_providers)
            })
        });
    }

    let has_non_empty = |model: Option<&str>| model.is_some_and(|m| !m.trim().is_empty());

    match capability {
        AiCapability::Text => {
            has_non_empty(provider_cfg.default_model())
                || matches!(provider_cfg, ProviderConfig::Custom(_))
        }
        AiCapability::Embeddings => has_non_empty(provider_cfg.embedding_model()),
        AiCapability::Classification => has_non_empty(provider_cfg.classification_model()),
        AiCapability::Images => has_non_empty(provider_cfg.image_model()),
        AiCapability::Audio => has_non_empty(provider_cfg.audio_model()),
        AiCapability::Transcription => has_non_empty(provider_cfg.transcription_model()),
    }
}

fn has_non_empty_key(key: Option<&String>) -> bool {
    key.map(String::as_str)
        .is_some_and(|k| !k.trim().is_empty())
}

fn is_provider_explicitly_selected(name: &str, ai_config: &Ai, stoke_ai: &AiConfig) -> bool {
    ai_config.default == name
        || ai_config.default_embeddings == name
        || ai_config.default_classification == name
        || ai_config.default_images == name
        || ai_config.default_audio == name
        || ai_config.default_transcription == name
        || stoke_ai.provider.as_deref() == Some(name)
        || stoke_ai.fallback_providers.iter().any(|p| p == name)
}

/// Returns `true` when `provider_cfg` has credentials configured (or is an explicitly targeted
/// keyless local endpoint such as Ollama). Never inspects or returns secret values.
#[must_use]
pub fn is_provider_configured(
    name: &str,
    provider_cfg: &ProviderConfig,
    ai_config: &Ai,
    stoke_ai: &AiConfig,
) -> bool {
    match provider_cfg {
        ProviderConfig::Anthropic(c) => has_non_empty_key(c.api_key.as_ref()),
        ProviderConfig::OpenAi(c) => has_non_empty_key(c.api_key.as_ref()),
        ProviderConfig::Gemini(c) => has_non_empty_key(c.api_key.as_ref()),
        ProviderConfig::LaravelCloud(c) => has_non_empty_key(c.api_key.as_ref()),
        ProviderConfig::TypeSafe(c) => has_non_empty_key(c.api_key.as_ref()),
        ProviderConfig::ElevenLabs(c) => has_non_empty_key(c.api_key.as_ref()),
        ProviderConfig::Xai(c) => has_non_empty_key(c.api_key.as_ref()),
        ProviderConfig::OpenAiCompatible(c) => {
            if has_non_empty_key(c.api_key.as_ref()) {
                return true;
            }
            if c.base_url.trim().is_empty() {
                return false;
            }
            if name == "ollama" {
                c.base_url != DEFAULT_OLLAMA_BASE_URL
                    || c.default_model != DEFAULT_OLLAMA_MODEL
                    || is_provider_explicitly_selected("ollama", ai_config, stoke_ai)
            } else {
                true
            }
        }
        ProviderConfig::Custom(_) => true,
        ProviderConfig::Failover(f) => f.providers.iter().any(|target| {
            ai_config.provider(target).is_some_and(|cfg| {
                !matches!(cfg, ProviderConfig::Failover(_))
                    && is_provider_configured(target, cfg, ai_config, stoke_ai)
            })
        }),
        _ => false,
    }
}

pub(super) fn is_capability_provider_ready(
    provider_name: &str,
    capability: AiCapability,
    ai_config: &Ai,
    stoke_ai: &AiConfig,
) -> bool {
    let Some(cfg) = ai_config.provider(provider_name) else {
        return false;
    };
    match cfg {
        ProviderConfig::Failover(f) => {
            if capability == AiCapability::Embeddings {
                return false;
            }
            f.providers.iter().any(|target| {
                ai_config.provider(target).is_some_and(|target_cfg| {
                    !matches!(target_cfg, ProviderConfig::Failover(_))
                        && provider_supports_capability(target_cfg, capability, &ai_config.providers)
                        && is_provider_configured(target, target_cfg, ai_config, stoke_ai)
                })
            })
        }
        other => {
            provider_supports_capability(other, capability, &ai_config.providers)
                && is_provider_configured(provider_name, other, ai_config, stoke_ai)
        }
    }
}

/// Fail-closed capability guard executed before any AI SDK call.
///
/// - Returns `503 ai_not_configured` when `stoke_config.ai.enabled` is `false` or when the routed
///   provider for `capability` lacks credentials or does not support `capability`.
/// - Returns `403 ai_capability_disabled` when `stoke_config.ai.enabled` is `true` but the
///   specific capability switch (embeddings, image generation, audio narration, transcription) is
///   turned off in workspace policy.
pub fn ensure_ai_capability(
    stoke_config: &StokeConfig,
    ai_config: &Ai,
    capability: AiCapability,
) -> Result<(), AiUnavailable> {
    let provider = provider_name_for_capability(ai_config, capability);

    if !stoke_config.ai.enabled {
        return Err(AiUnavailable::NotConfigured {
            capability,
            provider: provider.to_owned(),
            message: "AI features are not enabled for this workspace (set ai.enabled: true or STOKE_AI_ENABLED=true).".to_owned(),
        });
    }

    if !capability_policy_enabled(&stoke_config.ai, capability) {
        return Err(AiUnavailable::CapabilityDisabled {
            capability,
            message: format!(
                "AI capability '{capability}' is disabled by workspace configuration."
            ),
        });
    }

    if !is_capability_provider_ready(provider, capability, ai_config, &stoke_config.ai) {
        return Err(AiUnavailable::NotConfigured {
            capability,
            provider: provider.to_owned(),
            message: format!(
                "AI provider '{provider}' is not configured with credentials for '{capability}'."
            ),
        });
    }

    Ok(())
}

/// Fail-closed guard for multimodal asset alt-text / caption generation, enforcing both
/// `ai.media.alt_text_enabled` (`403 ai_capability_disabled`) and [`AiCapability::Text`]
/// readiness (`503 ai_not_configured`).
pub fn ensure_ai_alt_text_enabled(
    stoke_config: &StokeConfig,
    ai_config: &Ai,
) -> Result<(), AiUnavailable> {
    let provider = provider_name_for_capability(ai_config, AiCapability::Text);

    if !stoke_config.ai.enabled {
        return Err(AiUnavailable::NotConfigured {
            capability: AiCapability::Text,
            provider: provider.to_owned(),
            message: "AI features are not enabled for this workspace (set ai.enabled: true or STOKE_AI_ENABLED=true).".to_owned(),
        });
    }

    if !stoke_config.ai.media.alt_text_enabled {
        return Err(AiUnavailable::CapabilityDisabled {
            capability: AiCapability::Text,
            message: "AI asset alt-text generation is disabled by workspace configuration."
                .to_owned(),
        });
    }

    ensure_ai_capability(stoke_config, ai_config, AiCapability::Text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::ai::AiStatusReport;

    #[test]
    fn ensure_ai_capability_fails_closed_for_disabled_and_unconfigured_providers() {
        let env = Env::from_iter([("APP_ENV", "testing")]);
        let ai_cfg = Ai::from_env(&env);
        let mut stoke_cfg = StokeConfig::default();

        // 1. Default `enabled: false` returns 503 ai_not_configured.
        let err = ensure_ai_capability(&stoke_cfg, &ai_cfg, AiCapability::Text).unwrap_err();
        assert_eq!(err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.error_code(), "ai_not_configured");

        // 2. Enabled globally, missing API key -> 503 ai_not_configured.
        stoke_cfg.ai.enabled = true;
        let err = ensure_ai_capability(&stoke_cfg, &ai_cfg, AiCapability::Text).unwrap_err();
        assert_eq!(err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.error_code(), "ai_not_configured");

        // 3. Enabled globally, policy-disabled capability -> 403 ai_capability_disabled.
        for disabled_cap in [
            AiCapability::Embeddings,
            AiCapability::Images,
            AiCapability::Audio,
            AiCapability::Transcription,
        ] {
            let err = ensure_ai_capability(&stoke_cfg, &ai_cfg, disabled_cap).unwrap_err();
            assert_eq!(err.status_code(), StatusCode::FORBIDDEN);
            assert_eq!(err.error_code(), "ai_capability_disabled");
        }

        // 4. With OPENAI_API_KEY + provider=openai, text works while policy-disabled images still returns 403.
        let env_with_key = Env::from_iter([("OPENAI_API_KEY", "sk-test-secret-never-logged")]);
        let mut cfg = Config::default();
        stoke_cfg.ai.provider = Some("openai".to_owned());
        configure_laravel_ai_from_stoke(&mut cfg, &env_with_key, &stoke_cfg)
            .expect("valid openai config");
        let resolved_ai = cfg.section::<Ai>();

        ensure_ai_capability(&stoke_cfg, resolved_ai, AiCapability::Text)
            .expect("text ready with openai key");
        ensure_ai_alt_text_enabled(&stoke_cfg, resolved_ai)
            .expect("alt-text ready when enabled");

        stoke_cfg.ai.media.alt_text_enabled = false;
        let alt_err = ensure_ai_alt_text_enabled(&stoke_cfg, resolved_ai).unwrap_err();
        assert_eq!(alt_err.status_code(), StatusCode::FORBIDDEN);
        assert_eq!(alt_err.error_code(), "ai_capability_disabled");

        let img_disabled =
            ensure_ai_capability(&stoke_cfg, resolved_ai, AiCapability::Images).unwrap_err();
        assert_eq!(img_disabled.status_code(), StatusCode::FORBIDDEN);
        assert_eq!(img_disabled.error_code(), "ai_capability_disabled");

        // Enabling image generation now passes because openai supports images and has a key.
        stoke_cfg.ai.media.image_generation_enabled = true;
        ensure_ai_capability(&stoke_cfg, resolved_ai, AiCapability::Images)
            .expect("images ready once policy enabled");

        // Status report must NEVER contain the API key.
        let report = AiStatusReport::from_configs(
            &stoke_cfg,
            resolved_ai,
            "2026-12-22".to_owned(),
            0,
            Some(0),
            true,
        );
        let serialized = serde_json::to_string(&report).expect("serialize status report");
        assert!(!serialized.contains("sk-test-secret-never-logged"));
        assert!(report.active_providers.contains(&"openai".to_owned()));
        assert!(!report.alt_text_enabled);
        assert_eq!(report.configured_capabilities.get("text"), Some(&true));
        assert_eq!(report.configured_capabilities.get("images"), Some(&true));
    }

    #[test]
    fn configure_laravel_ai_wires_failover_and_embeddings_cache() {
        let env = Env::from_iter([
            ("ANTHROPIC_API_KEY", "sk-ant-test"),
            ("OPENAI_API_KEY", "sk-openai-test"),
        ]);
        let mut stoke_cfg = StokeConfig::default();
        stoke_cfg.ai.enabled = true;
        stoke_cfg.ai.provider = Some("anthropic".to_owned());
        stoke_cfg.ai.fallback_providers = vec!["openai".to_owned(), "gemini".to_owned()];
        stoke_cfg.ai.embeddings.enabled = true;
        stoke_cfg.ai.embeddings.cache_ttl_days = 14;

        let mut cfg = Config::default();
        configure_laravel_ai_from_stoke(&mut cfg, &env, &stoke_cfg).expect("configure ai");
        let ai = cfg.section::<Ai>();

        assert_eq!(ai.default, INTERNAL_AI_FAILOVER_PROVIDER_NAME);
        let Some(ProviderConfig::Failover(failover)) = ai.provider(INTERNAL_AI_FAILOVER_PROVIDER_NAME)
        else {
            panic!("expected stoke-default failover provider");
        };
        assert_eq!(
            failover.providers,
            vec![
                "anthropic".to_owned(),
                "openai".to_owned(),
                "gemini".to_owned()
            ]
        );
        assert!(ai.embeddings_cache.enabled);
        assert!(ai.embeddings_cache.individually);
        assert_eq!(
            std::time::Duration::from(ai.embeddings_cache.ttl),
            std::time::Duration::from_secs(14 * 24 * 60 * 60)
        );
    }

    #[test]
    fn configure_laravel_ai_rejects_unknown_provider() {
        let env = Env::from_iter([("APP_ENV", "testing")]);
        let mut stoke_cfg = StokeConfig::default();
        stoke_cfg.ai.provider = Some("nonexistent".to_owned());

        let mut cfg = Config::default();
        let err = configure_laravel_ai_from_stoke(&mut cfg, &env, &stoke_cfg).unwrap_err();
        assert!(err.contains("unknown primary provider 'nonexistent'"));
    }
}
