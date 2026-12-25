//! Integration tests for `R8.1` Wave 2 — AI Foundation (`AiConfig`, `src/compat/ai.rs`,
//! `StokeTokenBudgetMiddleware`, `agent_conversations` migration & pruning, `ai_audit.rs`
//! listeners, `safe_asset_attachment`, and `stoke ai:status`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use app::compat::ai::{
    AiAttachmentError, AiCapability, AiEnvBaseline, AiStatusReport, AiUnavailable,
    StokeTokenBudgetMiddleware, build_ai_config_for_workspace, check_ai_user_rate_limit,
    current_ai_env_baseline, daily_token_budget_key, daily_token_usage,
    ensure_ai_alt_text_enabled, ensure_ai_capability, resolve_live_ai_config,
    safe_asset_attachment,
};
use app::console::MaintenancePruneReport;
use app::events::McpActionLogged;
use app::models::{AuditLog, EditorialReview, User};
use app::services::mcp_sinks::SqlEditorialReviewSink;
use laravel::Application;
use laravel::ai::{self, Agent, AttachmentSource, Reply, StoppedBy, Usage};
use laravel::broadcast;
use laravel::config::ai::{Ai, ProviderConfig};
use laravel::db;
use laravel::http::StatusCode;
use laravel::model::create;
use laravel::rate_limit::TooManyAttempts;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use serde_json::Value;
use stoke_core::config::{INTERNAL_AI_FAILOVER_PROVIDER_NAME, MediaConfig, StokeConfig};
use stoke_media::{LocalMediaDisk, MediaService};
use tempfile::TempDir;

/// Minimal valid 1x1 RGB PNG image bytes.
fn tiny_png_bytes() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([27, 27, 31, 255]));
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png)
        .expect("encode png");
    buf.into_inner()
}

/// Minimal valid RIFF/WAVE header bytes (16-bit mono PCM).
fn tiny_wav_bytes() -> Vec<u8> {
    let mut out = Vec::with_capacity(44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&36u32.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&8000u32.to_le_bytes());
    out.extend_from_slice(&16000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

fn foundation_app(root: &std::path::Path, extra_envs: &[(&str, &str)]) -> Application {
    let mut envs: Vec<(&str, &str)> = vec![
        ("APP_ENV", "testing"),
        (
            "APP_KEY",
            "base64:dGVzdC1zdG9rZS1haS1mb3VuZGF0aW9uLWtleS0zMmI=",
        ),
        ("DB_CONNECTION", "sqlite"),
        ("DATABASE_URL", "sqlite::memory:"),
        ("CACHE_STORE", "memory"),
    ];
    envs.extend_from_slice(extra_envs);

    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs(envs)
        .refresh_database()
        .create()
}

#[derive(Clone, Default)]
struct BudgetAgent {
    budget: Option<u64>,
    max_tokens: Option<u32>,
    downstream_step_calls: Option<Arc<AtomicUsize>>,
    observed_max_tokens: Option<Arc<std::sync::Mutex<Vec<Option<u32>>>>>,
}

struct ProbeMiddleware {
    calls: Option<Arc<AtomicUsize>>,
    observed_max_tokens: Option<Arc<std::sync::Mutex<Vec<Option<u32>>>>>,
}

impl ai::Middleware for ProbeMiddleware {
    async fn handle(
        &self,
        step: ai::PendingStep,
        next: ai::Next,
    ) -> laravel::Result<ai::StepResult> {
        if let Some(counter) = &self.calls {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(slot) = &self.observed_max_tokens {
            slot.lock().expect("lock").push(step.max_tokens);
        }
        next.run(step).await
    }
}

#[ai::tool]
async fn echo_note(text: String) -> String {
    format!("echo:{text}")
}

#[ai::tool]
async fn failing_tool() -> laravel::Result<String> {
    Err(laravel::abort_with(422, "Blueprint field missing"))
}

#[ai::tool(approve)]
async fn publish_release(slug: String) -> String {
    format!("published:{slug}")
}

impl Agent for BudgetAgent {
    type Output = String;

    fn name(&self) -> &'static str {
        "BudgetAgent"
    }

    fn instructions(&self) -> String {
        "Test editorial assistant.".to_owned()
    }

    fn tools(&self) -> ai::Tools<Self> {
        ai::tools![echo_note, failing_tool, publish_release]
    }

    fn middleware(&self) -> Vec<ai::BoxedMiddleware> {
        let mw = StokeTokenBudgetMiddleware::new(self.budget)
            .with_max_tokens_per_request(self.max_tokens);
        let probe = ProbeMiddleware {
            calls: self.downstream_step_calls.clone(),
            observed_max_tokens: self.observed_max_tokens.clone(),
        };
        ai::middleware![mw, probe]
    }
}

#[derive(Default)]
struct ConversationAgent;

impl Agent for ConversationAgent {
    type Output = String;

    fn name(&self) -> &'static str {
        "ConversationAgent"
    }

    fn instructions(&self) -> String {
        "Helpful CMS editor.".to_owned()
    }
}

// ---------------------------------------------------------------------------
// 1. Zero-key boot, fail-closed capability checks & failover/embeddings wiring
// ---------------------------------------------------------------------------

#[tokio::test]
async fn zero_key_boot_fails_closed_with_503_and_403_and_wires_failover_and_embeddings_cache() {
    let dir = TempDir::new().expect("temp dir");

    // 1. Zero AI keys, default config (`ai.enabled = false`).
    let app = foundation_app(dir.path(), &[]);
    app.scope(async || {
        let stoke_cfg = laravel::resolve::<StokeConfig>()
            .await
            .expect("resolve StokeConfig");
        let app_cfg = laravel::config();
        let ai_cfg = app_cfg.section::<Ai>();

        assert!(!stoke_cfg.ai.enabled);
        assert!(stoke_cfg.ai.draft_only_policy);

        for cap in AiCapability::ALL {
            let err = ensure_ai_capability(&stoke_cfg, ai_cfg, cap).unwrap_err();
            assert_eq!(err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(err.error_code(), "ai_not_configured");
            let resp = err.into_cp_response();
            assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(
                resp.headers()
                    .get(laravel::http::header::CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok()),
                Some("private, no-store")
            );
        }

        let alt_err = ensure_ai_alt_text_enabled(&stoke_cfg, ai_cfg).unwrap_err();
        assert_eq!(alt_err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(alt_err.error_code(), "ai_not_configured");
    })
    .await;

    // 2. Enabled with failover + embeddings cache + API keys -> wires `"stoke-default"` failover
    //    and `embeddings_cache`, while still blocking disabled media capabilities with 403.
    let app_wired = foundation_app(
        dir.path(),
        &[
            ("STOKE_AI_ENABLED", "true"),
            ("STOKE_AI_PROVIDER", "anthropic"),
            ("STOKE_AI_FALLBACK_PROVIDERS", "openai,gemini"),
            ("STOKE_AI_EMBEDDINGS_ENABLED", "true"),
            ("STOKE_AI_EMBEDDINGS_CACHE_TTL_DAYS", "14"),
            ("AI_EMBEDDINGS_PROVIDER", "openai"),
            ("ANTHROPIC_API_KEY", "sk-ant-never-expose-123"),
            ("OPENAI_API_KEY", "sk-openai-never-expose-456"),
        ],
    );

    app_wired
        .scope(async || {
            let stoke_cfg = laravel::resolve::<StokeConfig>()
                .await
                .expect("resolve StokeConfig");
            let app_cfg = laravel::config();
            let ai_cfg = app_cfg.section::<Ai>();

            assert_eq!(ai_cfg.default, INTERNAL_AI_FAILOVER_PROVIDER_NAME);
            let Some(ProviderConfig::Failover(failover)) =
                ai_cfg.provider(INTERNAL_AI_FAILOVER_PROVIDER_NAME)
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
            assert!(ai_cfg.embeddings_cache.enabled);
            assert!(ai_cfg.embeddings_cache.individually);
            assert_eq!(
                Duration::from(ai_cfg.embeddings_cache.ttl),
                Duration::from_secs(14 * 24 * 60 * 60)
            );

            // Text, alt-text, & embeddings are configured and policy-enabled.
            ensure_ai_capability(&stoke_cfg, ai_cfg, AiCapability::Text)
                .expect("text capability should be ready");
            ensure_ai_alt_text_enabled(&stoke_cfg, ai_cfg)
                .expect("alt-text capability should be ready by default");
            ensure_ai_capability(&stoke_cfg, ai_cfg, AiCapability::Embeddings)
                .expect("embeddings capability should be ready");

            // Disabling alt-text policy returns 403 ai_capability_disabled even with text ready.
            let mut stoke_no_alt = (*stoke_cfg).clone();
            stoke_no_alt.ai.media.alt_text_enabled = false;
            let alt_disabled = ensure_ai_alt_text_enabled(&stoke_no_alt, ai_cfg).unwrap_err();
            assert_eq!(alt_disabled.status_code(), StatusCode::FORBIDDEN);
            assert_eq!(alt_disabled.error_code(), "ai_capability_disabled");

            // Image generation / audio / transcription remain policy-disabled (403).
            for disabled in [
                AiCapability::Images,
                AiCapability::Audio,
                AiCapability::Transcription,
            ] {
                let err = ensure_ai_capability(&stoke_cfg, ai_cfg, disabled).unwrap_err();
                assert!(matches!(err, AiUnavailable::CapabilityDisabled { .. }));
                assert_eq!(err.status_code(), StatusCode::FORBIDDEN);
                assert_eq!(err.error_code(), "ai_capability_disabled");
            }

            // Classification defaults to `laravel-cloud` (no key set) -> 503 ai_not_configured.
            let cls_err =
                ensure_ai_capability(&stoke_cfg, ai_cfg, AiCapability::Classification).unwrap_err();
            assert_eq!(cls_err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(cls_err.error_code(), "ai_not_configured");
        })
        .await;

    // 3. Explicit local Ollama provider works keyless when selected.
    let app_ollama = foundation_app(
        dir.path(),
        &[
            ("STOKE_AI_ENABLED", "true"),
            ("STOKE_AI_PROVIDER", "ollama"),
        ],
    );
    app_ollama
        .scope(async || {
            let stoke_cfg = laravel::resolve::<StokeConfig>()
                .await
                .expect("resolve StokeConfig");
            let app_cfg = laravel::config();
            let ai_cfg = app_cfg.section::<Ai>();
            ensure_ai_capability(&stoke_cfg, ai_cfg, AiCapability::Text)
                .expect("explicitly selected ollama should be ready without an API key");
        })
        .await;
}

// ---------------------------------------------------------------------------
// 2. Daily Token Budget Middleware Halts & UTC Date Rollover + User Rate Limit
// ---------------------------------------------------------------------------

#[tokio::test]
async fn token_budget_middleware_halts_across_runs_and_mid_run_and_resets_next_day() {
    let dir = TempDir::new().expect("temp dir");
    let app = foundation_app(dir.path(), &[]);

    app.scope(async || {
        // Part A: Cross-run exhaustion + per-step max_tokens cap enforcement.
        // Note: `laravel-rust`'s `ai::fake()` checks `prevent_stray_prompts()` before stepping
        // into the middleware chain, so we script a canary reply on run 2 AND verify via a
        // downstream `ProbeMiddleware` that `next.run(step)` is NEVER reached once the budget is
        // exhausted.
        let fake = ai::fake()
            .script::<BudgetAgent>([Reply::text("First reply").with_usage(Usage {
                input_tokens: 60,
                output_tokens: 40,
                ..Usage::default()
            })])
            .script::<BudgetAgent>([Reply::text("MUST_NOT_BE_REACHED").with_usage(Usage {
                input_tokens: 500,
                output_tokens: 500,
                ..Usage::default()
            })])
            .prevent_stray_prompts();

        let downstream_calls = Arc::new(AtomicUsize::new(0));
        let observed_max_tokens = Arc::new(std::sync::Mutex::new(Vec::new()));
        let agent = BudgetAgent {
            budget: Some(100),
            max_tokens: Some(512),
            downstream_step_calls: Some(Arc::clone(&downstream_calls)),
            observed_max_tokens: Some(Arc::clone(&observed_max_tokens)),
        };
        let first = agent
            .clone()
            .prompt("Summarize post")
            .max_tokens(2048)
            .await
            .expect("first prompt succeeds");
        assert_eq!(first.output, "First reply");
        assert_eq!(first.stopped_by, StoppedBy::Model);
        assert_eq!(first.steps.len(), 1);
        assert_eq!(downstream_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *observed_max_tokens.lock().expect("lock"),
            vec![Some(512)],
            "middleware must clamp step max_tokens down to configured ceiling"
        );
        assert_eq!(
            daily_token_usage().await.expect("read daily spend"),
            100,
            "ai_audit AgentPrompted listener must record 100 tokens under {}",
            daily_token_budget_key()
        );

        // Second run: daily budget (100) is exhausted -> middleware halts BEFORE downstream/provider.
        let halted = agent
            .prompt("Should halt before model")
            .await
            .expect("middleware stop returns clean response");
        assert_eq!(halted.stopped_by, StoppedBy::Middleware);
        assert!(
            halted.steps.is_empty(),
            "provider must not execute once budget is exhausted"
        );
        assert!(
            halted.output.is_empty(),
            "canary reply must never be returned when halted by budget middleware"
        );
        assert_eq!(
            downstream_calls.load(Ordering::SeqCst),
            1,
            "downstream middleware/provider must not be invoked after budget exhaustion"
        );
        assert_eq!(
            daily_token_usage().await.expect("daily spend unchanged"),
            100
        );
        drop(fake);

        // Part B: Intra-run multi-step exhaustion on a fresh UTC day.
        app.travel(1.days());
        assert_eq!(
            daily_token_usage().await.expect("fresh day spend"),
            0,
            "new UTC date must start with zero token spend"
        );

        let multi_fake = ai::fake()
            .script::<BudgetAgent>([
                Reply::call("echo_note", json!({ "text": "step-0" })).with_usage(Usage {
                    input_tokens: 55,
                    output_tokens: 35,
                    ..Usage::default()
                }),
                Reply::text("Step 1 must never execute"),
            ])
            .prevent_stray_prompts();

        let multi_calls = Arc::new(AtomicUsize::new(0));
        let tight_agent = BudgetAgent {
            budget: Some(80),
            max_tokens: Some(256),
            downstream_step_calls: Some(Arc::clone(&multi_calls)),
            observed_max_tokens: None,
        };
        let mid_halted = tight_agent
            .prompt("Run multi-step tool")
            .await
            .expect("mid-run halt succeeds cleanly");
        assert_eq!(mid_halted.stopped_by, StoppedBy::Middleware);
        assert_eq!(
            mid_halted.steps.len(),
            1,
            "only step 0 should have run before budget halt"
        );
        assert_eq!(
            multi_calls.load(Ordering::SeqCst),
            1,
            "step 1 must never reach provider after step 0 exhausts budget"
        );
        assert_eq!(daily_token_usage().await.expect("spend after step 0"), 90);
        multi_fake.assert_tool_called::<BudgetAgent>("echo_note");
        drop(multi_fake);

        // Part C: Per-user shared-store rate limiting.
        let q1 = check_ai_user_rate_limit(42, "seo", 2)
            .await
            .expect("attempt 1 allowed");
        assert_eq!(q1.limit(), 2);
        assert_eq!(q1.remaining(), 1);

        let q2 = check_ai_user_rate_limit(42, "seo", 2)
            .await
            .expect("attempt 2 allowed");
        assert_eq!(q2.remaining(), 0);

        let throttled = check_ai_user_rate_limit(42, "seo", 2)
            .await
            .expect_err("attempt 3 must be throttled");
        assert!(throttled.is::<TooManyAttempts>());
        assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);

        // Different user and different action remain unaffected.
        check_ai_user_rate_limit(99, "seo", 2)
            .await
            .expect("other user has independent bucket");
        check_ai_user_rate_limit(42, "translate", 2)
            .await
            .expect("other action has independent bucket");
    })
    .await;
}

// ---------------------------------------------------------------------------
// 3. AI Audit Listeners (`AuditLog` rows, daily tokens, `private-cp.ai.inbox`)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ai_audit_listeners_record_all_events_increment_tokens_and_broadcast_to_inbox() {
    let dir = TempDir::new().expect("temp dir");
    let app = foundation_app(dir.path(), &[]);

    app.scope(async || {
        let broadcasts = broadcast::fake();

        // 1. Agent prompt with successful tool, failed tool, and approval pause.
        let ai_fake = ai::fake()
            .script::<BudgetAgent>([
                Reply::call("echo_note", json!({ "text": "hello" })).with_usage(Usage {
                    input_tokens: 20,
                    output_tokens: 10,
                    cache_read_input_tokens: Some(5),
                    ..Usage::default()
                }),
                Reply::call("failing_tool", json!({})).with_usage(Usage {
                    input_tokens: 15,
                    output_tokens: 5,
                    ..Usage::default()
                }),
                Reply::call("publish_release", json!({ "slug": "secret-draft-arg" })).with_usage(
                    Usage {
                        input_tokens: 10,
                        output_tokens: 10,
                        ..Usage::default()
                    },
                ),
            ])
            .prevent_stray_prompts();

        let agent = BudgetAgent::default();
        let paused = agent
            .prompt("Audit all tool events")
            .await
            .expect("agent runs until approval pause");
        assert_eq!(paused.stopped_by, StoppedBy::Approval);
        assert_eq!(paused.pending_approvals.len(), 1);
        ai_fake.assert_tool_called::<BudgetAgent>("echo_note");
        ai_fake.assert_tool_called::<BudgetAgent>("failing_tool");

        // Verify per-step `StepCompleted` accounting recorded exact token spend (`30 + 20 + 20`)
        // with zero double-counting from `AgentPrompted`.
        assert_eq!(
            daily_token_usage().await.expect("daily tokens after multi-step run"),
            70,
            "StepCompleted must record exact 70 tokens without double-counting on AgentPrompted"
        );

        // 2. Embeddings, Classification, Image, Audio, Transcription fakes (all strict!).
        let emb_fake = ai::fake_embeddings()
            .reply([ai::fake_embedding(8)])
            .prevent_stray_embeddings();
        let _ = ai::embed("Rust flat-file CMS")
            .await
            .expect("fake embedding succeeds");
        emb_fake.assert_generated_times(1);

        let cls_fake = ai::fake_classification()
            .reply(ai::ClassificationReply::new().boolean("ready", 0.95))
            .prevent_stray_classifications();
        let _ = ai::classify("Ready to publish?")
            .boolean("ready", "Is this ready?")
            .await
            .expect("fake classification succeeds");
        cls_fake.assert_classified_times(1);

        let img_fake = ai::fake_images()
            .reply(tiny_png_bytes())
            .prevent_stray_images();
        let _ = ai::image("Editorial cover illustration")
            .await
            .expect("fake image succeeds");
        img_fake.assert_generated_times(1);

        let audio_fake = ai::fake_audio()
            .reply(tiny_wav_bytes())
            .prevent_stray_audio();
        let _ = ai::audio("Read this article aloud")
            .await
            .expect("fake audio succeeds");
        audio_fake.assert_generated_times(1);

        let tr_fake = ai::fake_transcriptions()
            .reply("Transcribed field note.")
            .prevent_stray_transcriptions();
        let _ = ai::transcribe(ai::Attachment::from_bytes(tiny_wav_bytes(), "audio/wav"))
            .await
            .expect("fake transcription succeeds");
        tr_fake.assert_generated_times(1);

        // 3. Dispatch `AgentFailedOver` and `StepFailed` (with partial billed usage + secrets in
        //    upstream error) to verify failover & partial-step accounting without `AgentPrompted`.
        let spent_before_step_failed = daily_token_usage()
            .await
            .expect("daily tokens before StepFailed");
        laravel::event::dispatch(ai::events::AgentFailedOver {
            invocation_id: "inv_failover_01".to_owned(),
            agent: "BudgetAgent".to_owned(),
            from_provider: "anthropic".to_owned(),
            to_provider: "openai".to_owned(),
            error: "429 rate limited\nretry later".to_owned(),
        })
        .await
        .expect("dispatch AgentFailedOver");

        laravel::event::dispatch(ai::events::StepFailed {
            invocation_id: "inv_failed_step_01".to_owned(),
            step_number: 2,
            agent: "BudgetAgent".to_owned(),
            provider: "anthropic".to_owned(),
            model: "claude-sonnet".to_owned(),
            error: r#"502 upstream: {"header":"Bearer sk-leak-999999999999"} x-api-key:lc_secret_abc"#
                .to_owned(),
            usage: Some(Usage {
                input_tokens: 40,
                output_tokens: 15,
                ..Usage::default()
            }),
        })
        .await
        .expect("dispatch StepFailed");

        assert_eq!(
            daily_token_usage().await.expect("daily tokens after StepFailed"),
            spent_before_step_failed + 55,
            "StepFailed partial usage must be added to daily token budget"
        );

        // Verify all AI event types produced structured `AuditLog` rows.
        let rows = AuditLog::query()
            .filter(AuditLog::actor_type.eq("ai_sdk"))
            .get()
            .await
            .expect("query ai_sdk audit logs");

        let actions: Vec<&str> = rows.iter().map(|r| r.action.as_str()).collect();
        for expected in [
            "ai.agent.prompted",
            "ai.step.failed",
            "ai.tool.invoked",
            "ai.tool.failed",
            "ai.tool.approval_requested",
            "ai.agent.failed_over",
            "ai.embeddings.generated",
            "ai.classified",
            "ai.image.generated",
            "ai.audio.generated",
            "ai.transcription.generated",
        ] {
            assert!(
                actions.contains(&expected),
                "expected AuditLog action `{expected}`, got: {actions:?}"
            );
        }

        // Verify `StepFailed` row details and secret redaction.
        let step_failed_row = rows
            .iter()
            .find(|r| r.action == "ai.step.failed")
            .expect("StepFailed audit row");
        assert_eq!(step_failed_row.outcome, "error");
        let step_failed_raw = step_failed_row.diff_summary.as_deref().unwrap_or("");
        assert!(!step_failed_raw.contains("sk-leak-999999999999"), "{step_failed_raw}");
        assert!(!step_failed_raw.contains("lc_secret_abc"), "{step_failed_raw}");
        let step_failed_json: Value =
            serde_json::from_str(step_failed_raw).expect("valid StepFailed JSON");
        assert_eq!(step_failed_json["step_number"], 2);
        assert_eq!(step_failed_json["total_tokens"], 55);

        // Verify `AgentPrompted` row details.
        let prompted_row = rows
            .iter()
            .find(|r| r.action == "ai.agent.prompted")
            .expect("AgentPrompted audit row");
        assert_eq!(prompted_row.transport.as_deref(), Some("laravel_ai"));
        assert_eq!(prompted_row.outcome, "awaiting_approval");
        let prompted_json: Value =
            serde_json::from_str(prompted_row.diff_summary.as_deref().unwrap_or("{}"))
                .expect("valid AgentPrompted diff_summary JSON");
        assert_eq!(prompted_json["total_tokens"], 70);
        assert_eq!(prompted_json["input_tokens"], 45);
        assert_eq!(prompted_json["output_tokens"], 25);
        assert_eq!(prompted_json["cached_tokens"], 5);
        assert_eq!(prompted_json["stopped_by"], "approval");

        // Verify `ToolApprovalRequested` never leaks raw tool arguments.
        let approval_row = rows
            .iter()
            .find(|r| r.action == "ai.tool.approval_requested")
            .expect("ToolApprovalRequested audit row");
        let approval_raw = approval_row.diff_summary.as_deref().unwrap_or("");
        assert!(
            !approval_raw.contains("secret-draft-arg"),
            "ToolApprovalRequested audit must not persist raw tool argument payloads: {approval_raw}"
        );

        // Verify `AgentFailedOver` sanitized newline control characters.
        let failover_row = rows
            .iter()
            .find(|r| r.action == "ai.agent.failed_over")
            .expect("AgentFailedOver audit row");
        assert_eq!(failover_row.outcome, "failover");
        let failover_json: Value =
            serde_json::from_str(failover_row.diff_summary.as_deref().unwrap_or("{}"))
                .expect("valid failover JSON");
        assert_eq!(failover_json["from_provider"], "anthropic");
        assert_eq!(failover_json["to_provider"], "openai");
        assert!(!failover_json["error"].as_str().unwrap_or("").contains('\n'));

        // Verify daily token spend counter accumulated usage from AgentPrompted (and any fakes).
        assert!(
            daily_token_usage().await.expect("daily tokens") >= 70,
            "daily token spend counter must include AgentPrompted usage"
        );

        // Verify live `McpActionLogged` broadcast onto `private-cp.ai.inbox`.
        broadcasts.assert_broadcasted::<McpActionLogged>();
        broadcasts.assert_broadcasted_where::<McpActionLogged>(|sent| {
            sent.name == "mcp.action.logged"
                && !sent.queued
                && sent.channels == vec!["private-cp.ai.inbox".to_owned()]
                && sent.payload["actor_type"] == "ai_sdk"
                && sent.payload["transport"] == "laravel_ai"
                && sent.payload["action"] == "ai.agent.prompted"
        });
        broadcasts.assert_broadcasted_where::<McpActionLogged>(|sent| {
            sent.name == "mcp.action.logged"
                && sent.channels == vec!["private-cp.ai.inbox".to_owned()]
                && sent.payload["action"] == "ai.step.failed"
                && sent.payload["outcome"] == "error"
        });
    })
    .await;
}

// ---------------------------------------------------------------------------
// 4. Persisted Conversations Ownership 404 + `maintenance:prune` Integration
// ---------------------------------------------------------------------------

#[tokio::test]
async fn agent_conversations_enforce_owner_404_and_prune_via_maintenance_prune() {
    let dir = TempDir::new().expect("temp dir");
    let app = foundation_app(dir.path(), &[]);

    let (alice_conv_id, bob_id) = app
        .scope(async || {
            let alice = create!(User {
                name: "Alice Editor",
                email: "alice@fieldnotes.dev",
                password: "StrongPasswordAlice2026!",
            })
            .await
            .expect("create alice");

            let bob = create!(User {
                name: "Bob Editor",
                email: "bob@fieldnotes.dev",
                password: "StrongPasswordBob2026!",
            })
            .await
            .expect("create bob");

            let fake = ai::fake()
                .reply::<ConversationAgent>("Hello Alice!")
                .reply::<ConversationAgent>("Continuing Alice's thread.")
                .prevent_stray_prompts();

            // 1. Alice starts a persisted conversation.
            let turn1 = ConversationAgent
                .for_user(&alice)
                .prompt("Draft an intro paragraph")
                .await
                .expect("alice turn 1");
            let conv_id = turn1
                .conversation_id
                .clone()
                .expect("conversation_id persisted");

            // 2. Alice can resume her own conversation.
            let turn2 = ConversationAgent
                .for_user(&alice)
                .resume(&conv_id)
                .prompt("Make it shorter")
                .await
                .expect("alice turn 2");
            assert_eq!(turn2.output, "Continuing Alice's thread.");
            assert_eq!(turn2.conversation_id.as_deref(), Some(conv_id.as_str()));

            // 3. Bob attempting to resume Alice's conversation MUST fail with 404 (never prompting AI).
            let err = ConversationAgent
                .for_user(&bob)
                .resume(&conv_id)
                .prompt("Read Alice's history")
                .await
                .expect_err("cross-user conversation access must fail with 404");
            assert_eq!(err.status(), StatusCode::NOT_FOUND);
            fake.assert_prompted_times::<ConversationAgent>(2);

            (conv_id, bob.id)
        })
        .await;

    // 4. Advance clock 45 days so Alice's conversation is expired, and create a fresh one for Bob.
    app.travel(45.days());

    let bob_conv_id = app
        .scope(async move || {
            let bob = User::find_or_fail(bob_id).await.expect("reload bob");
            let _fake = ai::fake()
                .reply::<ConversationAgent>("Fresh reply for Bob.")
                .prevent_stray_prompts();
            let resp = ConversationAgent
                .for_user(&bob)
                .prompt("Brand new thread")
                .await
                .expect("bob fresh thread");
            resp.conversation_id.expect("bob conversation_id")
        })
        .await;

    // 5. Dry-run reports 1 eligible AI conversation without deleting anything.
    let dry_res = app.command("maintenance:prune --dry-run --json").await;
    dry_res.assert_successful();
    let dry_report: MaintenancePruneReport =
        serde_json::from_str(dry_res.output()).expect("parse dry-run json");
    assert!(dry_report.ok);
    assert!(dry_report.ai_conversations.table_present);
    assert_eq!(dry_report.ai_conversations.retention_days, 30);
    assert_eq!(dry_report.ai_conversations.rows, 1);

    // 6. `--ai-conversations-days 0` disables pruning and preserves Alice's aged thread.
    let disabled_res = app
        .command("maintenance:prune --ai-conversations-days 0 --json")
        .await;
    disabled_res.assert_successful();
    let disabled_report: MaintenancePruneReport =
        serde_json::from_str(disabled_res.output()).expect("parse disabled json");
    assert_eq!(disabled_report.ai_conversations.retention_days, 0);
    assert_eq!(disabled_report.ai_conversations.rows, 0);

    // 7. Live prune deletes Alice's 45-day-old conversation + its messages and keeps Bob's thread.
    let live_res = app.command("maintenance:prune --json").await;
    live_res.assert_successful();
    let live_report: MaintenancePruneReport =
        serde_json::from_str(live_res.output()).expect("parse live prune json");
    assert!(live_report.ok);
    assert_eq!(live_report.ai_conversations.rows, 1);

    app.scope(async move || {
        let remaining_convs = db::table("agent_conversations")
            .count()
            .await
            .expect("count conversations");
        assert_eq!(remaining_convs, 1);

        let alice_msgs = db::table("agent_conversation_messages")
            .filter(db::col("conversation_id").eq(alice_conv_id.as_str()))
            .count()
            .await
            .expect("count alice messages");
        assert_eq!(alice_msgs, 0, "pruned conversation's messages must be deleted");

        let bob_msgs = db::table("agent_conversation_messages")
            .filter(db::col("conversation_id").eq(bob_conv_id.as_str()))
            .count()
            .await
            .expect("count bob messages");
        assert!(bob_msgs >= 2, "fresh conversation's messages must survive pruning");
    })
    .await;

    // 8. `STOKE_PRUNE_AI_CONVERSATIONS_DAYS=0` via Laravel Env preserves aged rows,
    //    and invalid value fails closed (exit 1).
    let dir_env = TempDir::new().expect("temp dir env");
    let app_env_zero = foundation_app(dir_env.path(), &[("STOKE_PRUNE_AI_CONVERSATIONS_DAYS", "0")]);
    app_env_zero
        .scope(async || {
            let user = create!(User {
                name: "Keep User",
                email: "keep@fieldnotes.dev",
                password: "StrongPasswordKeep2026!",
            })
            .await
            .expect("create user");
            let _fake = ai::fake()
                .reply::<ConversationAgent>("Preserved")
                .prevent_stray_prompts();
            ConversationAgent
                .for_user(&user)
                .prompt("Keep forever")
                .await
                .expect("create conv");
        })
        .await;
    app_env_zero.travel(90.days());
    let keep_res = app_env_zero.command("maintenance:prune --json").await;
    keep_res.assert_successful();
    let keep_report: MaintenancePruneReport =
        serde_json::from_str(keep_res.output()).expect("parse keep report");
    assert_eq!(keep_report.ai_conversations.retention_days, 0);
    assert_eq!(keep_report.ai_conversations.rows, 0);

    let app_env_bad = foundation_app(
        dir_env.path(),
        &[("STOKE_PRUNE_AI_CONVERSATIONS_DAYS", "not-a-number")],
    );
    let bad_res = app_env_bad.command("maintenance:prune").await;
    bad_res.assert_exit_code(1);
    assert!(
        bad_res
            .error_output()
            .contains("STOKE_PRUNE_AI_CONVERSATIONS_DAYS")
    );
}

// ---------------------------------------------------------------------------
// 5. Attachment Safety (`safe_asset_attachment`)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn safe_asset_attachment_allows_valid_media_and_blocks_svgs_traversal_symlinks_and_oversized() {
    let dir = TempDir::new().expect("temp dir");
    let asset_root = dir.path().join("assets");
    std::fs::create_dir_all(&asset_root).expect("create asset root");

    let disk = Arc::new(LocalMediaDisk::new(&asset_root));
    let media = MediaService::new("public", disk, MediaConfig::default());

    // 1. Valid PNG image read cleanly into Attachment::from_bytes (Base64).
    let png = tiny_png_bytes();
    media
        .upload("heroes/cover.png", png.clone(), Some("image/png"))
        .await
        .expect("upload valid png");

    let att = safe_asset_attachment(&media, "heroes/cover.png", 1024 * 1024, &["image/*"])
        .await
        .expect("valid png attachment");
    assert_eq!(att.media_type, "image/png");
    assert_eq!(att.filename.as_deref(), Some("cover.png"));
    assert!(matches!(att.source, AttachmentSource::Base64 { .. }));

    // 2. Valid WAV audio and audio-only M4A/MP4 containers read cleanly when audio/* is allowed.
    std::fs::write(asset_root.join("note.wav"), tiny_wav_bytes()).expect("write wav");
    let wav_att = safe_asset_attachment(&media, "note.wav", 1024 * 1024, &["audio/*"])
        .await
        .expect("valid wav attachment");
    assert_eq!(wav_att.media_type, "audio/wav");
    assert_eq!(wav_att.filename.as_deref(), Some("note.wav"));

    let m4a_header = [
        0x00, 0x00, 0x00, 0x14, b'f', b't', b'y', b'p', b'M', b'4', b'A', b' ', 0x00, 0x00, 0x00,
        0x00, b'i', b's', b'o', b'm',
    ];
    std::fs::write(asset_root.join("podcast.mp4"), m4a_header).expect("write audio-only mp4");
    let mp4_audio_att = safe_asset_attachment(&media, "podcast.mp4", 1024 * 1024, &["audio/*"])
        .await
        .expect("audio-only M4A-branded mp4 should normalize to audio/mp4");
    assert_eq!(mp4_audio_att.media_type, "audio/mp4");
    assert_eq!(mp4_audio_att.filename.as_deref(), Some("podcast.mp4"));

    let video_mp4_header = [
        0x00, 0x00, 0x00, 0x14, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm', 0x00, 0x00, 0x02,
        0x00, b'i', b's', b'o', b'm',
    ];
    std::fs::write(asset_root.join("clip.mp4"), video_mp4_header).expect("write video mp4");
    let video_under_audio = safe_asset_attachment(&media, "clip.mp4", 1024 * 1024, &["audio/*"])
        .await
        .expect_err("regular video mp4 must stay video/mp4 and be rejected under audio/*");
    assert!(matches!(
        video_under_audio,
        AiAttachmentError::DisallowedMime { .. }
    ));

    // 3. Disallowed MIME rejected (WAV when only image/* allowed).
    let wrong_mime = safe_asset_attachment(&media, "note.wav", 1024 * 1024, &["image/*"])
        .await
        .expect_err("wav must be rejected under image/* allowlist");
    assert!(matches!(wrong_mime, AiAttachmentError::DisallowedMime { .. }));

    // 4. Oversized file rejected cleanly before full read.
    let too_big = safe_asset_attachment(&media, "heroes/cover.png", 16, &["image/*"])
        .await
        .expect_err("oversized attachment must fail");
    assert!(matches!(too_big, AiAttachmentError::TooLarge { .. }));
    assert_eq!(too_big.status_code(), StatusCode::PAYLOAD_TOO_LARGE);

    // 5. SVGs unconditionally blocked EVEN when caller passes `image/svg+xml`, `image/*`, or `*/*`,
    //    AND when an SVG payload is disguised with a `.png` extension!
    let svg_payload = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
    std::fs::write(asset_root.join("vector.svg"), svg_payload).expect("write svg");
    std::fs::write(asset_root.join("disguised.png"), svg_payload).expect("write disguised svg");

    for allowlist in [
        &["image/svg+xml"][..],
        &["image/*"][..],
        &["*/*"][..],
    ] {
        let svg_err = safe_asset_attachment(&media, "vector.svg", 1024 * 1024, allowlist)
            .await
            .expect_err("svg must always be blocked");
        assert!(matches!(svg_err, AiAttachmentError::SvgNotAllowed));
    }

    let disguised_err = safe_asset_attachment(&media, "disguised.png", 1024 * 1024, &["image/*"])
        .await
        .expect_err("svg disguised as png must be blocked");
    assert!(matches!(disguised_err, AiAttachmentError::SvgNotAllowed));

    // 6. Disguised HTML / shell script / UTF-16LE BOM disguised as MP3 rejected.
    std::fs::write(asset_root.join("evil.png"), b"<!DOCTYPE html><html><script>x</script></html>")
        .expect("write html");
    let html_err = safe_asset_attachment(&media, "evil.png", 1024 * 1024, &["*/*"])
        .await
        .expect_err("html disguised as png must be blocked");
    assert!(matches!(html_err, AiAttachmentError::DisallowedMime { .. }));

    // UTF-16LE BOM (`0xFF 0xFE`) disguised as `.mp3` must NOT fool MP3 frame-sync detection.
    let mut utf16_html = vec![0xFF, 0xFE];
    for ch in "<svg></svg>".encode_utf16() {
        utf16_html.extend_from_slice(&ch.to_le_bytes());
    }
    std::fs::write(asset_root.join("utf16.mp3"), &utf16_html).expect("write utf16 mp3");
    let utf16_err = safe_asset_attachment(&media, "utf16.mp3", 1024 * 1024, &["audio/*"])
        .await
        .expect_err("UTF-16LE BOM disguised as mp3 must be rejected");
    assert!(matches!(utf16_err, AiAttachmentError::DisallowedMime { .. }));

    // 7. Path traversal, absolute paths, backslashes, and sidecars rejected.
    for bad_path in [
        "../secret.png",
        "heroes/../../etc/passwd",
        "/etc/passwd",
        "heroes\\cover.png",
        "heroes/.meta/cover.png.yaml",
        "",
    ] {
        let err = safe_asset_attachment(&media, bad_path, 1024 * 1024, &["*/*"])
            .await
            .expect_err(&format!("expected InvalidPath for {bad_path:?}"));
        assert!(
            matches!(err, AiAttachmentError::InvalidPath(_)),
            "expected InvalidPath for {bad_path:?}, got {err:?}"
        );
    }

    // 8. Symlink escaping asset root rejected.
    #[cfg(unix)]
    {
        let outside = TempDir::new().expect("outside dir");
        let secret_png = outside.path().join("secret.png");
        std::fs::write(&secret_png, &png).expect("write outside png");
        std::os::unix::fs::symlink(&secret_png, asset_root.join("escape.png"))
            .expect("create escaping symlink");

        let sym_err = safe_asset_attachment(&media, "escape.png", 1024 * 1024, &["image/*"])
            .await
            .expect_err("symlink escape must be rejected");
        assert!(
            matches!(sym_err, AiAttachmentError::InvalidPath(_)),
            "expected InvalidPath on symlink escape, got {sym_err:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 6. `stoke ai:status [--json]` CLI Diagnostics & Zero-Secret Guarantee
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ai_status_command_reports_json_and_text_without_ever_leaking_api_keys() {
    let dir = TempDir::new().expect("temp dir");

    // 1. Default zero-key workspace.
    let default_app = foundation_app(dir.path(), &[]);
    let default_res = default_app.command("ai:status --json").await;
    default_res.assert_successful();
    assert!(
        default_res.error_output().is_empty(),
        "expected empty stderr in --json mode, got: {:?}",
        default_res.error_output()
    );
    let default_report: AiStatusReport =
        serde_json::from_str(default_res.output()).expect("valid default ai:status json");
    assert!(!default_report.enabled);
    assert!(default_report.draft_only_policy);
    assert!(default_report.active_providers.is_empty());
    assert!(default_report.configured_capabilities.values().all(|ready| !*ready));
    assert!(default_report.conversations_table_present);
    assert_eq!(default_report.conversations_count, Some(0));

    // 2. Configured workspace with secret keys, failover, daily budget, usage, and a conversation.
    let secret_openai = "sk-live-openai-super-secret-value-999";
    let secret_anthropic = "sk-ant-super-secret-value-888";
    let enabled_app = foundation_app(
        dir.path(),
        &[
            ("STOKE_AI_ENABLED", "true"),
            ("STOKE_AI_PROVIDER", "anthropic"),
            ("STOKE_AI_FALLBACK_PROVIDERS", "openai"),
            ("STOKE_AI_DAILY_TOKEN_BUDGET", "5000"),
            ("ANTHROPIC_API_KEY", secret_anthropic),
            ("OPENAI_API_KEY", secret_openai),
        ],
    );

    enabled_app
        .scope(async || {
            let user = create!(User {
                name: "Status Editor",
                email: "status@fieldnotes.dev",
                password: "StrongPasswordStatus2026!",
            })
            .await
            .expect("create user");

            let _fake = ai::fake()
                .script::<ConversationAgent>([Reply::text("Status reply").with_usage(Usage {
                    input_tokens: 120,
                    output_tokens: 80,
                    ..Usage::default()
                })])
                .prevent_stray_prompts();

            ConversationAgent
                .for_user(&user)
                .prompt("Check status")
                .await
                .expect("run conversation turn");
        })
        .await;

    let json_res = enabled_app.command("ai:status --json").await;
    json_res.assert_successful();
    let json_raw = json_res.output();
    assert!(!json_raw.contains(secret_openai), "JSON output must NEVER leak OPENAI_API_KEY");
    assert!(
        !json_raw.contains(secret_anthropic),
        "JSON output must NEVER leak ANTHROPIC_API_KEY"
    );

    let report: AiStatusReport =
        serde_json::from_str(json_raw).expect("parse configured ai:status json");
    assert!(report.enabled);
    assert!(report.alt_text_enabled);
    assert_eq!(report.default_provider, INTERNAL_AI_FAILOVER_PROVIDER_NAME);
    assert_eq!(report.fallback_providers, vec!["openai".to_owned()]);
    assert!(report.active_providers.contains(&"anthropic".to_owned()));
    assert!(report.active_providers.contains(&"openai".to_owned()));
    assert_eq!(report.configured_capabilities.get("text"), Some(&true));
    assert_eq!(report.token_budget.used_tokens, 200);
    assert_eq!(report.token_budget.daily_limit, Some(5_000));
    assert_eq!(report.token_budget.remaining_tokens, Some(4_800));
    assert!(!report.token_budget.exhausted);
    assert!(report.conversations_table_present);
    assert_eq!(report.conversations_count, Some(1));

    // Plain-text mode also renders cleanly without leaking secrets.
    let plain_res = enabled_app.command("ai:status").await;
    plain_res
        .assert_successful()
        .assert_output_contains("Stoke AI Status")
        .assert_output_contains("Alt-text enabled:   yes")
        .assert_output_contains("200 / 5000 tokens")
        .assert_output_contains("Stored Conversations: 1");
    assert!(!plain_res.output().contains(secret_openai));
    assert!(!plain_res.output().contains(secret_anthropic));

    // 3. Unmigrated database still succeeds cleanly (reports `conversations_table_present: false`).
    let unmigrated_app = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1haS11bm1pZ3JhdGVkLWtleS0zMg==",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CACHE_STORE", "memory"),
        ])
        .create();
    let unmigrated_res = unmigrated_app.command("ai:status --json").await;
    unmigrated_res.assert_successful();
    let unmigrated_report: AiStatusReport =
        serde_json::from_str(unmigrated_res.output()).expect("valid unmigrated ai:status json");
    assert!(!unmigrated_report.conversations_table_present);
    assert_eq!(unmigrated_report.conversations_count, None);
}

#[tokio::test]
async fn workspace_ai_config_uses_clean_env_baseline_without_leaking_host_failover() {
    let dir = TempDir::new().expect("temp dir");
    let app = foundation_app(
        dir.path(),
        &[
            ("STOKE_AI_ENABLED", "true"),
            ("STOKE_AI_PROVIDER", "anthropic"),
            ("STOKE_AI_FALLBACK_PROVIDERS", "openai"),
            ("ANTHROPIC_API_KEY", "sk-ant-host-key"),
            ("OPENAI_API_KEY", "sk-openai-host-key"),
            ("AI_IMAGES_PROVIDER", "openai"),
        ],
    );

    app.scope(async || {
        // Singleton `AiEnvBaseline` is registered in both `Config` and the service container.
        let from_config = current_ai_env_baseline().expect("AiEnvBaseline registered in Config");
        let from_container = laravel::resolve::<AiEnvBaseline>()
            .await
            .expect("AiEnvBaseline registered in container");
        assert!(from_config.explicit_images_provider);
        assert!(!from_config.explicit_audio_provider);
        assert!(!from_config.explicit_transcription_provider);
        assert!(from_container.explicit_images_provider);
        assert!(
            from_config
                .ai
                .provider(INTERNAL_AI_FAILOVER_PROVIDER_NAME)
                .is_none()
        );

        let app_cfg = laravel::config();
        let host_ai = app_cfg.section::<Ai>();
        assert_eq!(host_ai.default, INTERNAL_AI_FAILOVER_PROVIDER_NAME);

        // 1. Target workspace with no provider/fallbacks must NOT inherit host `"stoke-default"`.
        let mut ext_default = StokeConfig::default();
        ext_default.ai.enabled = true;
        let derived_default =
            build_ai_config_for_workspace(host_ai, &ext_default).expect("derive default workspace");
        assert_ne!(derived_default.default, INTERNAL_AI_FAILOVER_PROVIDER_NAME);
        assert!(
            derived_default
                .provider(INTERNAL_AI_FAILOVER_PROVIDER_NAME)
                .is_none(),
            "host stoke-default failover must never leak into --path workspaces"
        );

        // 2. Target workspace with `provider: openai` routes `audio` & `transcription` to `openai`
        //    while respecting explicit `AI_IMAGES_PROVIDER=openai`.
        let mut ext_openai = StokeConfig::default();
        ext_openai.ai.enabled = true;
        ext_openai.ai.provider = Some("openai".to_owned());
        let derived_openai =
            build_ai_config_for_workspace(host_ai, &ext_openai).expect("derive openai workspace");
        assert_eq!(derived_openai.default, "openai");
        assert_eq!(derived_openai.default_audio, "openai");
        assert_eq!(derived_openai.default_transcription, "openai");
        assert_eq!(derived_openai.default_images, "openai");
    })
    .await;
}

#[tokio::test]
async fn ambient_custom_ai_provider_allows_boot_when_disabled_and_review_sink_deduplicates_open_reviews()
{
    use stoke_mcp::{EditorialReviewRequest, EditorialReviewSink as _};

    let dir = TempDir::new().expect("temp dir");
    let app = foundation_app(dir.path(), &[("AI_PROVIDER", "custom_shell_gateway")]);

    // 1. `stoke ai:status --json` succeeds cleanly despite an ambient custom `AI_PROVIDER`
    //    when `ai.enabled == false`.
    let status_res = app.command("ai:status --json").await;
    status_res.assert_successful();
    let report: AiStatusReport =
        serde_json::from_str(status_res.output()).expect("parse ai:status json");
    assert!(!report.enabled);
    assert!(report.configured_capabilities.values().all(|ready| !*ready));

    app.scope(async || {
        let stoke_cfg = laravel::resolve::<StokeConfig>()
            .await
            .expect("resolve StokeConfig");
        let app_cfg = laravel::config();
        let ai_cfg = app_cfg.section::<Ai>();

        // 2. Call-time capability guard fails closed with 503 ai_not_configured.
        let err = ensure_ai_capability(&stoke_cfg, ai_cfg, AiCapability::Text).unwrap_err();
        assert_eq!(err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.error_code(), "ai_not_configured");

        // 3. `resolve_live_ai_config` maps invalid enabled provider to `AiUnavailable::NotConfigured`.
        let mut enabled_unknown = (*stoke_cfg).clone();
        enabled_unknown.ai.enabled = true;
        let live_err = resolve_live_ai_config(ai_cfg, &enabled_unknown).unwrap_err();
        assert_eq!(live_err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(live_err.error_code(), "ai_not_configured");

        // 4. `SqlEditorialReviewSink::submit_for_review` deduplicates open `in_review` rows for
        //    `(entry_id, site)`, updating `notes` in place while preserving original `base_etag`
        //    and `base_revision_id`.
        let ctx = laravel::context::Context::current().expect("active context");
        let sink = SqlEditorialReviewSink::new(ctx);

        let first = sink
            .submit_for_review(EditorialReviewRequest {
                entry_id: "01JDEDUP000000000000000001".to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                author_id: None,
                notes: Some("First MCP draft submission".to_owned()),
                before_etag: Some("etag-before-ai-v1".to_owned()),
                before_snapshot: Some("---\ntitle: Original Pre-AI\n---\nBody v1\n".to_owned()),
            })
            .await
            .expect("first review submit");
        let first_id = first.review_id.expect("first review_id");
        let first_row = EditorialReview::find(first_id)
            .await
            .expect("find first")
            .expect("first row");
        assert_eq!(first_row.base_etag.as_deref(), Some("etag-before-ai-v1"));
        let orig_base_rev_id = first_row.base_revision_id;
        assert!(orig_base_rev_id.is_some());

        let second = sink
            .submit_for_review(EditorialReviewRequest {
                entry_id: "01JDEDUP000000000000000001".to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                author_id: None,
                notes: Some("Second MCP draft revision".to_owned()),
                before_etag: Some("etag-intermediate-draft-v2".to_owned()),
                before_snapshot: Some("---\ntitle: Intermediate Draft\n---\nBody v2\n".to_owned()),
            })
            .await
            .expect("second review submit");
        assert_eq!(
            second.review_id,
            Some(first_id),
            "second submit for same (entry_id, site) must reuse open in_review row"
        );

        let all_open = EditorialReview::query()
            .filter(EditorialReview::entry_id.eq("01JDEDUP000000000000000001"))
            .filter(EditorialReview::site.eq("default"))
            .filter(EditorialReview::status.eq("in_review"))
            .get()
            .await
            .expect("query open reviews");
        assert_eq!(all_open.len(), 1, "must not insert duplicate open in_review rows");
        assert_eq!(all_open[0].id, first_id);
        assert_eq!(all_open[0].notes.as_deref(), Some("Second MCP draft revision"));
        assert_eq!(
            all_open[0].base_etag.as_deref(),
            Some("etag-before-ai-v1"),
            "original pre-AI base_etag must be preserved"
        );
        assert_eq!(
            all_open[0].base_revision_id, orig_base_rev_id,
            "original pre-AI base_revision_id must be preserved"
        );
    })
    .await;
}
