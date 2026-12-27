//! `laravel::config::ai::Ai` boot wiring, provider capability inspection, and fail-closed guards.

use std::collections::BTreeMap;
use std::fmt;

use laravel::ai::{Modality, Model};
use laravel::config::ai::{Ai, ProviderConfig};
use laravel::config::{Config, Env};
use laravel::context::Context;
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

    /// Maps this capability to `laravel-rust v0.6.0`'s native [`Modality`] enum.
    #[must_use]
    pub const fn to_modality(self) -> Modality {
        match self {
            Self::Text => Modality::Text,
            Self::Embeddings => Modality::Embeddings,
            Self::Classification => Modality::Classification,
            Self::Images => Modality::Image,
            Self::Audio => Modality::Audio,
            Self::Transcription => Modality::Transcription,
        }
    }
}

impl From<AiCapability> for Modality {
    fn from(value: AiCapability) -> Self {
        value.to_modality()
    }
}

impl TryFrom<Modality> for AiCapability {
    type Error = Modality;

    fn try_from(value: Modality) -> Result<Self, Self::Error> {
        match value {
            Modality::Text => Ok(Self::Text),
            Modality::Embeddings => Ok(Self::Embeddings),
            Modality::Classification => Ok(Self::Classification),
            Modality::Image => Ok(Self::Images),
            Modality::Audio => Ok(Self::Audio),
            Modality::Transcription => Ok(Self::Transcription),
            other => Err(other),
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

/// Clean env-only [`Ai`] baseline captured during [`StokeCoreProvider::config`] before any
/// `config/stoke.yaml` overrides (`ai.provider`, `ai.fallback_providers` -> `"stoke-default"`,
/// capability routing, or `embeddings_cache`) are applied.
///
/// Storing the unmodified env baseline alongside the 5 explicit capability env-var flags lets
/// [`build_ai_config_for_workspace`] re-derive clean per-workspace or live-reloaded [`Ai`]
/// routing without leaking host `"stoke-default"` failover chains or dropping `images`/`audio`/
/// `transcription` routing when those defaults differ from `base.default`.
#[derive(Debug, Clone)]
pub struct AiEnvBaseline {
    /// Clean `Ai::from_env(env)` before any `StokeConfig` overlay.
    pub ai: Ai,
    /// Whether `AI_EMBEDDINGS_PROVIDER` was explicitly set (non-empty) in env.
    pub explicit_embeddings_provider: bool,
    /// Whether `AI_CLASSIFICATION_PROVIDER` was explicitly set (non-empty) in env.
    pub explicit_classification_provider: bool,
    /// Whether `AI_IMAGES_PROVIDER` was explicitly set (non-empty) in env.
    pub explicit_images_provider: bool,
    /// Whether `AI_AUDIO_PROVIDER` was explicitly set (non-empty) in env.
    pub explicit_audio_provider: bool,
    /// Whether `AI_TRANSCRIPTION_PROVIDER` was explicitly set (non-empty) in env.
    pub explicit_transcription_provider: bool,
}

fn is_env_explicitly_set(env: &Env, key: &str) -> bool {
    env.get::<String>(key)
        .is_some_and(|val| !val.trim().is_empty())
}

impl AiEnvBaseline {
    /// Captures the clean env-only [`Ai`] configuration and explicit capability env-var flags.
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        Self {
            ai: Ai::from_env(env),
            explicit_embeddings_provider: is_env_explicitly_set(env, "AI_EMBEDDINGS_PROVIDER"),
            explicit_classification_provider: is_env_explicitly_set(
                env,
                "AI_CLASSIFICATION_PROVIDER",
            ),
            explicit_images_provider: is_env_explicitly_set(env, "AI_IMAGES_PROVIDER"),
            explicit_audio_provider: is_env_explicitly_set(env, "AI_AUDIO_PROVIDER"),
            explicit_transcription_provider: is_env_explicitly_set(
                env,
                "AI_TRANSCRIPTION_PROVIDER",
            ),
        }
    }

    /// Returns `true` when `env_key` was NOT explicitly set in environment, allowing
    /// `stoke_config.ai.provider` to route that capability when supported.
    #[must_use]
    pub fn capability_uses_default(&self, env_key: &str) -> bool {
        match env_key {
            "AI_EMBEDDINGS_PROVIDER" => !self.explicit_embeddings_provider,
            "AI_CLASSIFICATION_PROVIDER" => !self.explicit_classification_provider,
            "AI_IMAGES_PROVIDER" => !self.explicit_images_provider,
            "AI_AUDIO_PROVIDER" => !self.explicit_audio_provider,
            "AI_TRANSCRIPTION_PROVIDER" => !self.explicit_transcription_provider,
            _ => true,
        }
    }
}

/// Returns the booted application's [`AiEnvBaseline`] when running inside an active
/// [`laravel::context::Context`] whose `StokeCoreProvider::config` registered it.
#[must_use]
pub fn current_ai_env_baseline() -> Option<AiEnvBaseline> {
    Context::current()?;
    let cfg = laravel::config();
    cfg.get::<AiEnvBaseline>().cloned()
}

/// Wires `laravel::config::ai::Ai::from_env(env)` together with Stoke's `config/stoke.yaml` /
/// `STOKE_AI_*` settings (primary provider override, automatic `ProviderConfig::failover(...)`
/// under `"stoke-default"`, and `embeddings_cache`), storing the clean [`AiEnvBaseline`] on
/// `config` (and returning it for container registration) while never logging or serializing API keys.
pub(crate) fn configure_laravel_ai_from_stoke(
    config: &mut Config,
    env: &Env,
    stoke_config: &StokeConfig,
) -> Result<AiEnvBaseline, String> {
    let baseline = AiEnvBaseline::from_env(env);
    let ai = build_ai_config_from_baseline(&baseline, stoke_config)?;
    config.set(baseline.clone());
    config.set(ai);
    Ok(baseline)
}

/// Derives an [`Ai`] provider configuration directly from a clean [`AiEnvBaseline`] and
/// `stoke_config.ai` without leaking any prior workspace's `"stoke-default"` failover chain.
pub fn build_ai_config_from_baseline(
    baseline: &AiEnvBaseline,
    stoke_config: &StokeConfig,
) -> Result<Ai, String> {
    let mut ai = baseline.ai.clone();
    apply_stoke_ai_overrides(&mut ai, stoke_config, |key| {
        baseline.capability_uses_default(key)
    })?;
    Ok(ai)
}

/// Derives an [`Ai`] provider configuration for an explicitly loaded workspace (`--path <DIR>`)
/// or live-reloaded `config/stoke.yaml` by overlaying `stoke_config.ai` (primary provider,
/// fallback chain, capability routing, and embeddings cache) onto the clean env-only
/// [`AiEnvBaseline`] (when available inside [`Context::current()`]) — or onto a safely sanitized
/// clone of `base` with `"stoke-default"` stripped in standalone unit tests — without touching
/// global process state or exposing secrets.
pub fn build_ai_config_for_workspace(base: &Ai, stoke_config: &StokeConfig) -> Result<Ai, String> {
    if let Some(baseline) = current_ai_env_baseline() {
        return build_ai_config_from_baseline(&baseline, stoke_config);
    }

    let env_defaults = Ai::from_env(&Env::default());
    let mut ai = base.clone();

    // Strip any host-injected `"stoke-default"` failover entry so a `--path` workspace with no
    // fallback chain never inherits the host workspace's failover provider.
    let stripped_primary = match ai.providers.remove(INTERNAL_AI_FAILOVER_PROVIDER_NAME) {
        Some(ProviderConfig::Failover(failover)) => failover
            .providers
            .into_iter()
            .find(|name| {
                ai.providers
                    .get(name)
                    .is_some_and(|cfg| !matches!(cfg, ProviderConfig::Failover(_)))
            })
            .unwrap_or_else(|| env_defaults.default.clone()),
        _ => env_defaults.default.clone(),
    };
    if ai.default == INTERNAL_AI_FAILOVER_PROVIDER_NAME {
        ai.default = stripped_primary;
    }
    if ai.default_embeddings == INTERNAL_AI_FAILOVER_PROVIDER_NAME {
        ai.default_embeddings = env_defaults.default_embeddings.clone();
    }
    if ai.default_classification == INTERNAL_AI_FAILOVER_PROVIDER_NAME {
        ai.default_classification = env_defaults.default_classification.clone();
    }
    if ai.default_images == INTERNAL_AI_FAILOVER_PROVIDER_NAME {
        ai.default_images = env_defaults.default_images.clone();
    }
    if ai.default_audio == INTERNAL_AI_FAILOVER_PROVIDER_NAME {
        ai.default_audio = env_defaults.default_audio.clone();
    }
    if ai.default_transcription == INTERNAL_AI_FAILOVER_PROVIDER_NAME {
        ai.default_transcription = env_defaults.default_transcription.clone();
    }

    let clean_default = ai.default.clone();
    let orig_embeddings = ai.default_embeddings.clone();
    let orig_classification = ai.default_classification.clone();
    let orig_images = ai.default_images.clone();
    let orig_audio = ai.default_audio.clone();
    let orig_transcription = ai.default_transcription.clone();

    apply_stoke_ai_overrides(&mut ai, stoke_config, |key| match key {
        "AI_EMBEDDINGS_PROVIDER" => {
            orig_embeddings == env_defaults.default_embeddings || orig_embeddings == clean_default
        }
        "AI_CLASSIFICATION_PROVIDER" => {
            orig_classification == env_defaults.default_classification
                || orig_classification == clean_default
        }
        "AI_IMAGES_PROVIDER" => {
            orig_images == env_defaults.default_images || orig_images == clean_default
        }
        "AI_AUDIO_PROVIDER" => {
            orig_audio == env_defaults.default_audio || orig_audio == clean_default
        }
        "AI_TRANSCRIPTION_PROVIDER" => {
            orig_transcription == env_defaults.default_transcription
                || orig_transcription == clean_default
        }
        _ => true,
    })?;
    Ok(ai)
}

/// Resolves the live [`Ai`] provider configuration for `stoke_config` against `base` (using the
/// clean [`AiEnvBaseline`] when available inside [`Context::current()`]), mapping any invalid
/// workspace provider configuration to a fail-closed `503 ai_not_configured` [`AiUnavailable`].
pub fn resolve_live_ai_config(base: &Ai, stoke_config: &StokeConfig) -> Result<Ai, AiUnavailable> {
    build_ai_config_for_workspace(base, stoke_config).map_err(|message| {
        let provider = stoke_config
            .ai
            .provider
            .as_deref()
            .unwrap_or(base.default.as_str())
            .to_owned();
        AiUnavailable::NotConfigured {
            capability: AiCapability::Text,
            provider,
            message,
        }
    })
}

/// Sanitizes any unregistered default provider names on `ai` back to `laravel-rust`'s built-in
/// defaults so `laravel::ai::provider::registry` never crashes boot when AI is disabled or
/// during keyless/diagnostic CLI invocations (`stoke --help`, `stoke init`, `stoke ai:status`).
///
/// The original unsanitized env defaults remain preserved on [`AiEnvBaseline`] so call-time
/// resolution via [`resolve_live_ai_config`] still fails closed if AI is later enabled without
/// selecting a valid provider.
pub(crate) fn sanitize_unregistered_ai_defaults(ai: &mut Ai) {
    let defaults = Ai::from_env(&Env::default());
    if !ai.providers.contains_key(&ai.default) {
        ai.default = defaults.default;
    }
    if !ai.providers.contains_key(&ai.default_embeddings) {
        ai.default_embeddings = defaults.default_embeddings;
    }
    if !ai.providers.contains_key(&ai.default_classification) {
        ai.default_classification = defaults.default_classification;
    }
    if !ai.providers.contains_key(&ai.default_images) {
        ai.default_images = defaults.default_images;
    }
    if !ai.providers.contains_key(&ai.default_audio) {
        ai.default_audio = defaults.default_audio;
    }
    if !ai.providers.contains_key(&ai.default_transcription) {
        ai.default_transcription = defaults.default_transcription;
    }
}

fn reconcile_enabled_capability_default(
    providers: &BTreeMap<String, ProviderConfig>,
    stoke_ai: &AiConfig,
    cap: AiCapability,
    field: &mut String,
    fallback: String,
) -> Result<(), String> {
    if !providers.contains_key(field.as_str()) {
        if capability_policy_enabled(stoke_ai, cap) {
            return Err(format!(
                "invalid Stoke AI configuration: unknown {cap} provider '{field}'"
            ));
        }
        tracing::warn!(
            target: "stoke::ai::config",
            capability = %cap,
            provider = %field,
            "ambient AI capability provider is not registered; ignoring because capability is disabled by policy"
        );
        *field = fallback;
    }
    Ok(())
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
        if !stoke_config.ai.enabled
            && stoke_config.ai.provider.is_none()
            && stoke_config.ai.fallback_providers.is_empty()
        {
            tracing::warn!(
                target: "stoke::ai::config",
                provider = %effective_primary,
                "ambient AI_PROVIDER is not a registered provider; ignoring because ai.enabled is false"
            );
            sanitize_unregistered_ai_defaults(ai);
        } else {
            return Err(format!(
                "invalid Stoke AI configuration: unknown default provider '{effective_primary}'"
            ));
        }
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
        && ai.providers.contains_key(primary)
    {
        if capability_uses_default("AI_EMBEDDINGS_PROVIDER")
            && ai_provider_supports_capability(ai, primary, AiCapability::Embeddings)
        {
            ai.default_embeddings = primary.clone();
        }
        if capability_uses_default("AI_CLASSIFICATION_PROVIDER")
            && ai_provider_supports_capability(ai, primary, AiCapability::Classification)
        {
            ai.default_classification = primary.clone();
        }
        if capability_uses_default("AI_IMAGES_PROVIDER")
            && ai_provider_supports_capability(ai, primary, AiCapability::Images)
        {
            ai.default_images = primary.clone();
        }
        if capability_uses_default("AI_AUDIO_PROVIDER")
            && ai_provider_supports_capability(ai, primary, AiCapability::Audio)
        {
            ai.default_audio = primary.clone();
        }
        if capability_uses_default("AI_TRANSCRIPTION_PROVIDER")
            && ai_provider_supports_capability(ai, primary, AiCapability::Transcription)
        {
            ai.default_transcription = primary.clone();
        }
    }

    // Reconcile any remaining unregistered ambient `AI_*_PROVIDER` defaults after explicit
    // `stoke_config.ai.provider` / `fallback_providers` overrides have been applied.
    if !stoke_config.ai.enabled {
        let has_unknown_default = [
            ai.default.as_str(),
            ai.default_embeddings.as_str(),
            ai.default_classification.as_str(),
            ai.default_images.as_str(),
            ai.default_audio.as_str(),
            ai.default_transcription.as_str(),
        ]
        .iter()
        .any(|name| !ai.providers.contains_key(*name));
        if has_unknown_default {
            tracing::warn!(
                target: "stoke::ai::config",
                "ambient AI_*_PROVIDER env var references an unregistered provider; ignoring because ai.enabled is false"
            );
            sanitize_unregistered_ai_defaults(ai);
        }
    } else {
        let has_unknown_cap_default = [
            ai.default_embeddings.as_str(),
            ai.default_classification.as_str(),
            ai.default_images.as_str(),
            ai.default_audio.as_str(),
            ai.default_transcription.as_str(),
        ]
        .iter()
        .any(|name| !ai.providers.contains_key(*name));
        if has_unknown_cap_default {
            let defaults = Ai::from_env(&Env::default());
            reconcile_enabled_capability_default(
                &ai.providers,
                &stoke_config.ai,
                AiCapability::Embeddings,
                &mut ai.default_embeddings,
                defaults.default_embeddings,
            )?;
            reconcile_enabled_capability_default(
                &ai.providers,
                &stoke_config.ai,
                AiCapability::Classification,
                &mut ai.default_classification,
                defaults.default_classification,
            )?;
            reconcile_enabled_capability_default(
                &ai.providers,
                &stoke_config.ai,
                AiCapability::Images,
                &mut ai.default_images,
                defaults.default_images,
            )?;
            reconcile_enabled_capability_default(
                &ai.providers,
                &stoke_config.ai,
                AiCapability::Audio,
                &mut ai.default_audio,
                defaults.default_audio,
            )?;
            reconcile_enabled_capability_default(
                &ai.providers,
                &stoke_config.ai,
                AiCapability::Transcription,
                &mut ai.default_transcription,
                defaults.default_transcription,
            )?;
        }
    }

    let ttl_days = stoke_config.ai.embeddings.cache_ttl_days;
    if ttl_days > 0 {
        let clamped_days = i64::from(ttl_days.min(MAX_AI_EMBEDDING_CACHE_TTL_DAYS));
        ai.embeddings_cache = ai
            .embeddings_cache
            .clone()
            .ttl(clamped_days.days())
            .enabled(true)
            .individually(true);
    } else {
        ai.embeddings_cache = ai.embeddings_cache.clone().enabled(false);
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

fn provider_has_configured_model(provider_cfg: &ProviderConfig, capability: AiCapability) -> bool {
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

/// Returns `true` if `provider_name` in `ai_config` supports `capability`, delegating driver
/// modality checks directly to `laravel-rust v0.6.0`'s [`Ai::supports`] and confirming that a
/// default model is configured (so stock keyless `OpenAiCompatible` endpoints like Ollama aren't
/// advertised as ready for images/audio without a configured model).
#[must_use]
pub fn ai_provider_supports_capability(
    ai_config: &Ai,
    provider_name: &str,
    capability: AiCapability,
) -> bool {
    let Some(provider_cfg) = ai_config.provider(provider_name) else {
        return false;
    };
    if let ProviderConfig::Failover(failover) = provider_cfg {
        if capability == AiCapability::Embeddings {
            return false;
        }
        return failover.providers.iter().any(|target| {
            ai_config.provider(target).is_some_and(|cfg| {
                !matches!(cfg, ProviderConfig::Failover(_))
                    && ai_provider_supports_capability(ai_config, target, capability)
            })
        });
    }

    ai_config.supports(provider_name, capability.to_modality())
        && provider_has_configured_model(provider_cfg, capability)
}

/// Returns `true` if `provider_cfg` supports `capability` by checking `laravel-rust`'s
/// [`ProviderConfig`] model accessors (prefer [`ai_provider_supports_capability`] when an [`Ai`]
/// config and provider name are available so [`Ai::supports`] is consulted directly).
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

    provider_has_configured_model(provider_cfg, capability)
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
                        && ai_provider_supports_capability(ai_config, target, capability)
                        && is_provider_configured(target, target_cfg, ai_config, stoke_ai)
                })
            })
        }
        other => {
            ai_provider_supports_capability(ai_config, provider_name, capability)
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
        ensure_ai_alt_text_enabled(&stoke_cfg, resolved_ai).expect("alt-text ready when enabled");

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
        let Some(ProviderConfig::Failover(failover)) =
            ai.provider(INTERNAL_AI_FAILOVER_PROVIDER_NAME)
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

    #[test]
    fn build_ai_config_for_workspace_strips_host_failover_and_routes_media_capabilities() {
        let env = Env::from_iter([
            ("ANTHROPIC_API_KEY", "sk-ant-test"),
            ("OPENAI_API_KEY", "sk-openai-test"),
            ("GEMINI_API_KEY", "AIzaTestGeminiKey1234567890"),
        ]);

        // Host configures `anthropic` primary with `openai` fallback -> `"stoke-default"`.
        let mut host_stoke = StokeConfig::default();
        host_stoke.ai.enabled = true;
        host_stoke.ai.provider = Some("anthropic".to_owned());
        host_stoke.ai.fallback_providers = vec!["openai".to_owned()];

        let mut cfg = Config::default();
        let baseline =
            configure_laravel_ai_from_stoke(&mut cfg, &env, &host_stoke).expect("host config");
        let host_ai = cfg.section::<Ai>();
        assert_eq!(host_ai.default, INTERNAL_AI_FAILOVER_PROVIDER_NAME);

        // 1. Standalone fallback: target workspace with NO fallback chain must NOT inherit `"stoke-default"`.
        let mut target_no_fallback = StokeConfig::default();
        target_no_fallback.ai.enabled = true;
        target_no_fallback.ai.provider = None;
        target_no_fallback.ai.fallback_providers.clear();

        let derived_standalone =
            build_ai_config_for_workspace(host_ai, &target_no_fallback).expect("standalone derive");
        assert_ne!(
            derived_standalone.default,
            INTERNAL_AI_FAILOVER_PROVIDER_NAME
        );
        assert!(
            derived_standalone
                .provider(INTERNAL_AI_FAILOVER_PROVIDER_NAME)
                .is_none()
        );

        // 2. Baseline-driven derivation with `provider: openai` routes `images`, `audio`,
        //    `transcription`, and `embeddings` to `openai` even when the framework env defaults
        //    differed from `base.default` (e.g. `default_audio = eleven` vs `default = anthropic`).
        let mut openai_stoke = StokeConfig::default();
        openai_stoke.ai.enabled = true;
        openai_stoke.ai.provider = Some("openai".to_owned());

        let derived_openai = build_ai_config_from_baseline(&baseline, &openai_stoke)
            .expect("openai baseline derive");
        assert_eq!(derived_openai.default, "openai");
        assert_eq!(derived_openai.default_embeddings, "openai");
        assert_eq!(derived_openai.default_images, "openai");
        assert_eq!(derived_openai.default_audio, "openai");
        assert_eq!(derived_openai.default_transcription, "openai");
        assert!(
            derived_openai
                .provider(INTERNAL_AI_FAILOVER_PROVIDER_NAME)
                .is_none()
        );

        // Also works in standalone fallback when given the host's mutated `"stoke-default"` `Ai`.
        let derived_openai_standalone =
            build_ai_config_for_workspace(host_ai, &openai_stoke).expect("openai standalone");
        assert_eq!(derived_openai_standalone.default, "openai");
        assert_eq!(derived_openai_standalone.default_audio, "openai");
        assert_eq!(derived_openai_standalone.default_images, "openai");
        assert_eq!(derived_openai_standalone.default_transcription, "openai");
        assert!(
            derived_openai_standalone
                .provider(INTERNAL_AI_FAILOVER_PROVIDER_NAME)
                .is_none()
        );

        // 3. Explicit `AI_AUDIO_PROVIDER=eleven` and `AI_IMAGES_PROVIDER=gemini` env vars are
        //    preserved even when `stoke_config.ai.provider = openai`.
        let env_explicit = Env::from_iter([
            ("OPENAI_API_KEY", "sk-openai-test"),
            ("GEMINI_API_KEY", "AIzaTestGeminiKey1234567890"),
            ("ELEVENLABS_API_KEY", "sk_eleven_test_1234567890"),
            ("AI_AUDIO_PROVIDER", "eleven"),
            ("AI_IMAGES_PROVIDER", "gemini"),
        ]);
        let baseline_explicit = AiEnvBaseline::from_env(&env_explicit);
        assert!(baseline_explicit.explicit_audio_provider);
        assert!(baseline_explicit.explicit_images_provider);
        assert!(!baseline_explicit.explicit_embeddings_provider);
        assert!(!baseline_explicit.explicit_transcription_provider);

        let derived_explicit = build_ai_config_from_baseline(&baseline_explicit, &openai_stoke)
            .expect("explicit env vars preserved");
        assert_eq!(derived_explicit.default, "openai");
        assert_eq!(derived_explicit.default_embeddings, "openai");
        assert_eq!(derived_explicit.default_transcription, "openai");
        assert_eq!(
            derived_explicit.default_audio, "eleven",
            "explicit AI_AUDIO_PROVIDER=eleven must not be overridden by stoke_config.ai.provider"
        );
        assert_eq!(
            derived_explicit.default_images, "gemini",
            "explicit AI_IMAGES_PROVIDER=gemini must not be overridden by stoke_config.ai.provider"
        );
    }

    #[test]
    fn ambient_custom_ai_provider_does_not_fail_when_ai_disabled_and_resolve_live_ai_config_maps_errors()
     {
        let env = Env::from_iter([("AI_PROVIDER", "custom_internal_gateway")]);
        let disabled_cfg = StokeConfig::default();
        assert!(!disabled_cfg.ai.enabled);
        assert!(disabled_cfg.ai.provider.is_none());
        assert!(disabled_cfg.ai.fallback_providers.is_empty());

        // Boot succeeds when AI is disabled and no explicit Stoke provider/fallbacks are set.
        let mut cfg = Config::default();
        let baseline = configure_laravel_ai_from_stoke(&mut cfg, &env, &disabled_cfg)
            .expect("ambient custom AI_PROVIDER must not crash boot when ai.enabled is false");
        let resolved_ai = cfg.section::<Ai>();
        assert!(
            resolved_ai.providers.contains_key(&resolved_ai.default),
            "boot Ai config default must be a registered provider so laravel::ai registry boots cleanly"
        );
        assert_eq!(baseline.ai.default, "custom_internal_gateway");

        // Call-time capability guard still fails closed with 503 ai_not_configured.
        let err = ensure_ai_capability(&disabled_cfg, resolved_ai, AiCapability::Text).unwrap_err();
        assert_eq!(err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.error_code(), "ai_not_configured");

        // Enabling AI with an unknown ambient default provider fails cleanly via resolve_live_ai_config.
        let mut enabled_cfg = StokeConfig::default();
        enabled_cfg.ai.enabled = true;
        let live_err = resolve_live_ai_config(&baseline.ai, &enabled_cfg).unwrap_err();
        assert_eq!(live_err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(live_err.error_code(), "ai_not_configured");
        assert!(live_err.message().contains("custom_internal_gateway"));

        // Explicit `stoke_config.ai.provider` or `fallback_providers` still validates strictly
        // even while `ai.enabled == false`.
        let mut explicit_bad_primary = StokeConfig::default();
        explicit_bad_primary.ai.provider = Some("unknown_explicit".to_owned());
        let primary_err = resolve_live_ai_config(&baseline.ai, &explicit_bad_primary).unwrap_err();
        assert_eq!(primary_err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(primary_err.message().contains("unknown primary provider"));

        let mut explicit_fallbacks = StokeConfig::default();
        explicit_fallbacks.ai.fallback_providers = vec!["openai".to_owned()];
        let fallback_err = resolve_live_ai_config(&baseline.ai, &explicit_fallbacks).unwrap_err();
        assert_eq!(fallback_err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(fallback_err.message().contains("unknown default provider"));

        // Selecting a valid explicit provider overrides the ambient unknown AI_PROVIDER cleanly.
        let mut valid_override = StokeConfig::default();
        valid_override.ai.enabled = true;
        valid_override.ai.provider = Some("openai".to_owned());
        let valid_ai =
            resolve_live_ai_config(&baseline.ai, &valid_override).expect("valid explicit provider");
        assert_eq!(valid_ai.default, "openai");
    }

    #[test]
    fn ambient_unregistered_capability_provider_is_sanitized_when_disabled_and_fails_closed_when_enabled()
     {
        let env = Env::from_iter([
            ("OPENAI_API_KEY", "sk-openai-test"),
            ("AI_IMAGES_PROVIDER", "custom"),
        ]);

        // 1. `ai.enabled = false`, `ai.provider = Some("openai")`, `image_generation_enabled = false`:
        //    boot sanitizes `default_images` while keeping raw `AiEnvBaseline` intact.
        let mut disabled_cfg = StokeConfig::default();
        disabled_cfg.ai.enabled = false;
        disabled_cfg.ai.provider = Some("openai".to_owned());
        disabled_cfg.ai.media.image_generation_enabled = false;

        let mut cfg_disabled = Config::default();
        let baseline_disabled = configure_laravel_ai_from_stoke(
            &mut cfg_disabled,
            &env,
            &disabled_cfg,
        )
        .expect(
            "ambient unregistered AI_IMAGES_PROVIDER must be sanitized when ai.enabled is false",
        );
        let resolved_disabled = cfg_disabled.section::<Ai>();
        assert_eq!(resolved_disabled.default, "openai");
        assert!(
            resolved_disabled
                .providers
                .contains_key(&resolved_disabled.default_images),
            "default_images must be sanitized to a registered provider"
        );
        assert_eq!(
            baseline_disabled.ai.default_images, "custom",
            "raw AiEnvBaseline must remain untouched"
        );

        // 2. `ai.enabled = true`, `ai.provider = Some("openai")`, `image_generation_enabled = false`:
        //    images capability is policy-disabled, so `default_images` is warned & sanitized while
        //    raw `AiEnvBaseline` stays intact and text still works.
        let mut enabled_img_off = disabled_cfg.clone();
        enabled_img_off.ai.enabled = true;
        enabled_img_off.ai.media.image_generation_enabled = false;

        let mut cfg_enabled = Config::default();
        let baseline_enabled =
            configure_laravel_ai_from_stoke(&mut cfg_enabled, &env, &enabled_img_off)
                .expect("policy-disabled unregistered AI_IMAGES_PROVIDER must be sanitized when ai.enabled is true");
        let resolved_enabled = cfg_enabled.section::<Ai>();
        assert_eq!(resolved_enabled.default, "openai");
        assert!(
            resolved_enabled
                .providers
                .contains_key(&resolved_enabled.default_images),
            "default_images must be sanitized while image_generation_enabled is false"
        );
        assert_eq!(
            baseline_enabled.ai.default_images, "custom",
            "raw AiEnvBaseline must preserve ambient AI_IMAGES_PROVIDER=custom"
        );
        ensure_ai_capability(&enabled_img_off, resolved_enabled, AiCapability::Text)
            .expect("text capability should still be ready");
        let img_disabled_err =
            ensure_ai_capability(&enabled_img_off, resolved_enabled, AiCapability::Images)
                .unwrap_err();
        assert_eq!(img_disabled_err.status_code(), StatusCode::FORBIDDEN);
        assert_eq!(img_disabled_err.error_code(), "ai_capability_disabled");

        // 3. Turning `image_generation_enabled = true` later fails closed against raw `AiEnvBaseline`
        //    (both via `build_ai_config_from_baseline` and `resolve_live_ai_config`).
        let mut enabled_img_on = enabled_img_off.clone();
        enabled_img_on.ai.media.image_generation_enabled = true;

        let baseline_err = build_ai_config_from_baseline(&baseline_enabled, &enabled_img_on)
            .expect_err(
                "enabling image generation with unregistered AI_IMAGES_PROVIDER must fail closed",
            );
        assert!(
            baseline_err.contains("unknown images provider 'custom'"),
            "unexpected error: {baseline_err}"
        );

        let live_err = resolve_live_ai_config(&baseline_enabled.ai, &enabled_img_on).expect_err(
            "resolve_live_ai_config must map unregistered enabled capability provider to 503",
        );
        assert_eq!(live_err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(live_err.error_code(), "ai_not_configured");
        assert!(
            live_err
                .message()
                .contains("unknown images provider 'custom'")
        );
    }
}
