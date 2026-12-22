//! Daily workspace AI token budget enforcement (`StokeTokenBudgetMiddleware`) and shared-store
//! per-user AI rate limiting.

use laravel::ai::{Middleware, Next, PendingStep, StepResult};
use laravel::cache;
use laravel::rate_limit::{self, Limit, Quota};
use laravel::time::ToSpan;
use stoke_core::config::AiConfig;

use crate::compat::workflow::jiff_to_chrono;

/// Cache key prefix for daily workspace AI token spend (`ai:budget:daily:{YYYY-MM-DD}`).
pub const DAILY_TOKEN_BUDGET_KEY_PREFIX: &str = "ai:budget:daily:";

/// Returns the current UTC calendar day (`YYYY-MM-DD`) derived from [`laravel::now`], so
/// `Application::travel(...)` advances daily budget windows deterministically in tests.
#[must_use]
pub fn daily_token_budget_date_utc() -> String {
    let ts = laravel::now().timestamp();
    jiff_to_chrono(ts)
        .unwrap_or_else(|_| chrono::Utc::now())
        .format("%Y-%m-%d")
        .to_string()
}

/// Builds the shared cache key for a specific UTC date (`ai:budget:daily:{YYYY-MM-DD}`).
#[must_use]
pub fn daily_token_budget_key_for_date(date_utc: &str) -> String {
    format!("{DAILY_TOKEN_BUDGET_KEY_PREFIX}{date_utc}")
}

/// Returns today's UTC shared cache key (`ai:budget:daily:{YYYY-MM-DD}`).
#[must_use]
pub fn daily_token_budget_key() -> String {
    daily_token_budget_key_for_date(&daily_token_budget_date_utc())
}

/// Reads today's recorded workspace AI token spend from Laravel's default shared cache store.
pub async fn daily_token_usage() -> laravel::Result<u64> {
    let key = daily_token_budget_key();
    let stored = cache::get::<i64>(&key).await?;
    Ok(stored.unwrap_or(0).max(0).cast_unsigned())
}

/// Returns `true` if `config.daily_token_budget` is unlimited or today's recorded workspace AI
/// token spend is strictly below the configured limit.
pub async fn has_daily_token_budget_remaining(config: &AiConfig) -> laravel::Result<bool> {
    let Some(limit) = config.daily_token_budget else {
        return Ok(true);
    };
    Ok(daily_token_usage().await? < limit)
}

/// Atomically increments today's shared workspace AI token counter by `tokens`, returning the new
/// daily total. Retains keys for 48 hours so UTC day-boundary diagnostics remain visible.
pub async fn record_daily_token_usage(tokens: u64) -> laravel::Result<u64> {
    if tokens == 0 {
        return daily_token_usage().await;
    }
    let key = daily_token_budget_key();
    let delta = i64::try_from(tokens).unwrap_or(i64::MAX);
    match cache::increment_or_add(&key, delta, 48.hours()).await {
        Ok(total) => Ok(total.max(0).cast_unsigned()),
        Err(err) => {
            // Saturate cleanly instead of failing on `i64::MAX` overflow.
            if err.to_string().contains("overflow") {
                cache::put(&key, i64::MAX, 48.hours()).await?;
                Ok(i64::MAX.cast_unsigned())
            } else {
                Err(err)
            }
        }
    }
}

/// Step-level [`laravel::ai::Middleware`] enforcing Stoke's daily workspace token budget and
/// per-request output token ceiling.
///
/// Reads shared daily spend from `ai:budget:daily:{YYYY-MM-DD}` (which `ai_audit` increments
/// immediately on every `StepCompleted` and `StepFailed` event) and halts cleanly via
/// [`StepResult::stop`] before invoking the provider whenever `daily_token_budget` is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StokeTokenBudgetMiddleware {
    daily_token_budget: Option<u64>,
    max_tokens_per_request: Option<u32>,
}

impl StokeTokenBudgetMiddleware {
    /// Creates middleware enforcing an optional daily workspace token budget.
    #[must_use]
    pub const fn new(daily_token_budget: Option<u64>) -> Self {
        Self {
            daily_token_budget,
            max_tokens_per_request: None,
        }
    }

    /// Creates middleware configured from [`AiConfig`] (`daily_token_budget` + `max_tokens_per_request`).
    #[must_use]
    pub const fn from_config(config: &AiConfig) -> Self {
        Self {
            daily_token_budget: config.daily_token_budget,
            max_tokens_per_request: Some(config.max_tokens_per_request),
        }
    }

    /// Sets or clears the per-step `max_tokens` cap applied to outgoing requests.
    #[must_use]
    pub const fn with_max_tokens_per_request(mut self, max_tokens: Option<u32>) -> Self {
        self.max_tokens_per_request = max_tokens;
        self
    }
}

impl Middleware for StokeTokenBudgetMiddleware {
    async fn handle(&self, mut step: PendingStep, next: Next) -> laravel::Result<StepResult> {
        if let Some(cap) = self.max_tokens_per_request.filter(|&cap| cap > 0) {
            step.max_tokens = Some(match step.max_tokens {
                Some(existing) => existing.min(cap),
                None => cap,
            });
        }

        if let Some(limit) = self.daily_token_budget {
            // `StepCompleted` flushes prior steps into shared cache immediately so concurrent
            // requests observe live spend; taking `max(persisted, in_run)` avoids double-counting
            // while still enforcing budgets in isolated tests without `ai_audit` listeners.
            let in_run_spent = step.usage().total_tokens();
            if in_run_spent >= limit {
                tracing::warn!(
                    target: "stoke::ai::budget",
                    invocation_id = %step.invocation_id,
                    in_run_spent,
                    daily_limit = limit,
                    "halting AI step: in-run token usage reached daily workspace token budget"
                );
                return Ok(StepResult::stop());
            }

            let persisted_spent = daily_token_usage().await?;
            let effective_spent = persisted_spent.max(in_run_spent);
            if effective_spent >= limit {
                tracing::warn!(
                    target: "stoke::ai::budget",
                    invocation_id = %step.invocation_id,
                    persisted_spent,
                    in_run_spent,
                    daily_limit = limit,
                    "halting AI step: daily workspace token budget exhausted"
                );
                return Ok(StepResult::stop());
            }
        }

        next.run(step).await
    }
}

/// Sanitizes an action identifier into a safe rate-limit key segment.
fn sanitize_rate_limit_segment(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "default".to_owned()
    } else {
        cleaned
    }
}

/// Checks and records one per-user AI rate-limit attempt in Laravel's shared cache store
/// (multi-node safe).
///
/// Returns the remaining [`Quota`] on success, or a `429 Too Many Requests`
/// ([`laravel::rate_limit::TooManyAttempts`]) error when `rpm` is exceeded.
pub async fn check_ai_user_rate_limit(
    user_id: i64,
    action: &str,
    rpm: u32,
) -> laravel::Result<Quota> {
    let clean_action = sanitize_rate_limit_segment(action);
    let key = format!("ai:user:{user_id}:{clean_action}");
    let limit = Limit::per_minute(rpm.max(1));
    let quota = rate_limit::attempt(&key, limit).await??;
    Ok(quota)
}
