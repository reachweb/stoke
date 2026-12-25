//! Secret-free AI diagnostic status reporting (`AiStatusReport` and read-only cache/DB probes).

use std::collections::BTreeMap;

use laravel::config::ai::{Ai, ProviderConfig};
use laravel::db;
use serde::{Deserialize, Serialize};
use stoke_core::config::{AiModelTier, StokeConfig};

use super::budget::{
    daily_token_budget_date_utc, daily_token_budget_key_for_date, daily_token_usage,
};
use super::config::{
    AiCapability, capability_policy_enabled, is_capability_provider_ready, is_provider_configured,
    provider_name_for_capability, provider_supports_capability,
};

/// Safe, secret-free status entry for one configured provider in [`AiStatusReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiProviderStatus {
    /// Named provider key in `laravel::config::ai::Ai`.
    pub name: String,
    /// Underlying driver name (`anthropic`, `openai`, `gemini`, `failover`, etc.).
    pub driver: String,
    /// Whether credentials (or an explicit local endpoint) are configured. Boolean only — zero secrets.
    pub configured: bool,
    /// Whether this provider is currently the default text provider.
    pub is_default: bool,
    /// Target provider chain when `driver == "failover"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_targets: Vec<String>,
    /// Capabilities supported by this provider driver.
    pub capabilities: Vec<AiCapability>,
}

/// Safe, secret-free readiness status for one [`AiCapability`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiCapabilityStatus {
    /// Capability identifier.
    pub capability: AiCapability,
    /// Whether workspace policy allows this capability when AI is enabled.
    pub policy_enabled: bool,
    /// Active provider name routed for this capability.
    pub provider: String,
    /// Whether the routed provider supports this capability and has credentials configured.
    pub provider_configured: bool,
    /// `true` iff `ai.enabled && policy_enabled && provider_configured`.
    pub ready: bool,
}

/// Daily workspace AI token budget status snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiTokenBudgetStatus {
    /// UTC calendar day (`YYYY-MM-DD`).
    pub date_utc: String,
    /// Shared cache key holding the daily counter (`ai:budget:daily:{YYYY-MM-DD}`).
    pub cache_key: String,
    /// Tokens recorded today across all AI capabilities.
    pub used_tokens: u64,
    /// Configured daily workspace token cap (`None` = unlimited).
    pub daily_limit: Option<u64>,
    /// Remaining tokens before budget halts (`None` when unlimited).
    pub remaining_tokens: Option<u64>,
    /// `true` when `daily_limit` is set and `used_tokens >= limit`.
    pub exhausted: bool,
}

/// Secret-free diagnostic snapshot of Stoke's AI configuration, provider readiness, capabilities,
/// token budget, and stored conversations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiStatusReport {
    /// Whether `ai.enabled` is turned on.
    pub enabled: bool,
    /// Whether AI content writes are constrained to draft/editorial review.
    pub draft_only_policy: bool,
    /// Whether multimodal asset alt-text generation is allowed by workspace policy.
    pub alt_text_enabled: bool,
    /// Active default text provider (`"stoke-default"` when failover is configured).
    pub default_provider: String,
    /// Configured failover providers from `StokeConfig.ai.fallback_providers`.
    pub fallback_providers: Vec<String>,
    /// Configured default model tier (`cheapest`, `balanced`, `smartest`).
    pub model_tier: AiModelTier,
    /// Effective max agent steps per request.
    pub max_steps: usize,
    /// Max output tokens per request.
    pub max_tokens_per_request: u32,
    /// Per-user requests per minute limit.
    pub rate_limit_rpm: u32,
    /// Names of concrete providers with configured credentials / explicit local configuration.
    pub active_providers: Vec<String>,
    /// Full provider readiness table (booleans only, zero secrets).
    pub providers: Vec<AiProviderStatus>,
    /// Map of capability name (`"text"`, `"embeddings"`, ...) to readiness boolean.
    pub configured_capabilities: BTreeMap<String, bool>,
    /// Detailed per-capability status breakdown.
    pub capabilities: Vec<AiCapabilityStatus>,
    /// Daily workspace token budget usage snapshot.
    pub token_budget: AiTokenBudgetStatus,
    /// Stored rows in `agent_conversations`, or `None` when table is not yet migrated.
    pub conversations_count: Option<u64>,
    /// Whether `agent_conversations` table exists in the operational database.
    pub conversations_table_present: bool,
}

impl AiStatusReport {
    /// Constructs an [`AiStatusReport`] purely from configuration and pre-fetched metrics
    /// (zero database or cache I/O, zero secrets).
    #[must_use]
    pub fn from_configs(
        stoke_config: &StokeConfig,
        ai_config: &Ai,
        date_utc: String,
        used_tokens: u64,
        conversations_count: Option<u64>,
        conversations_table_present: bool,
    ) -> Self {
        let mut providers = Vec::with_capacity(ai_config.providers.len());
        let mut active_providers = Vec::new();

        for (name, provider_cfg) in &ai_config.providers {
            let configured =
                is_provider_configured(name, provider_cfg, ai_config, &stoke_config.ai);
            let failover_targets = match provider_cfg {
                ProviderConfig::Failover(f) => f.providers.clone(),
                _ => Vec::new(),
            };
            let capabilities = AiCapability::ALL
                .into_iter()
                .filter(|cap| provider_supports_capability(provider_cfg, *cap, &ai_config.providers))
                .collect();

            if configured && !matches!(provider_cfg, ProviderConfig::Failover(_)) {
                active_providers.push(name.clone());
            }

            providers.push(AiProviderStatus {
                name: name.clone(),
                driver: provider_cfg.driver().to_owned(),
                configured,
                is_default: *name == ai_config.default,
                failover_targets,
                capabilities,
            });
        }

        let mut configured_capabilities = BTreeMap::new();
        let mut capabilities = Vec::with_capacity(AiCapability::ALL.len());

        for cap in AiCapability::ALL {
            let policy_enabled = capability_policy_enabled(&stoke_config.ai, cap);
            let provider = provider_name_for_capability(ai_config, cap).to_owned();
            let provider_configured = is_capability_provider_ready(
                &provider,
                cap,
                ai_config,
                &stoke_config.ai,
            );
            let ready = stoke_config.ai.enabled && policy_enabled && provider_configured;
            configured_capabilities.insert(cap.as_str().to_owned(), ready);
            capabilities.push(AiCapabilityStatus {
                capability: cap,
                policy_enabled,
                provider,
                provider_configured,
                ready,
            });
        }

        let cache_key = daily_token_budget_key_for_date(&date_utc);
        let daily_limit = stoke_config.ai.daily_token_budget;
        let remaining_tokens = daily_limit.map(|limit| limit.saturating_sub(used_tokens));
        let exhausted = daily_limit.is_some_and(|limit| used_tokens >= limit);

        Self {
            enabled: stoke_config.ai.enabled,
            draft_only_policy: stoke_config.ai.draft_only_policy,
            alt_text_enabled: stoke_config.ai.media.alt_text_enabled,
            default_provider: ai_config.default.clone(),
            fallback_providers: stoke_config.ai.fallback_providers.clone(),
            model_tier: stoke_config.ai.model_tier,
            max_steps: stoke_config.ai.effective_max_steps(),
            max_tokens_per_request: stoke_config.ai.max_tokens_per_request,
            rate_limit_rpm: stoke_config.ai.rate_limit_rpm,
            active_providers,
            providers,
            configured_capabilities,
            capabilities,
            token_budget: AiTokenBudgetStatus {
                date_utc,
                cache_key,
                used_tokens,
                daily_limit,
                remaining_tokens,
                exhausted,
            },
            conversations_count,
            conversations_table_present,
        }
    }
}

/// Reads today's daily AI token spend from the configured Laravel cache without triggering
/// SQLite database creation when the database cache table does not yet exist.
pub async fn read_daily_token_usage_readonly() -> u64 {
    if cache_store_ready_for_readonly_probe() {
        match daily_token_usage().await {
            Ok(tokens) => tokens,
            Err(err) => {
                tracing::warn!(
                    target: "stoke::ai::status",
                    error = %err,
                    "could not read daily AI token spend from cache; reporting 0"
                );
                0
            }
        }
    } else {
        0
    }
}

/// Computes the secret-free per-capability readiness map (`text`, `embeddings`, `classification`,
/// `images`, `audio`, `transcription`) without inspecting SQL tables or allocating provider lists.
#[must_use]
pub fn configured_capabilities_map(
    stoke_config: &StokeConfig,
    ai_config: &Ai,
) -> BTreeMap<String, bool> {
    let mut configured_capabilities = BTreeMap::new();
    for cap in AiCapability::ALL {
        let policy_enabled = capability_policy_enabled(&stoke_config.ai, cap);
        let provider = provider_name_for_capability(ai_config, cap);
        let provider_configured =
            is_capability_provider_ready(provider, cap, ai_config, &stoke_config.ai);
        configured_capabilities.insert(
            cap.as_str().to_owned(),
            stoke_config.ai.enabled && policy_enabled && provider_configured,
        );
    }
    configured_capabilities
}

/// Builds a live [`AiStatusReport`] using the active Laravel cache (daily token spend) and
/// operational database (`agent_conversations` count), gracefully tolerating unmigrated tables
/// without creating empty SQLite database files on disk.
pub async fn build_ai_status_report(
    stoke_config: &StokeConfig,
    ai_config: &Ai,
) -> AiStatusReport {
    let date_utc = daily_token_budget_date_utc();
    let used_tokens = read_daily_token_usage_readonly().await;

    let (conversations_table_present, conversations_count) = read_conversations_count().await;

    AiStatusReport::from_configs(
        stoke_config,
        ai_config,
        date_utc,
        used_tokens,
        conversations_count,
        conversations_table_present,
    )
}

fn cache_store_ready_for_readonly_probe() -> bool {
    let cfg = laravel::config();
    if cfg.cache.default != "database" {
        return true;
    }
    let manager = db::manager();
    let default_name = manager.default_connection_name();
    let Ok(db_cfg) = manager.configuration(&default_name) else {
        return false;
    };
    crate::app::connection_source_ready(&db_cfg.source, &cfg.app.base_path)
}

async fn read_conversations_count() -> (bool, Option<u64>) {
    let manager = db::manager();
    let default_name = manager.default_connection_name();
    let Ok(cfg) = manager.configuration(&default_name) else {
        return (false, None);
    };
    let base_path = laravel::config().app.base_path.clone();
    if !crate::app::connection_source_ready(&cfg.source, &base_path) {
        return (false, None);
    }
    let Ok(conn) = manager.connection(&default_name) else {
        return (false, None);
    };
    match conn.schema().has_table("agent_conversations").await {
        Ok(true) => match db::table("agent_conversations").count().await {
            Ok(count) => (true, Some(count)),
            Err(err) => {
                tracing::warn!(
                    target: "stoke::ai::status",
                    error = %err,
                    "failed to count agent_conversations rows"
                );
                (true, None)
            }
        },
        Ok(false) => (false, None),
        Err(err) => {
            tracing::warn!(
                target: "stoke::ai::status",
                error = %err,
                "failed to check agent_conversations table presence"
            );
            (false, None)
        }
    }
}
