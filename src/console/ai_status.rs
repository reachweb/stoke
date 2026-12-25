//! `stoke ai:status [--json]` console command (`R8.1` Wave 2).
//!
//! Displays a secret-free diagnostic overview of Stoke's AI SDK configuration: master enablement,
//! draft-only policy, provider readiness (key set vs missing — never key values), per-capability
//! status, daily token budget usage, and stored `agent_conversations` count.

use laravel::config::ai::Ai;
use laravel::console::{Console, clap};
use stoke_core::config::StokeConfig;

use crate::compat::ai::{AiStatusReport, build_ai_status_report};

/// CLI command reporting AI provider readiness, enabled capabilities, daily token budget usage,
/// and stored conversation counts without ever printing secret API keys.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "ai:status",
    alias = "stoke:ai:status",
    about = "Show AI SDK provider readiness, capabilities, daily token budget, and stored conversation counts"
)]
pub struct AiStatusCommand {
    /// Emit structured JSON status report to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl AiStatusCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let stoke_config = match laravel::resolve::<StokeConfig>().await {
            Ok(cfg) => (*cfg).clone(),
            Err(_) => StokeConfig::default(),
        };
        let app_config = laravel::config();
        let ai_config = app_config.section::<Ai>();
        let report = build_ai_status_report(&stoke_config, ai_config).await;

        if self.json {
            let payload = serde_json::to_string_pretty(&report).map_err(|err| {
                std::io::Error::other(format!("failed to serialize AI status report: {err}"))
            })?;
            console.line(payload);
        } else {
            render_human_status(console, &report);
        }

        Ok(0)
    }
}

fn render_human_status(console: &mut Console, report: &AiStatusReport) {
    console.line("Stoke AI Status");
    console.line(format!(
        "  Enabled:            {}",
        if report.enabled { "yes" } else { "no (fail-closed)" }
    ));
    console.line(format!(
        "  Draft-only policy:  {}",
        if report.draft_only_policy { "yes" } else { "no" }
    ));
    console.line(format!(
        "  Alt-text enabled:   {}",
        if report.alt_text_enabled { "yes" } else { "no" }
    ));
    console.line(format!("  Default provider:   {}", report.default_provider));
    if !report.fallback_providers.is_empty() {
        console.line(format!(
            "  Fallback chain:     {}",
            report.fallback_providers.join(" -> ")
        ));
    }
    console.line(format!("  Model tier:         {}", report.model_tier.as_str()));
    console.line(format!(
        "  Guardrails:         max_steps={}, max_tokens={}, rate_limit={} rpm",
        report.max_steps, report.max_tokens_per_request, report.rate_limit_rpm
    ));

    console.line("");
    console.line("Providers:");
    for provider in &report.providers {
        let status = if provider.configured {
            "configured"
        } else {
            "missing"
        };
        let default_marker = if provider.is_default { " [default]" } else { "" };
        if provider.failover_targets.is_empty() {
            console.line(format!(
                "  - {:<16} ({:<18}) {}{}",
                provider.name, provider.driver, status, default_marker
            ));
        } else {
            console.line(format!(
                "  - {:<16} ({:<18}) {}{} -> [{}]",
                provider.name,
                provider.driver,
                status,
                default_marker,
                provider.failover_targets.join(", ")
            ));
        }
    }

    console.line("");
    console.line("Capabilities:");
    for cap in &report.capabilities {
        let state = if cap.ready {
            "ready"
        } else if !report.enabled {
            "ai disabled"
        } else if !cap.policy_enabled {
            "policy disabled"
        } else {
            "provider not configured"
        };
        console.line(format!(
            "  - {:<16} {:<24} (provider: {})",
            cap.capability.as_str(),
            state,
            cap.provider
        ));
    }

    console.line("");
    let budget_line = match report.token_budget.daily_limit {
        Some(limit) => format!(
            "{} / {} tokens ({} remaining{})",
            report.token_budget.used_tokens,
            limit,
            report.token_budget.remaining_tokens.unwrap_or(0),
            if report.token_budget.exhausted {
                ", EXHAUSTED"
            } else {
                ""
            }
        ),
        None => format!("{} tokens used (unlimited)", report.token_budget.used_tokens),
    };
    console.line(format!(
        "Daily Token Budget ({}): {}",
        report.token_budget.date_utc, budget_line
    ));

    let conv_line = match (report.conversations_table_present, report.conversations_count) {
        (true, Some(count)) => format!("{count}"),
        (true, None) => "unavailable".to_owned(),
        (false, _) => "table not migrated (run `stoke migrate --force`)".to_owned(),
    };
    console.line(format!("Stored Conversations: {conv_line}"));
}
