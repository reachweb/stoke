//! Integration & security test suite for `R8.1` Wave 5 — Embedded `StokeEditorialAgent`,
//! RBAC CMS Tool Bridge, Persisted Conversations, Multi-Protocol Streaming, Human-in-the-Loop
//! Approvals, and Durable `AiEditorialTaskWorkflow`:
//!
//! 1. Agent configuration invariants (`cache_instructions`, `cache_tool_definitions`,
//!    `tool_call_concurrency = 4`, `max_conversation_messages = 50`, `Stop::after_steps` +
//!    `Stop::on_token_budget`, `prepare_step` history pruning via `ai::prune_messages`,
//!    `StokeTokenBudgetMiddleware`).
//! 2. Strict CP `Role` RBAC isolation across all read & write tools (`list_collections`,
//!    `get_blueprint`, `query_entries`, `get_entry`, `search_content` hybrid FTS5+semantic,
//!    `validate_project`, `check_broken_links`, `list_assets`, `upsert_entry_draft`,
//!    `delete_entry`, `update_asset_meta`), plus `ToolContext::progress` streaming updates and
//!    delegated sub-agents (`SeoAssistantAgent`, `TranslatorAgent` via `tools::agent`).
//! 3. Persisted per-user conversations (`GET/DELETE /cp/api/ai/conversations`, cross-user `404`,
//!    disabled AI `503 ai_not_configured`, guest `401`).
//! 4. Multi-protocol streaming SSE (`?protocol=default|vercel|ag_ui`, `x-vercel-ai-ui-message-stream: v1`,
//!    AG-UI `RUN_STARTED`/`TEXT_MESSAGE_CONTENT`/`RUN_FINISHED`/`interrupt`, `Cache-Control: private, no-store`).
//! 5. Tool approval pause -> `409 ApprovalMismatch` -> Reject -> Edit -> Approve flows on
//!    `delete_entry` (live backlink count in reason), `upsert_entry_draft` (Published/Scheduled/V2.3
//!    lineage + Blueprint `422` self-repair), and `update_asset_meta` (non-empty alt/caption overwrite).
//! 6. `draft_only_policy` enforcement (cannot write or publish live without approval; downgrades
//!    requested `published` writes to `in_review` + `EditorialReview`; blocks live/scheduled edits).
//! 7. Durable `AiEditorialTaskWorkflow` + `private-cp.ai.task.{task_id}` Reverb channel auth +
//!    `POST /cp/api/ai/tasks` + `POST /cp/api/ai/tasks/{task_id}/decide` across simulated restart,
//!    including live RBAC role-revocation enforcement on resume.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use app::ai::agents::{
    EDITORIAL_MAX_CONVERSATION_MESSAGES, EDITORIAL_PRUNE_MESSAGE_THRESHOLD,
    EDITORIAL_TOOL_CALL_CONCURRENCY, GeneratedSeoMeta, SeoAssistantAgent, StokeEditorialAgent,
    TranslatedEntryPatch, TranslatorAgent,
};
use app::ai::tools::EditorSession;
use app::compat::ai::record_daily_token_usage;
use app::models::{AuditLog, EditorialReview, EntrySchedule, Revision, Role, User};
use app::state::AppState;
use app::workflows::{
    AiEditorialTaskOutcome, AiEditorialTaskWorkflow, ai_editorial_task_channel_name,
    ai_editorial_task_token,
};
use laravel::Application;
use laravel::ai::{
    self, Agent as _, ContentPart, Decision, Decisions, Message, Reply, StoppedBy, ToolCall,
    ToolOutput, ToolResult,
};
use laravel::broadcast;
use laravel::cache;
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use serde_json::{Value, json};
use stoke_core::schema::{EntryStatus, FieldValue};
use tempfile::TempDir;

const ARTICLE_PUB_ID: &str = "01JW5ARTPUB000000000000001";
const ARTICLE_DRAFT_ID: &str = "01JW5ARTDRF000000000000002";
const ARTICLE_SCHED_ID: &str = "01JW5ARTSCH000000000000003";
const ARTICLE_ORIGIN_DRAFT_ID: &str = "01JW5ARTORG000000000000004";
const ARTICLE_FR_PUB_ID: &str = "01JW5ARTFRP000000000000005";
const ARTICLE_REF_ID: &str = "01JW5ARTREF000000000000006";
const PAGE_PUB_ID: &str = "01JW5PAGPUB000000000000001";

const TEST_REVERB_APP_KEY: &str = "stoke-studio-key";
const TEST_REVERB_APP_SECRET: &str = "stoke-studio-secret-never-expose";

fn tiny_png_bytes() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([27, 27, 31, 255]));
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png)
        .expect("encode png");
    buf.into_inner()
}

fn build_studio_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/pages")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles/en")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles/fr")).unwrap();
    fs::create_dir_all(root.join("content/collections/pages/en")).unwrap();
    fs::create_dir_all(root.join("content/trees/navigations/en")).unwrap();
    fs::create_dir_all(root.join("storage/app/public/assets/heroes/.meta")).unwrap();
    fs::create_dir_all(root.join("templates/articles")).unwrap();
    fs::create_dir_all(root.join("templates/pages")).unwrap();

    fs::write(
        root.join("config/stoke.yaml"),
        r##"
brand:
  name: Fieldnotes Journal
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: en
    name: English
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
  - handle: fr
    name: French
    locale: fr
    url_prefix: /fr
    url: https://fieldnotes.dev
    default: false
    fallback_site: en
media:
  max_width: 2048
  max_height: 2048
  max_upload_bytes: 5242880
"##,
    )
    .unwrap();

    fs::write(
        root.join("blueprints/collections/articles/article.yaml"),
        r#"
handle: article
namespace: collections/articles
title: Article
sections:
  main:
    display: Content
    placement: main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
      - handle: summary
        display: Summary
        type: textarea
        localizable: true
      - handle: related
        display: Related Articles
        type: entries
        config:
          collections:
            - articles
"#,
    )
    .unwrap();

    fs::write(
        root.join("blueprints/collections/pages/page.yaml"),
        r#"
handle: page
namespace: collections/pages
title: Page
sections:
  main:
    display: Content
    placement: main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: secret_notes
        display: Secret Notes
        type: textarea
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show\ndefault_blueprint: collections/articles/article\n",
    )
    .unwrap();

    fs::write(
        root.join("content/collections/pages/collection.yaml"),
        "title: Pages\nroute: /{slug}\ntemplate: pages/show\ndefault_blueprint: collections/pages/page\n",
    )
    .unwrap();

    fs::write(
        root.join("templates/articles/show.html"),
        "<!doctype html><html><body><h1>{{ entry.title }}</h1><p>{{ entry.summary }}</p><a href=\"/articles/published-guide\">Guide</a></body></html>",
    )
    .unwrap();

    fs::write(
        root.join("templates/pages/show.html"),
        "<!doctype html><html><body><h1>{{ entry.title }}</h1><p>{{ entry.secret_notes }}</p></body></html>",
    )
    .unwrap();

    // Published article
    fs::write(
        root.join("content/collections/articles/en/published-guide.md"),
        format!(
            r#"---
id: {ARTICLE_PUB_ID}
blueprint: collections/articles/article
site: en
slug: published-guide
status: published
published_at: 2026-12-01T10:00:00Z
updated_at: 2026-12-18T10:00:00Z
title: Published Flat-File Guide
summary: Architecture notes for flat-file content.
---
Full guide on deterministic flat-file CMS builds.
"#
        ),
    )
    .unwrap();

    // Draft article referenced by ARTICLE_REF_ID + main navigation (2 live backlinks!)
    fs::write(
        root.join("content/collections/articles/en/winter-draft.md"),
        format!(
            r#"---
id: {ARTICLE_DRAFT_ID}
blueprint: collections/articles/article
site: en
slug: winter-draft
status: draft
updated_at: 2026-12-19T10:00:00Z
title: Winter Draft Notes
summary: Early draft notes on semantic search.
---
Draft markdown body discussing semantic search and vector ranking.
"#
        ),
    )
    .unwrap();

    // Referring article pointing to ARTICLE_DRAFT_ID via `related` field
    fs::write(
        root.join("content/collections/articles/en/referring-note.md"),
        format!(
            r#"---
id: {ARTICLE_REF_ID}
blueprint: collections/articles/article
site: en
slug: referring-note
status: draft
updated_at: 2026-12-19T11:00:00Z
title: Referring Editorial Note
summary: Points to the winter draft.
related:
  - {ARTICLE_DRAFT_ID}
---
Cross-referencing entry.
"#
        ),
    )
    .unwrap();

    // Scheduled article (V2.3 protection test)
    fs::write(
        root.join("content/collections/articles/en/scheduled-launch.md"),
        format!(
            r#"---
id: {ARTICLE_SCHED_ID}
blueprint: collections/articles/article
site: en
slug: scheduled-launch
status: scheduled
published_at: 2027-01-15T12:00:00Z
updated_at: 2026-12-19T12:00:00Z
title: Scheduled Launch Announcement
summary: Scheduled for release next month.
---
Embargoed announcement.
"#
        ),
    )
    .unwrap();

    // Draft origin entry whose French translation is Published (V2.3 ancestor lineage test)
    fs::write(
        root.join("content/collections/articles/en/origin-draft.md"),
        format!(
            r#"---
id: {ARTICLE_ORIGIN_DRAFT_ID}
blueprint: collections/articles/article
site: en
slug: origin-draft
status: draft
updated_at: 2026-12-19T13:00:00Z
title: Origin Draft Inherited By French
summary: Shared summary inherited by live French entry.
---
Origin draft body.
"#
        ),
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/fr/origin-draft-fr.md"),
        format!(
            r#"---
id: {ARTICLE_FR_PUB_ID}
blueprint: collections/articles/article
site: fr
origin_id: {ARTICLE_ORIGIN_DRAFT_ID}
slug: origin-draft-fr
status: published
published_at: 2026-12-10T10:00:00Z
updated_at: 2026-12-19T14:00:00Z
title: Version Francaise Publiee
---
Contenu publie.
"#
        ),
    )
    .unwrap();

    // Restricted collection entry (`pages`)
    fs::write(
        root.join("content/collections/pages/en/internal-roadmap.md"),
        format!(
            r#"---
id: {PAGE_PUB_ID}
blueprint: collections/pages/page
site: en
slug: internal-roadmap
status: published
published_at: 2026-12-01T10:00:00Z
updated_at: 2026-12-18T10:00:00Z
title: Confidential Internal Roadmap
secret_notes: Top-secret Q4 executive plans.
---
Restricted page body only visible to page editors.
"#
        ),
    )
    .unwrap();

    // Navigation referencing ARTICLE_DRAFT_ID (2nd backlink)
    fs::write(
        root.join("content/trees/navigations/en/main.yaml"),
        format!(
            r#"title: Main Navigation
tree:
  - id: nav_1
    title: Winter Draft Link
    entry_id: {ARTICLE_DRAFT_ID}
"#
        ),
    )
    .unwrap();

    // Assets: one with existing non-empty alt/caption, one with empty alt
    fs::write(
        root.join("storage/app/public/assets/heroes/with-alt.png"),
        tiny_png_bytes(),
    )
    .unwrap();
    fs::write(
        root.join("storage/app/public/assets/heroes/.meta/with-alt.png.yaml"),
        "alt: Existing hero description\ncaption: Existing hero caption\nfocal_point:\n  - 0.5\n  - 0.5\nwidth: 4\nheight: 4\nmime: image/png\nbytes: 69\n",
    )
    .unwrap();

    fs::write(
        root.join("storage/app/public/assets/heroes/blank-alt.png"),
        tiny_png_bytes(),
    )
    .unwrap();
    fs::write(
        root.join("storage/app/public/assets/heroes/.meta/blank-alt.png.yaml"),
        "focal_point:\n  - 0.5\n  - 0.5\nwidth: 4\nheight: 4\nmime: image/png\nbytes: 69\n",
    )
    .unwrap();

    dir
}

fn studio_app(root: &Path, extra_envs: &[(&str, &str)]) -> Application {
    let mut envs: Vec<(&str, &str)> = vec![
        ("DB_CONNECTION", "sqlite"),
        ("DATABASE_URL", "sqlite::memory:"),
        // Tests default to the in-memory store; task inspection reads the production journal table.
        ("WORKFLOW_STORE", "database"),
        ("BROADCAST_CONNECTION", "reverb"),
        ("REVERB_APP_ID", "stoke-studio-app"),
        ("REVERB_APP_KEY", TEST_REVERB_APP_KEY),
        ("REVERB_APP_SECRET", TEST_REVERB_APP_SECRET),
        ("REVERB_HOST", "127.0.0.1"),
        ("REVERB_PORT", "8080"),
        ("REVERB_SCHEME", "http"),
        ("STOKE_AI_ENABLED", "true"),
        ("STOKE_AI_PROVIDER", "openai"),
        ("OPENAI_API_KEY", "sk-test-fake-studio-key"),
        ("STOKE_AI_DRAFT_ONLY_POLICY", "false"),
        ("STOKE_AI_RATE_LIMIT_RPM", "120"),
    ];
    envs.extend_from_slice(extra_envs);
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs(envs)
        .refresh_database()
        .create()
}

async fn assign_role(user: &User, role: &Role) -> laravel::Result<()> {
    let uid = user.id;
    let rid = role.id;
    db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
        .insert()
        .await?;
    Ok(())
}

async fn create_admin_user(name: &str, email: &str) -> laravel::Result<User> {
    create!(User {
        name: name,
        email: email,
        password: "password-secret-123",
        is_super_admin: true,
    })
    .await
}

async fn create_user_with_permissions(
    name: &str,
    email: &str,
    role_handle: &str,
    permissions: Value,
) -> laravel::Result<User> {
    let role = create!(Role {
        handle: role_handle,
        title: role_handle,
        permissions: permissions,
    })
    .await?;
    let user = create!(User {
        name: name,
        email: email,
        password: "password-secret-123",
    })
    .await?;
    assign_role(&user, &role).await?;
    Ok(user)
}

/// Extracts all JSON payloads from default Laravel SSE `event: <name>\ndata: <json>` frames.
fn parse_sse_events(body: &str) -> Vec<(String, Value)> {
    let mut events = Vec::new();
    let mut current_event = "message".to_owned();
    for line in body.lines() {
        if let Some(name) = line.strip_prefix("event:") {
            current_event = name.trim().to_owned();
        } else if let Some(data) = line.strip_prefix("data:") {
            let trimmed = data.trim();
            if let Ok(json) = serde_json::from_str::<Value>(trimmed) {
                events.push((current_event.clone(), json));
            }
            current_event = "message".to_owned();
        }
    }
    events
}

// ============================================================================
// 1. Agent Options, prepare_step Pruning, Sub-Agents & Token Budget
// ============================================================================

#[laravel::test]
async fn editorial_agent_options_pruning_subagents_and_token_budget() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[("STOKE_AI_DAILY_TOKEN_BUDGET", "500")]);

    app.scope(async || {
        let admin = create_admin_user("Elena Vance", "elena@fieldnotes.dev").await?;
        let state = laravel::resolve::<AppState>().await?;
        let session = EditorSession {
            user_id: admin.id,
            is_super_admin: true,
            roles: Vec::new(),
            active_site: "en".to_owned(),
            draft_only_policy: false,
        };
        let agent = StokeEditorialAgent::for_editor(Arc::new((*state).clone()), session.clone());

        // Verify required AgentOptions invariants.
        let opts = agent.options();
        assert!(opts.cache_instructions);
        assert!(opts.cache_tool_definitions);
        assert_eq!(opts.tool_call_concurrency, Some(EDITORIAL_TOOL_CALL_CONCURRENCY));
        assert_eq!(opts.tool_call_concurrency, Some(4));
        assert_eq!(opts.max_conversation_messages, Some(EDITORIAL_MAX_CONVERSATION_MESSAGES));
        assert_eq!(opts.max_conversation_messages, Some(50));

        // Verify all 11 bridge tools + 2 sub-agents are registered.
        let tool_names: Vec<String> = agent
            .tools()
            .definitions()
            .into_iter()
            .map(|d| d.name().to_owned())
            .collect();
        for expected in [
            "list_collections",
            "get_blueprint",
            "query_entries",
            "get_entry",
            "search_content",
            "validate_project",
            "check_broken_links",
            "list_assets",
            "upsert_entry_draft",
            "delete_entry",
            "update_asset_meta",
            "seo_assistant",
            "translator",
        ] {
            assert!(
                tool_names.iter().any(|n| n == expected),
                "missing expected tool `{expected}` in {tool_names:?}"
            );
        }

        // Verify `stop_when` includes Stop::after_steps + Stop::on_token_budget.
        assert_eq!(agent.stop_when().len(), 2);

        // Verify `prepare_step` leaves <= 16 messages untouched and prunes old reasoning + tool calls
        // once history exceeds 16 messages.
        let mut long_history: Vec<Message> = Vec::new();
        for i in 0..(EDITORIAL_PRUNE_MESSAGE_THRESHOLD + 4) {
            if i % 3 == 0 {
                long_history.push(Message::user(format!("Turn {i}")));
            } else if i % 3 == 1 {
                let call_id = format!("call_{i}");
                long_history.push(Message::assistant_step(
                    format!("Checking {i}"),
                    format!("Hidden chain-of-thought {i}"),
                    vec![ToolCall {
                        id: call_id,
                        name: "list_collections".to_owned(),
                        arguments: json!({}),
                        result_id: None,
                    }],
                    Vec::new(),
                    None,
                ));
            } else {
                let call_id = format!("call_{}", i - 1);
                long_history.push(Message::tool_results(vec![ToolResult {
                    id: call_id,
                    name: "list_collections".to_owned(),
                    arguments: json!({}),
                    output: ToolOutput::text("[]"),
                    result_id: None,
                    failed: false,
                    denied: false,
                }]));
            }
        }
        assert!(long_history.len() > EDITORIAL_PRUNE_MESSAGE_THRESHOLD);

        let initial_reasoning_count: usize = long_history
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|p| matches!(p, ContentPart::Reasoning { .. }))
            .count();
        let initial_tool_calls: usize = long_history
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|p| matches!(p, ContentPart::ToolCall(_)))
            .count();
        assert!(initial_reasoning_count > 1);
        assert!(initial_tool_calls > 2);

        let observed_step_messages: Arc<Mutex<Option<Vec<Message>>>> = Arc::new(Mutex::new(None));
        let capture = Arc::clone(&observed_step_messages);
        let prune_fake = StokeEditorialAgent::fake()
            .script([Reply::text("Pruned turn complete.")])
            .prevent_stray_prompts();

        let _prune_resp = StokeEditorialAgent::for_editor(Arc::new((*state).clone()), session.clone())
            .with_messages(long_history.clone())
            .on_step_start(move |step| {
                let capture = Arc::clone(&capture);
                let msgs = step.messages().to_vec();
                async move {
                    *capture.lock().unwrap() = Some(msgs);
                }
            })
            .await?;
        drop(prune_fake);

        let prepared_messages = observed_step_messages
            .lock()
            .unwrap()
            .clone()
            .expect("on_step_start observed prepared messages");
        let pruned_reasoning_count: usize = prepared_messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|p| matches!(p, ContentPart::Reasoning { .. }))
            .count();
        let pruned_tool_calls: usize = prepared_messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|p| matches!(p, ContentPart::ToolCall(_)))
            .count();
        assert!(
            pruned_reasoning_count < initial_reasoning_count,
            "expected prepare_step to prune old reasoning blocks"
        );
        assert!(
            pruned_tool_calls < initial_tool_calls,
            "expected prepare_step to prune old tool calls"
        );

        // Verify sub-agent delegation (`seo_assistant` + `translator`).
        let editorial_fake = StokeEditorialAgent::fake()
            .script([
                Reply::calls(vec![
                    (
                        "seo_assistant".to_owned(),
                        json!({ "prompt": "Generate SEO for Published Flat-File Guide" }),
                    ),
                    (
                        "translator".to_owned(),
                        json!({ "prompt": "Translate title to French" }),
                    ),
                ]),
                Reply::text("Delegated SEO and translation completed."),
            ])
            .prevent_stray_prompts();
        let seo_fake = SeoAssistantAgent::fake()
            .reply(GeneratedSeoMeta {
                seo_title: "Flat-File Guide — Fieldnotes".to_owned(),
                seo_description:
                    "Deterministic flat-file architecture guide for editors and engineers."
                        .to_owned(),
                excerpt: "Architecture notes for flat-file content.".to_owned(),
                suggested_keywords: vec!["flat-file".to_owned(), "cms".to_owned()],
            })
            .prevent_stray_prompts();
        let translator_fake = TranslatorAgent::fake()
            .reply(TranslatedEntryPatch {
                title: Some("Guide Fichiers Plats".to_owned()),
                slug: Some("guide-fichiers-plats".to_owned()),
                fields: BTreeMap::from([(
                    "title".to_owned(),
                    json!("Guide Fichiers Plats"),
                )]),
                body_markdown: Some("Contenu traduit.".to_owned()),
                translator_notes: None,
            })
            .prevent_stray_prompts();

        let sub_resp = StokeEditorialAgent::for_editor(Arc::new((*state).clone()), session.clone())
            .prompt("Run SEO and translation helpers.")
            .await?;
        assert_eq!(sub_resp.output, "Delegated SEO and translation completed.");
        editorial_fake.assert_tool_called("seo_assistant");
        editorial_fake.assert_tool_called("translator");
        seo_fake.assert_prompted_times(1);
        translator_fake.assert_prompted_times(1);
        drop(editorial_fake);
        drop(seo_fake);
        drop(translator_fake);

        // Verify `StokeTokenBudgetMiddleware` halts execution once daily budget (500) is spent.
        record_daily_token_usage(500).await?;
        let budget_fake = StokeEditorialAgent::fake()
            .script([Reply::text("Should not run")])
            .prevent_stray_prompts();
        let halted = StokeEditorialAgent::for_editor(Arc::new((*state).clone()), session)
            .prompt("Check budget")
            .await?;
        assert_eq!(halted.stopped_by, StoppedBy::Middleware);
        drop(budget_fake);

        Ok(())
    })
    .await
}

// ============================================================================
// 2. Strict RBAC Isolation Across All CMS Tools + Hybrid Search + Progress
// ============================================================================

#[laravel::test]
async fn cms_tool_bridge_enforces_exact_cp_role_rbac_and_emits_progress() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(
        dir.path(),
        &[
            ("STOKE_AI_EMBEDDINGS_ENABLED", "true"),
            ("STOKE_AI_EMBEDDINGS_DIMENSIONS", "4"),
        ],
    );

    app.scope(async || {
        // User has read-only access strictly to `articles` (NO `pages`, NO writes, NO assets).
        let articles_reader = create_user_with_permissions(
            "Maya Reader",
            "maya@fieldnotes.dev",
            "articles_reader",
            json!(["entries.view:articles"]),
        )
        .await?;

        // Reindex semantic embeddings for both `articles` and restricted `pages` to prove
        // hybrid search strictly strips restricted `pages` hits!
        let _emb_fake = ai::fake_embeddings().reply_with(|req| {
            req.inputs
                .iter()
                .map(|_| ai::Embedding::new(vec![1.0_f32, 0.0, 0.0, 0.0]))
                .collect()
        });
        let state = laravel::resolve::<AppState>().await?;
        let graph = state.content_store.load();
        let _ = state.semantic_search().rebuild_all(&graph).await;

        let fake = StokeEditorialAgent::fake()
            .script([
                // Concurrent read calls across authorized + restricted targets.
                Reply::calls(vec![
                    ("list_collections".to_owned(), json!({})),
                    (
                        "get_blueprint".to_owned(),
                        json!({ "key": "collections/articles/article" }),
                    ),
                    (
                        "get_blueprint".to_owned(),
                        json!({ "key": "collections/pages/page" }),
                    ),
                    ("query_entries".to_owned(), json!({ "collection": "pages" })),
                    ("query_entries".to_owned(), json!({})),
                    ("get_entry".to_owned(), json!({ "id": PAGE_PUB_ID })),
                    ("get_entry".to_owned(), json!({ "id": ARTICLE_PUB_ID })),
                    (
                        "search_content".to_owned(),
                        json!({ "query": "Confidential Internal Roadmap", "mode": "hybrid" }),
                    ),
                    ("list_assets".to_owned(), json!({})),
                    (
                        "upsert_entry_draft".to_owned(),
                        json!({
                            "collection": "pages",
                            "slug": "hacked-page",
                            "data": { "title": "Unauthorized" }
                        }),
                    ),
                    (
                        "upsert_entry_draft".to_owned(),
                        json!({
                            "collection": "articles",
                            "slug": "origin-leak-attempt",
                            "origin_id": PAGE_PUB_ID,
                            "data": { "title": "Cross-collection origin injection" }
                        }),
                    ),
                    (
                        "update_asset_meta".to_owned(),
                        json!({ "path": "heroes/blank-alt.png", "alt": "Sneaky alt" }),
                    ),
                ]),
                Reply::text("RBAC audit completed."),
            ])
            .prevent_stray_prompts();

        let chat_resp = app
            .post("/cp/api/ai/chat")
            .acting_as(&articles_reader)
            .json(json!({ "message": "Audit workspace access" }))
            .await;
        chat_resp.assert_ok();
        let events = parse_sse_events(&chat_resp.text());

        let tool_results: Vec<&Value> = events
            .iter()
            .filter(|(name, payload)| {
                name == "tool_result" && payload["preliminary"] == json!(false)
            })
            .map(|(_, payload)| &payload["result"])
            .collect();

        // 1. `list_collections` returns ONLY `articles` (never `pages`).
        let list_cols = tool_results
            .iter()
            .find(|r| r["name"] == "list_collections")
            .expect("list_collections result");
        assert_eq!(list_cols["failed"], json!(false));
        let col_handles: Vec<&str> = list_cols["output"]["value"]["collections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["handle"].as_str().unwrap())
            .collect();
        assert_eq!(col_handles, vec!["articles"]);

        // 2. `get_blueprint` succeeds for articles, fails 403 for pages.
        let bp_ok = tool_results
            .iter()
            .find(|r| {
                r["name"] == "get_blueprint"
                    && r["arguments"]["key"] == "collections/articles/article"
            })
            .expect("articles blueprint");
        assert_eq!(bp_ok["failed"], json!(false));

        let bp_denied = tool_results
            .iter()
            .find(|r| {
                r["name"] == "get_blueprint" && r["arguments"]["key"] == "collections/pages/page"
            })
            .expect("pages blueprint denied");
        assert_eq!(bp_denied["failed"], json!(true));
        assert!(
            bp_denied["output"]["value"]
                .as_str()
                .unwrap()
                .contains("Permission denied")
        );

        // 3. `query_entries` denied on `pages`, and unscoped query excludes `pages`.
        let q_pages = tool_results
            .iter()
            .find(|r| r["name"] == "query_entries" && r["arguments"]["collection"] == "pages")
            .expect("query pages denied");
        assert_eq!(q_pages["failed"], json!(true));

        let q_all = tool_results
            .iter()
            .find(|r| r["name"] == "query_entries" && r["arguments"].get("collection").is_none())
            .expect("unscoped query");
        assert_eq!(q_all["failed"], json!(false));
        let queried_entries = q_all["output"]["value"]["entries"].as_array().unwrap();
        assert!(!queried_entries.is_empty());
        assert!(
            queried_entries
                .iter()
                .all(|e| e["collection"] == "articles"),
            "unscoped query leaked non-articles entry: {queried_entries:?}"
        );

        // 4. `get_entry` denied on PAGE_PUB_ID (no secret OR restricted collection name leak!), allowed on ARTICLE_PUB_ID.
        let get_page = tool_results
            .iter()
            .find(|r| r["name"] == "get_entry" && r["arguments"]["id"] == PAGE_PUB_ID)
            .expect("get_entry page denied");
        assert_eq!(get_page["failed"], json!(true));
        assert!(!get_page.to_string().contains("Top-secret Q4"));
        assert!(
            !get_page["output"]["value"]
                .as_str()
                .unwrap()
                .contains("pages"),
            "get_entry error must not leak restricted collection name: {get_page}"
        );

        let get_art = tool_results
            .iter()
            .find(|r| r["name"] == "get_entry" && r["arguments"]["id"] == ARTICLE_PUB_ID)
            .expect("get_entry article ok");
        assert_eq!(get_art["failed"], json!(false));
        assert_eq!(get_art["output"]["value"]["slug"], "published-guide");

        // 5. `search_content` (hybrid) NEVER leaks restricted `pages` hits.
        let search_res = tool_results
            .iter()
            .find(|r| r["name"] == "search_content")
            .expect("search_content");
        assert_eq!(search_res["failed"], json!(false));
        assert!(!search_res.to_string().contains(PAGE_PUB_ID));
        assert!(!search_res.to_string().contains("Top-secret"));

        // 6. `list_assets`, `upsert_entry_draft`, `update_asset_meta` all fail 403 immediately
        //    (without pausing for approval or touching disk).
        for tool_name in ["list_assets", "upsert_entry_draft", "update_asset_meta"] {
            let res = tool_results
                .iter()
                .find(|r| r["name"] == tool_name)
                .unwrap_or_else(|| panic!("missing result for {tool_name}"));
            assert_eq!(res["failed"], json!(true), "{tool_name} must fail RBAC");
            assert!(
                res["output"]["value"]
                    .as_str()
                    .unwrap()
                    .contains("Permission denied")
            );
        }
        assert!(
            state
                .content_store
                .load()
                .entries_by_id
                .values()
                .all(|e| e.slug != "hacked-page" && e.slug != "origin-leak-attempt")
        );

        fake.assert_prompted_times(1);
        drop(fake);

        // 7. Verify `validate_project` & `check_broken_links` emit `ToolContext::progress`
        //    preliminary updates over SSE!
        let admin = create_admin_user("Admin Progress", "admin-prog@fieldnotes.dev").await?;
        let progress_fake = StokeEditorialAgent::fake()
            .script([
                Reply::calls(vec![
                    ("validate_project".to_owned(), json!({ "scope": "all" })),
                    (
                        "check_broken_links".to_owned(),
                        json!({ "include_drafts": false, "check_images": true }),
                    ),
                ]),
                Reply::text("Validation and link check done."),
            ])
            .prevent_stray_prompts();

        let prog_resp = app
            .post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "message": "Validate the project and check links" }))
            .await;
        prog_resp.assert_ok();
        let prog_events = parse_sse_events(&prog_resp.text());
        let prelim_tools: Vec<&str> = prog_events
            .iter()
            .filter(|(name, payload)| {
                name == "tool_result" && payload["preliminary"] == json!(true)
            })
            .filter_map(|(_, payload)| payload["result"]["name"].as_str())
            .collect();
        assert!(
            prelim_tools.contains(&"validate_project"),
            "expected preliminary progress event from validate_project, got {prelim_tools:?}"
        );
        assert!(
            prelim_tools.contains(&"check_broken_links"),
            "expected preliminary progress event from check_broken_links, got {prelim_tools:?}"
        );

        progress_fake.assert_tool_called("validate_project");
        progress_fake.assert_tool_called("check_broken_links");
        drop(progress_fake);

        // 8. User with `entries.create:articles` (NO `pages` access) CANNOT pass a restricted
        //    `pages` entry ID as `origin_id` to inherit its fields.
        let articles_writer = create_user_with_permissions(
            "Articles Writer",
            "writer@fieldnotes.dev",
            "articles_writer",
            json!(["entries.view:articles", "entries.create:articles", "entries.edit:articles"]),
        )
        .await?;
        let origin_fake = StokeEditorialAgent::fake()
            .script([
                Reply::call(
                    "upsert_entry_draft",
                    json!({
                        "collection": "articles",
                        "slug": "sneaky-origin-inheritance",
                        "origin_id": PAGE_PUB_ID,
                        "data": { "title": "Sneaky Draft" }
                    }),
                ),
                Reply::text("Cross-collection origin blocked."),
            ])
            .prevent_stray_prompts();
        let origin_resp = app
            .post("/cp/api/ai/chat")
            .acting_as(&articles_writer)
            .json(json!({ "message": "Create draft referencing restricted page origin" }))
            .await;
        origin_resp.assert_ok();
        let origin_events = parse_sse_events(&origin_resp.text());
        let origin_tool = origin_events
            .iter()
            .find(|(n, p)| n == "tool_result" && p["result"]["name"] == "upsert_entry_draft")
            .expect("origin injection tool result");
        assert_eq!(origin_tool.1["result"]["failed"], json!(true));
        let origin_err = origin_tool.1["result"]["output"]["value"].as_str().unwrap();
        assert!(origin_err.contains("Permission denied"));
        assert!(!origin_err.contains("pages"));
        assert!(
            state
                .content_store
                .load()
                .entries_by_id
                .values()
                .all(|e| e.slug != "sneaky-origin-inheritance")
        );
        origin_fake.assert_prompted_times(1);

        Ok(())
    })
    .await
}

// ============================================================================
// 3. Cross-User Conversation 404 Isolation & Disabled AI 503
// ============================================================================

#[laravel::test]
async fn conversations_enforce_owner_only_404_and_disabled_ai_returns_503() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let alice = create_admin_user("Alice Owner", "alice@fieldnotes.dev").await?;
        let bob = create_admin_user("Bob Other", "bob@fieldnotes.dev").await?;

        // Guest gets 401.
        app.get("/cp/api/ai/conversations")
            .header("accept", "application/json")
            .await
            .assert_status(401);

        let fake = StokeEditorialAgent::fake()
            .script([Reply::text("Hello Alice, ready to edit!")])
            .prevent_stray_prompts();

        let chat = app
            .post("/cp/api/ai/chat")
            .acting_as(&alice)
            .json(json!({ "message": "Hello studio" }))
            .await;
        chat.assert_ok();

        // Alice lists her conversations.
        let list_alice = app
            .get("/cp/api/ai/conversations")
            .acting_as(&alice)
            .await;
        list_alice.assert_ok();
        let convs = list_alice.json()["conversations"].as_array().unwrap().clone();
        assert_eq!(convs.len(), 1);
        let conv_id = convs[0]["id"].as_str().unwrap().to_owned();
        assert_eq!(convs[0]["awaitingApproval"], json!(false));

        // Alice can fetch her own conversation.
        let show_alice = app
            .get(format!("/cp/api/ai/conversations/{conv_id}"))
            .acting_as(&alice)
            .await;
        show_alice.assert_ok();
        assert_eq!(show_alice.json()["conversation"]["id"], conv_id);
        assert!(show_alice.json()["messages"].as_array().unwrap().len() >= 2);

        // Bob (even as a super-admin!) MUST receive 404 on every cross-user conversation endpoint.
        let list_bob = app.get("/cp/api/ai/conversations").acting_as(&bob).await;
        list_bob.assert_ok();
        assert!(list_bob.json()["conversations"].as_array().unwrap().is_empty());

        app.get(format!("/cp/api/ai/conversations/{conv_id}"))
            .acting_as(&bob)
            .await
            .assert_status(404);

        app.delete(format!("/cp/api/ai/conversations/{conv_id}"))
            .acting_as(&bob)
            .await
            .assert_status(404);

        app.post("/cp/api/ai/chat")
            .acting_as(&bob)
            .json(json!({
                "conversationId": conv_id,
                "message": "Hijack attempt"
            }))
            .await
            .assert_status(404);

        app.post(format!("/cp/api/ai/conversations/{conv_id}/approvals"))
            .acting_as(&bob)
            .json(json!({ "fallback": { "action": "approve" } }))
            .await
            .assert_status(404);

        // Alice deletes her conversation cleanly; subsequent GET returns 404.
        let del = app
            .delete(format!("/cp/api/ai/conversations/{conv_id}"))
            .acting_as(&alice)
            .await;
        del.assert_ok();
        assert_eq!(del.json()["deleted"], json!(true));

        app.get(format!("/cp/api/ai/conversations/{conv_id}"))
            .acting_as(&alice)
            .await
            .assert_status(404);

        fake.assert_prompted_times(1);
        Ok::<(), laravel::Error>(())
    })
    .await?;

    // Disabled AI returns 503 ai_not_configured on chat & tasks.
    let disabled_app = studio_app(dir.path(), &[("STOKE_AI_ENABLED", "false")]);
    disabled_app
        .scope(async || {
            let admin = create_admin_user("Off Admin", "off@fieldnotes.dev").await?;
            let resp = disabled_app
                .post("/cp/api/ai/chat")
                .acting_as(&admin)
                .json(json!({ "message": "Hello" }))
                .await;
            resp.assert_status(503);
            assert_eq!(resp.json()["error"], "ai_not_configured");

            let task_resp = disabled_app
                .post("/cp/api/ai/tasks")
                .acting_as(&admin)
                .json(json!({ "prompt": "Audit site" }))
                .await;
            task_resp.assert_status(503);
            assert_eq!(task_resp.json()["error"], "ai_not_configured");
            Ok(())
        })
        .await
}

// ============================================================================
// 4. Multi-Protocol Streaming Headers & Formats (default | vercel | ag_ui)
// ============================================================================

#[laravel::test]
async fn chat_supports_default_vercel_and_ag_ui_streaming_protocols() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let admin = create_admin_user("Stream Admin", "stream@fieldnotes.dev").await?;

        let fake = StokeEditorialAgent::fake()
            .script([Reply::text("Default SSE reply.")])
            .script([Reply::text("Vercel UI reply.")])
            .script([Reply::text("AG-UI protocol reply.")])
            .prevent_stray_prompts();

        // 1. Default Laravel SSE
        let def_resp = app
            .post("/cp/api/ai/chat?protocol=default")
            .acting_as(&admin)
            .json(json!({ "message": "Test default SSE" }))
            .await;
        def_resp.assert_ok();
        let def_ct = def_resp.header("content-type").unwrap_or("");
        assert!(def_ct.contains("text/event-stream"), "got content-type: {def_ct}");
        let def_cc = def_resp.header("cache-control").unwrap_or("");
        assert!(def_cc.contains("private") && def_cc.contains("no-store"));
        assert!(def_resp.header("x-vercel-ai-ui-message-stream").is_none());
        let def_body = def_resp.text();
        assert!(def_body.contains("event: stream_start"));
        assert!(def_body.contains("Default SSE reply."));
        assert!(def_body.contains("event: stream_end"));

        // 2. Vercel AI SDK UI Message Stream v1
        let vercel_resp = app
            .post("/cp/api/ai/chat?protocol=vercel")
            .acting_as(&admin)
            .json(json!({ "message": "Test Vercel stream" }))
            .await;
        vercel_resp.assert_ok();
        assert_eq!(
            vercel_resp.header("x-vercel-ai-ui-message-stream"),
            Some("v1")
        );
        let vercel_body = vercel_resp.text();
        assert!(vercel_body.contains("\"type\":\"text-delta\""));
        assert!(vercel_body.contains("Vercel UI reply."));
        assert!(vercel_body.contains("data: [DONE]"));

        // 3. AG-UI Protocol
        let ag_resp = app
            .post("/cp/api/ai/chat?protocol=ag_ui")
            .acting_as(&admin)
            .json(json!({ "message": "Test AG-UI stream" }))
            .await;
        ag_resp.assert_ok();
        assert!(ag_resp.header("content-type").unwrap_or("").contains("text/event-stream"));
        let ag_body = ag_resp.text();
        assert!(ag_body.contains("\"type\":\"RUN_STARTED\""));
        assert!(ag_body.contains("\"type\":\"TEXT_MESSAGE_CONTENT\""));
        assert!(ag_body.contains("AG-UI protocol reply."));
        assert!(ag_body.contains("\"type\":\"RUN_FINISHED\""));

        // 4. Unsupported protocol rejected cleanly with 422
        let bad = app
            .post("/cp/api/ai/chat?protocol=unsupported")
            .acting_as(&admin)
            .json(json!({ "message": "Bad protocol" }))
            .await;
        bad.assert_status(422);
        assert_eq!(bad.json()["error"], "invalid_protocol");

        fake.assert_prompted_times(3);
        Ok(())
    })
    .await
}

// ============================================================================
// 5. Approval Pause / Reject / Edit / Approve + 409 Mismatch + Asset Meta +
//    Blueprint 422 Self-Repair
// ============================================================================

#[laravel::test]
async fn approvals_cover_pause_mismatch_409_reject_edit_approve_and_asset_meta() -> laravel::Result<()>
{
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let admin = create_admin_user("Approval Admin", "approve@fieldnotes.dev").await?;
        let state = laravel::resolve::<AppState>().await?;

        // --- Part A: `delete_entry` always pauses with live backlink count (2: referring entry + nav) ---
        let fake = StokeEditorialAgent::fake()
            // Turn 1: agent calls delete_entry(ARTICLE_DRAFT_ID, force: false) -> pauses!
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_DRAFT_ID, "force": false }),
            )])
            // Turn 2 (after Reject with reason): agent replies acknowledging rejection.
            .script([Reply::text("Understood, I kept Winter Draft Notes intact.")])
            // Turn 3: agent proposes delete_entry again -> pauses!
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_DRAFT_ID, "force": false }),
            )])
            // Turn 4 (after Edit force: true): delete succeeds!
            .script([Reply::text("Deleted Winter Draft Notes with force=true.")])
            .prevent_stray_prompts();

        let turn1 = app
            .post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "message": "Delete the winter draft" }))
            .await;
        turn1.assert_ok();
        let turn1_events = parse_sse_events(&turn1.text());
        let approval_evt = turn1_events
            .iter()
            .find(|(name, _)| name == "tool_approval_request")
            .expect("expected tool_approval_request SSE event");
        let pending_list = approval_evt.1["pending_approvals"].as_array().unwrap();
        assert_eq!(pending_list.len(), 1);
        let call_id_1 = pending_list[0]["id"].as_str().unwrap().to_owned();
        let reason_1 = pending_list[0]["reason"].as_str().unwrap();
        assert!(
            reason_1.contains("Live backlinks: 2"),
            "expected live backlink count 2 in approval reason, got: {reason_1}"
        );

        // Fetch conversation via GET and verify `awaitingApproval: true` + live backlink reason.
        let conv_id = app
            .get("/cp/api/ai/conversations")
            .acting_as(&admin)
            .await
            .json()["conversations"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let show_paused = app
            .get(format!("/cp/api/ai/conversations/{conv_id}"))
            .acting_as(&admin)
            .await;
        show_paused.assert_ok();
        assert_eq!(show_paused.json()["conversation"]["awaitingApproval"], json!(true));
        assert_eq!(show_paused.json()["pendingApprovals"][0]["id"], call_id_1);
        assert!(
            show_paused.json()["pendingApprovals"][0]["reason"]
                .as_str()
                .unwrap()
                .contains("Live backlinks: 2")
        );

        // Sending a new chat message while approvals are pending returns 409.
        app.post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "conversationId": conv_id, "message": "Skip approval" }))
            .await
            .assert_status(409);

        // Mismatched/unknown call ID returns 409 Conflict (`approval_mismatch`).
        let mismatch = app
            .post(format!("/cp/api/ai/conversations/{conv_id}/approvals"))
            .acting_as(&admin)
            .json(Decisions::approve("call_nonexistent_id"))
            .await;
        mismatch.assert_status(409);
        assert_eq!(mismatch.json()["error"], "approval_mismatch");

        // Empty decisions returns 409 Conflict.
        app.post(format!("/cp/api/ai/conversations/{conv_id}/approvals"))
            .acting_as(&admin)
            .json(json!({}))
            .await
            .assert_status(409);

        // Entry is STILL intact on disk before resolution.
        assert!(state.content_store.load().entry(ARTICLE_DRAFT_ID).is_some());

        // Reject with reason -> entry NOT deleted, model adapts cleanly!
        let reject_resp = app
            .post(format!("/cp/api/ai/conversations/{conv_id}/approvals"))
            .acting_as(&admin)
            .json(Decisions::reject(&call_id_1, "Keep this draft for now"))
            .await;
        reject_resp.assert_ok();
        assert!(reject_resp.text().contains("kept Winter Draft Notes intact"));
        assert!(state.content_store.load().entry(ARTICLE_DRAFT_ID).is_some());

        // Re-submitting approvals when none are pending returns 409 ApprovalMismatch!
        let stale_retry = app
            .post(format!("/cp/api/ai/conversations/{conv_id}/approvals"))
            .acting_as(&admin)
            .json(Decisions::approve(&call_id_1))
            .await;
        stale_retry.assert_status(409);
        assert_eq!(stale_retry.json()["error"], "approval_mismatch");

        // Turn 3: ask to delete again -> pause -> Edit args (`force: true`) -> deletes cleanly!
        let turn3 = app
            .post("/cp/api/ai/chat?protocol=ag_ui")
            .acting_as(&admin)
            .json(json!({
                "conversationId": conv_id,
                "message": "Actually go ahead and delete it"
            }))
            .await;
        turn3.assert_ok();
        let turn3_body = turn3.text();
        assert!(
            turn3_body.contains("\"type\":\"interrupt\""),
            "expected AG-UI interrupt frame on approval pause: {turn3_body}"
        );

        let show_paused_2 = app
            .get(format!("/cp/api/ai/conversations/{conv_id}"))
            .acting_as(&admin)
            .await;
        let call_id_2 = show_paused_2.json()["pendingApprovals"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let edit_resp = app
            .post(format!("/cp/api/ai/conversations/{conv_id}/approvals"))
            .acting_as(&admin)
            .json(Decisions::edit(
                &call_id_2,
                json!({ "id": ARTICLE_DRAFT_ID, "force": true }),
            ))
            .await;
        edit_resp.assert_ok();
        assert!(edit_resp.text().contains("Deleted Winter Draft Notes with force=true."));
        assert!(
            state.content_store.load().entry(ARTICLE_DRAFT_ID).is_none(),
            "expected entry to be deleted after Edit(force=true) approval"
        );
        drop(fake);

        // --- Part B: `update_asset_meta` fills blank alt without approval, pauses when overwriting non-empty alt ---
        let asset_fake = StokeEditorialAgent::fake()
            // 1. Blank alt -> executes directly without pausing!
            .script([
                Reply::call(
                    "update_asset_meta",
                    json!({ "path": "heroes/blank-alt.png", "alt": "Minimal dark swatch" }),
                ),
                Reply::text("Filled blank alt directly."),
            ])
            // 2. Non-empty alt -> pauses for approval!
            .script([Reply::call(
                "update_asset_meta",
                json!({ "path": "heroes/with-alt.png", "alt": "Updated hero alt text" }),
            )])
            // 3. After approve -> completes!
            .script([Reply::text("Overwrote hero alt after approval.")])
            .prevent_stray_prompts();

        let blank_resp = app
            .post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "message": "Fill missing alt text" }))
            .await;
        blank_resp.assert_ok();
        assert!(blank_resp.text().contains("Filled blank alt directly."));
        let blank_meta = state
            .media_service
            .get_meta("heroes/blank-alt.png")
            .await?
            .expect("sidecar present");
        assert_eq!(blank_meta.alt_text(), Some("Minimal dark swatch"));

        let overwrite_resp = app
            .post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "message": "Update existing hero alt" }))
            .await;
        overwrite_resp.assert_ok();
        let ow_events = parse_sse_events(&overwrite_resp.text());
        let ow_approval = ow_events
            .iter()
            .find(|(n, _)| n == "tool_approval_request")
            .expect("expected approval pause when overwriting non-empty alt");
        let ow_call_id = ow_approval.1["pending_approvals"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            ow_approval.1["pending_approvals"][0]["reason"]
                .as_str()
                .unwrap()
                .contains("Overwriting existing non-empty alt")
        );

        let convs_after = app
            .get("/cp/api/ai/conversations")
            .acting_as(&admin)
            .await
            .json();
        let ow_conv_id = convs_after["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["awaitingApproval"] == json!(true))
            .expect("awaiting conversation")["id"]
            .as_str()
            .unwrap()
            .to_owned();

        // Still old alt prior to approval.
        assert_eq!(
            state
                .media_service
                .get_meta("heroes/with-alt.png")
                .await?
                .unwrap()
                .alt_text(),
            Some("Existing hero description")
        );

        let approve_ow = app
            .post(format!("/cp/api/ai/conversations/{ow_conv_id}/approvals"))
            .acting_as(&admin)
            .json(Decisions::approve(&ow_call_id))
            .await;
        approve_ow.assert_ok();
        assert!(approve_ow.text().contains("Overwrote hero alt after approval."));
        assert_eq!(
            state
                .media_service
                .get_meta("heroes/with-alt.png")
                .await?
                .unwrap()
                .alt_text(),
            Some("Updated hero alt text")
        );
        drop(asset_fake);

        // --- Part C: Blueprint 422 self-repair + V2.3 published/ancestor approval gate ---
        let bp_fake = StokeEditorialAgent::fake()
            .script([
                // Step 0: invalid (missing required `title`) -> tool returns 422 JSON diagnostics!
                Reply::call(
                    "upsert_entry_draft",
                    json!({
                        "collection": "articles",
                        "slug": "self-repaired-draft",
                        "status": "draft",
                        "data": { "summary": "Missing title initially" }
                    }),
                ),
                // Step 1: repaired with required `title` -> succeeds without pausing (draft_only_policy=false)!
                Reply::call(
                    "upsert_entry_draft",
                    json!({
                        "collection": "articles",
                        "slug": "self-repaired-draft",
                        "status": "draft",
                        "data": {
                            "title": "Self-Repaired Draft Entry",
                            "summary": "Now valid against Blueprint."
                        }
                    }),
                ),
                Reply::text("Created self-repaired draft."),
            ])
            // Updating draft origin whose French translation is Published MUST pause (V2.3)!
            .script([Reply::call(
                "upsert_entry_draft",
                json!({
                    "collection": "articles",
                    "id": ARTICLE_ORIGIN_DRAFT_ID,
                    "slug": "origin-draft",
                    "status": "draft",
                    "data": { "title": "Mutated Origin" }
                }),
            )])
            .prevent_stray_prompts();

        let repair_resp = app
            .post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "message": "Create a draft article" }))
            .await;
        repair_resp.assert_ok();
        let repair_events = parse_sse_events(&repair_resp.text());
        let first_upsert = repair_events
            .iter()
            .find(|(n, p)| {
                n == "tool_result"
                    && p["preliminary"] == json!(false)
                    && p["result"]["name"] == "upsert_entry_draft"
            })
            .expect("first upsert result");
        assert_eq!(first_upsert.1["result"]["failed"], json!(true));
        assert!(
            first_upsert.1["result"]["output"]["value"]
                .as_str()
                .unwrap()
                .contains("blueprint_validation_failed")
        );
        assert!(
            state
                .content_store
                .load()
                .entries_by_id
                .values()
                .any(|e| e.slug == "self-repaired-draft" && e.status == EntryStatus::Draft)
        );

        let v23_resp = app
            .post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "message": "Edit the English origin draft" }))
            .await;
        v23_resp.assert_ok();
        let v23_events = parse_sse_events(&v23_resp.text());
        let v23_approval = v23_events
            .iter()
            .find(|(n, _)| n == "tool_approval_request")
            .expect("V2.3 published-translation ancestor edit must require approval");
        assert!(
            v23_approval.1["pending_approvals"][0]["reason"]
                .as_str()
                .unwrap()
                .contains("translation that inherits from it")
        );
        drop(bp_fake);

        Ok(())
    })
    .await
}

// ============================================================================
// 6. `draft_only_policy` Enforcement (Pause + Downgrade to InReview + V2.3 Guard)
// ============================================================================

#[laravel::test]
async fn draft_only_policy_requires_approval_downgrades_publish_and_protects_live_entries()
-> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[("STOKE_AI_DRAFT_ONLY_POLICY", "true")]);

    app.scope(async || {
        let admin = create_admin_user("Policy Admin", "policy@fieldnotes.dev").await?;
        let state = laravel::resolve::<AppState>().await?;

        let fake = StokeEditorialAgent::fake()
            // 1. Attempt to publish a new entry -> pauses under draft_only_policy!
            .script([Reply::call(
                "upsert_entry_draft",
                json!({
                    "collection": "articles",
                    "slug": "policy-guarded-post",
                    "status": "published",
                    "data": { "title": "Policy Guarded Post", "summary": "Must stay in_review." }
                }),
            )])
            // 2. After approval -> executes, downgrades to in_review + records EditorialReview!
            .script([Reply::text("Saved as in_review under draft_only_policy.")])
            // 3. Attempt to mutate existing scheduled entry -> pauses, and even if approved,
            //    V2.3 + draft_only_policy blocks live mutation!
            .script([Reply::call(
                "upsert_entry_draft",
                json!({
                    "collection": "articles",
                    "id": ARTICLE_SCHED_ID,
                    "slug": "scheduled-launch",
                    "status": "draft",
                    "data": { "title": "Tampered Scheduled Entry" }
                }),
            )])
            .script([Reply::text("Cannot mutate scheduled entry under draft_only_policy.")])
            .prevent_stray_prompts();

        let chat1 = app
            .post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "message": "Publish a new article immediately" }))
            .await;
        chat1.assert_ok();
        let events1 = parse_sse_events(&chat1.text());
        let pause1 = events1
            .iter()
            .find(|(n, _)| n == "tool_approval_request")
            .expect("draft_only_policy must pause before writing");
        let call_id_1 = pause1.1["pending_approvals"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        // Nothing written on disk before approval!
        assert!(
            state
                .content_store
                .load()
                .entries_by_id
                .values()
                .all(|e| e.slug != "policy-guarded-post")
        );

        let conv_id_1 = app
            .get("/cp/api/ai/conversations")
            .acting_as(&admin)
            .await
            .json()["conversations"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let resume1 = app
            .post(format!("/cp/api/ai/conversations/{conv_id_1}/approvals"))
            .acting_as(&admin)
            .json(Decisions::approve(&call_id_1))
            .await;
        resume1.assert_ok();
        let resume1_events = parse_sse_events(&resume1.text());
        let tool_res = resume1_events
            .iter()
            .find(|(n, p)| n == "tool_result" && p["result"]["name"] == "upsert_entry_draft")
            .expect("upsert result");
        assert_eq!(tool_res.1["result"]["failed"], json!(false));
        assert_eq!(tool_res.1["result"]["output"]["value"]["status"], "in_review");
        assert_eq!(
            tool_res.1["result"]["output"]["value"]["policy_downgraded_to_draft"],
            json!(true)
        );
        let review_id = tool_res.1["result"]["output"]["value"]["editorial_review_id"]
            .as_i64()
            .expect("editorial_review_id recorded");

        // Verify flat file is strictly `InReview` (never live `Published`) and SQL review + revision exist.
        let saved_entry = state
            .content_store
            .load()
            .entries_by_id
            .values()
            .find(|e| e.slug == "policy-guarded-post")
            .cloned()
            .expect("saved entry");
        assert_eq!(saved_entry.status, EntryStatus::InReview);
        let review_row = EditorialReview::find_or_fail(review_id).await?;
        assert_eq!(review_row.entry_id, saved_entry.id);
        assert_eq!(review_row.status, "in_review");
        assert!(
            Revision::query()
                .filter(Revision::entry_id.eq(saved_entry.id.as_str()))
                .exists()
                .await?
        );

        // Part 2: scheduled entry cannot be mutated under draft_only_policy even after approval.
        let chat2 = app
            .post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "message": "Overwrite the scheduled launch announcement" }))
            .await;
        chat2.assert_ok();
        let events2 = parse_sse_events(&chat2.text());
        let pause2 = events2
            .iter()
            .find(|(n, _)| n == "tool_approval_request")
            .expect("scheduled entry mutation must pause");
        let call_id_2 = pause2.1["pending_approvals"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let convs_2 = app
            .get("/cp/api/ai/conversations")
            .acting_as(&admin)
            .await
            .json();
        let conv_id_2 = convs_2["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["awaitingApproval"] == json!(true))
            .expect("second awaiting conversation")["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let resume2 = app
            .post(format!("/cp/api/ai/conversations/{conv_id_2}/approvals"))
            .acting_as(&admin)
            .json(Decisions::approve(&call_id_2))
            .await;
        resume2.assert_ok();
        let resume2_events = parse_sse_events(&resume2.text());
        let denied_res = resume2_events
            .iter()
            .find(|(n, p)| n == "tool_result" && p["result"]["name"] == "upsert_entry_draft")
            .expect("denied scheduled upsert result");
        assert_eq!(denied_res.1["result"]["failed"], json!(true));
        assert!(
            denied_res.1["result"]["output"]["value"]
                .as_str()
                .unwrap()
                .contains("scheduled to be published")
        );

        // Scheduled entry on disk remains completely untouched!
        let sched = state
            .content_store
            .load()
            .entry(ARTICLE_SCHED_ID)
            .cloned()
            .expect("scheduled entry");
        assert_eq!(sched.status, EntryStatus::Scheduled);
        assert_eq!(
            sched.data.get("title"),
            Some(&FieldValue::String(
                "Scheduled Launch Announcement".to_owned()
            ))
        );

        fake.assert_prompted_times(4);
        Ok(())
    })
    .await
}

// ============================================================================
// 7. Durable `AiEditorialTaskWorkflow`, `cp.ai.task.{task_id}` Channel Auth &
//    Simulated Restart Resume (plus Revoked-Role Fail-Closed Check)
// ============================================================================

#[laravel::test]
async fn durable_ai_editorial_task_streams_authorizes_channel_and_resumes_across_restart()
-> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let owner = create_user_with_permissions(
            "Owner Editor",
            "owner@fieldnotes.dev",
            "full_articles_editor",
            json!([
                "entries.view:articles",
                "entries.edit:articles",
                "entries.create:articles",
                "entries.delete:articles",
                "entries.publish:articles"
            ]),
        )
        .await?;
        let other_editor = create_user_with_permissions(
            "Other Editor",
            "other@fieldnotes.dev",
            "other_reader",
            json!(["entries.view:articles"]),
        )
        .await?;
        let ai_admin = create_user_with_permissions(
            "AI Admin",
            "ai-admin@fieldnotes.dev",
            "ai_manager",
            json!(["ai.manage"]),
        )
        .await?;

        let broadcasts = broadcast::fake();

        // 1. Verify `POST /cp/api/ai/tasks` queues a durable workflow and authorizes
        //    `private-cp.ai.task.{task_id}` strictly for owner + AI/super admins.
        let start_http = app
            .post("/cp/api/ai/tasks")
            .acting_as(&owner)
            .json(json!({ "prompt": "Audit draft entries in articles" }))
            .await;
        start_http.assert_status(202);
        let http_task_id = start_http.json()["taskId"].as_str().unwrap().to_owned();
        let http_private_channel = start_http.json()["privateChannel"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(http_private_channel, format!("private-cp.ai.task.{http_task_id}"));

        // Channel auth: owner -> 200 OK; ai.manage admin -> 200 OK; other regular user -> 403!
        let auth_owner = app
            .post("/broadcasting/auth")
            .acting_as(&owner)
            .json(json!({
                "socket_id": "42109.88317",
                "channel_name": http_private_channel,
            }))
            .await;
        auth_owner.assert_ok();
        assert!(
            auth_owner.json()["auth"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{TEST_REVERB_APP_KEY}:"))
        );

        let auth_admin = app
            .post("/broadcasting/auth")
            .acting_as(&ai_admin)
            .json(json!({
                "socket_id": "42109.88318",
                "channel_name": http_private_channel,
            }))
            .await;
        auth_admin.assert_ok();

        app.post("/broadcasting/auth")
            .acting_as(&other_editor)
            .json(json!({
                "socket_id": "42109.88319",
                "channel_name": http_private_channel,
            }))
            .await
            .assert_status(403);

        // Unknown / malformed task channels fail closed with 403.
        app.post("/broadcasting/auth")
            .acting_as(&owner)
            .json(json!({
                "socket_id": "42109.88320",
                "channel_name": "private-cp.ai.task.nonexistent-task-id",
            }))
            .await
            .assert_status(403);

        // Other user cannot inspect or decide owner's task (404).
        app.get(format!("/cp/api/ai/tasks/{http_task_id}"))
            .acting_as(&other_editor)
            .await
            .assert_status(404);
        app.post(format!("/cp/api/ai/tasks/{http_task_id}/decide"))
            .acting_as(&other_editor)
            .json(Decisions::approve_all())
            .await
            .assert_status(404);

        // 2. Exercise full durable `AiEditorialTaskWorkflow` pause -> simulated restart ->
        //    `POST /cp/api/ai/tasks/{task_id}/decide` -> `advance()` completion!
        let task_id = "01JW5TASKRESTART0000000001".to_owned();
        let expected_channel = format!("private-{}", ai_editorial_task_channel_name(&task_id));
        let token = ai_editorial_task_token(&task_id);

        let fake = StokeEditorialAgent::fake()
            // Step 0 (`agent_run_0`): proposes deleting ARTICLE_DRAFT_ID -> pauses for approval!
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_DRAFT_ID, "force": true }),
            )])
            // Resume step (`agent_resume_0`, after simulated restart): completes cleanly!
            .script([Reply::text(
                "Durable task completed: deleted Winter Draft Notes.",
            )])
            .prevent_stray_prompts();

        let wf_run = app
            .workflow(AiEditorialTaskWorkflow {
                task_id: task_id.clone(),
                user_id: owner.id,
                active_site: "en".to_owned(),
                prompt: "Clean up obsolete winter draft.".to_owned(),
            })
            .await;

        // Workflow runs `agent_run_0`, broadcasts stream events + approval request over
        // `private-cp.ai.task.{task_id}`, records an AuditLog, and suspends
        // durably waiting on `token`!
        wf_run.assert_waiting_for(&token);
        fake.assert_prompted_times(1);

        // Verify broadcast events reached `private-cp.ai.task.{task_id}`.
        let approval_broadcasts = broadcasts.broadcast_named("tool_approval_request");
        assert!(
            approval_broadcasts
                .iter()
                .any(|m| m.channels.iter().any(|ch| ch == &expected_channel)),
            "expected tool_approval_request broadcast on {expected_channel}, got {approval_broadcasts:?}"
        );

        // Inspect task via HTTP (simulating frontend/operator querying after restart).
        let show_task = app
            .get(format!("/cp/api/ai/tasks/{task_id}"))
            .acting_as(&owner)
            .await;
        show_task.assert_ok();
        assert_eq!(show_task.json()["awaitingApproval"], json!(true));
        let pending_call_ids = show_task.json()["pendingCallIds"].as_array().unwrap().clone();
        assert_eq!(pending_call_ids.len(), 1);
        let pending_call_id = pending_call_ids[0].as_str().unwrap().to_owned();

        // The full pending call, including its arguments, is readable from the journal.
        assert_eq!(
            show_task.json()["pendingApprovals"][0]["arguments"]["id"],
            ARTICLE_DRAFT_ID
        );
        assert_eq!(show_task.json()["canApprove"], json!(true));

        // The pause is audited, but never listed as an `EditorialReview`: rejecting one of those in
        // the AI Inbox discards or reverts the entry instead of answering the tool call.
        assert!(
            AuditLog::query()
                .filter(AuditLog::action.eq("ai.task.awaiting_approval"))
                .filter(AuditLog::target_path.eq(format!("ai_task:{task_id}")))
                .exists()
                .await?
        );
        assert!(
            !EditorialReview::query()
                .filter(EditorialReview::entry_id.eq(ARTICLE_DRAFT_ID))
                .exists()
                .await?
        );

        // Mismatched call ID on `/decide` returns 409 Conflict (`approval_mismatch`).
        let bad_decide = app
            .post(format!("/cp/api/ai/tasks/{task_id}/decide"))
            .acting_as(&owner)
            .json(Decisions::approve("call_wrong_id"))
            .await;
        bad_decide.assert_status(409);
        assert_eq!(bad_decide.json()["error"], "approval_mismatch");

        // Owner approves via `POST /cp/api/ai/tasks/{task_id}/decide` -> resumes durable token!
        let decide_ok = app
            .post(format!("/cp/api/ai/tasks/{task_id}/decide"))
            .acting_as(&owner)
            .json(Decisions::approve(&pending_call_id))
            .await;
        decide_ok.assert_ok();
        assert_eq!(decide_ok.json()["resumed"], json!(true));

        // Simulate worker advancing after process restart: step 0 replays from journal (NOT
        // re-prompted!), `agent_resume_0` executes `resume_approvals` + deletes the entry, and
        // workflow completes!
        wf_run.advance().await.assert_completed();
        let outcome: AiEditorialTaskOutcome = wf_run
            .info()
            .expect("workflow run info")
            .output()?
            .expect("completed workflow outcome");
        assert_eq!(outcome.task_id, task_id);
        assert_eq!(outcome.status, "completed");
        assert_eq!(outcome.approval_rounds, 1);
        assert_eq!(
            outcome.output,
            "Durable task completed: deleted Winter Draft Notes."
        );
        // Only 2 total agent prompts ran (initial + resume; step 0 was replayed from journal!).
        fake.assert_prompted_times(2);
        assert!(
            AuditLog::query()
                .filter(AuditLog::action.eq("ai.tool.delete_entry"))
                .exists()
                .await?,
            "expected ai.tool.delete_entry audit log from resumed approval execution"
        );

        let state = laravel::resolve::<AppState>().await?;
        assert!(
            state.content_store.load().entry(ARTICLE_DRAFT_ID).is_none(),
            "approved durable task must have deleted ARTICLE_DRAFT_ID"
        );

        // Subsequent `/decide` on completed task returns 409 Conflict.
        app.post(format!("/cp/api/ai/tasks/{task_id}/decide"))
            .acting_as(&owner)
            .json(Decisions::approve(&pending_call_id))
            .await
            .assert_status(409);

        drop(fake);

        // 3. Security: If the user's `entries.delete` permission is REVOKED while the durable task
        //    is suspended, resuming & approving MUST fail closed (entry remains untouched)!
        let revoked_task_id = "01JW5TASKREVOKE00000000002".to_owned();
        let revoke_fake = StokeEditorialAgent::fake()
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_REF_ID, "force": true }),
            )])
            .script([Reply::text("Deletion was refused due to revoked permissions.")])
            .prevent_stray_prompts();

        let wf_revoke = app
            .workflow(AiEditorialTaskWorkflow {
                task_id: revoked_task_id.clone(),
                user_id: owner.id,
                active_site: "en".to_owned(),
                prompt: "Delete referring note".to_owned(),
            })
            .await;
        wf_revoke.assert_waiting_for(ai_editorial_task_token(&revoked_task_id));

        // 3a. Revoking ALL roles from `owner` immediately blocks `show_task` & `decide_task` with 403.
        let owner_id = owner.id;
        db::query!("DELETE FROM user_roles WHERE user_id = {owner_id}")
            .delete()
            .await?;

        app.get(format!("/cp/api/ai/tasks/{revoked_task_id}"))
            .acting_as(&owner)
            .await
            .assert_forbidden();
        app.post(format!("/cp/api/ai/tasks/{revoked_task_id}/decide"))
            .acting_as(&owner)
            .json(json!({ "decisions": {}, "fallback": { "decision": "reject" } }))
            .await
            .assert_forbidden();

        // 3b. Downgrading `owner` to a read-only `entries.view` role (without `entries.delete`)
        //     still allows viewing/deciding the task, while live SQL role reload on workflow resume
        //     fails `delete_entry` closed with 403 (leaving ARTICLE_REF_ID intact on disk).
        let viewer_role = create!(Role {
            handle: "viewer_after_revoke",
            title: "Viewer Only",
            permissions: json!(["entries.view:articles"]),
        })
        .await?;
        assign_role(&owner, &viewer_role).await?;

        let show_rev = app
            .get(format!("/cp/api/ai/tasks/{revoked_task_id}"))
            .acting_as(&owner)
            .await;
        show_rev.assert_ok();
        let rev_call_id = show_rev.json()["pendingCallIds"][0]
            .as_str()
            .unwrap()
            .to_owned();

        app.post(format!("/cp/api/ai/tasks/{revoked_task_id}/decide"))
            .acting_as(&owner)
            .json(Decisions::approve(&rev_call_id))
            .await
            .assert_ok();

        wf_revoke.advance().await.assert_completed();

        // Because live roles were reloaded from SQL on resume, `delete_entry` failed closed with
        // 403 and ARTICLE_REF_ID is STILL intact on disk!
        assert!(
            state.content_store.load().entry(ARTICLE_REF_ID).is_some(),
            "revoked role must prevent deletion when suspended workflow resumes"
        );
        revoke_fake.assert_prompted_times(2);

        Ok(())
    })
    .await
}

// ============================================================================
// 8. P0 Regressions: Partial Update Preservation & Pre-Edit Review Baseline
// ============================================================================

#[laravel::test]
async fn partial_update_preserves_live_status_fields_body_and_sets_pre_edit_review_baseline()
-> laravel::Result<()> {
    // Part A: Updating an existing Published entry with omitted `status`, omitted `title`, and
    // omitted `body_markdown` must preserve `Published`, untouched fields, and Markdown body.
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let admin = create_admin_user("Partial Admin", "partial@fieldnotes.dev").await?;
        let state = laravel::resolve::<AppState>().await?;
        let before_pub = state
            .content_store
            .load()
            .entry(ARTICLE_PUB_ID)
            .cloned()
            .expect("published article");
        let original_title = before_pub.data.get("title").cloned();
        let original_body = before_pub.body_markdown.clone();
        assert!(original_body.as_deref().is_some_and(|b| !b.is_empty()));

        let fake = StokeEditorialAgent::fake()
            .script([Reply::call(
                "upsert_entry_draft",
                json!({
                    "collection": "articles",
                    "id": ARTICLE_PUB_ID,
                    "slug": "published-guide",
                    "data": { "summary": "Refreshed summary only." }
                }),
            )])
            .script([Reply::text("Updated summary without unpublishing.")])
            .prevent_stray_prompts();

        let chat = app
            .post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "message": "Refresh the summary of the published guide" }))
            .await;
        chat.assert_ok();
        let pause = parse_sse_events(&chat.text())
            .into_iter()
            .find(|(n, _)| n == "tool_approval_request")
            .expect("editing published entry must pause");
        let call_id = pause.1["pending_approvals"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let conv_id = app
            .get("/cp/api/ai/conversations")
            .acting_as(&admin)
            .await
            .json()["conversations"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let resume = app
            .post(format!("/cp/api/ai/conversations/{conv_id}/approvals"))
            .acting_as(&admin)
            .json(Decisions::approve(&call_id))
            .await;
        resume.assert_ok();
        let resume_events = parse_sse_events(&resume.text());
        let tool_res = resume_events
            .iter()
            .find(|(n, p)| n == "tool_result" && p["result"]["name"] == "upsert_entry_draft")
            .expect("resumed upsert_entry_draft tool_result");
        assert_eq!(
            tool_res.1["result"]["failed"],
            json!(false),
            "partial update must succeed: {:?}",
            tool_res.1
        );

        let after_pub = state
            .content_store
            .load()
            .entry(ARTICLE_PUB_ID)
            .cloned()
            .expect("published article after edit");
        assert_eq!(
            after_pub.status,
            EntryStatus::Published,
            "omitting `status` on an existing Published entry must NOT unpublish it"
        );
        assert_eq!(
            after_pub.data.get("title"),
            original_title.as_ref(),
            "untouched Blueprint fields must be preserved on partial update"
        );
        assert_eq!(
            after_pub.data.get("summary"),
            Some(&FieldValue::String("Refreshed summary only.".to_owned()))
        );
        assert_eq!(
            after_pub.body_markdown, original_body,
            "omitting `body_markdown` must NOT wipe the existing Markdown body"
        );

        fake.assert_prompted_times(2);
        Ok::<_, laravel::Error>(())
    })
    .await?;

    // Part B: Under `draft_only_policy`, downgrading an update to `in_review` must store the
    // *pre-edit* ETag and baseline revision on `EditorialReview` (and `None` for brand-new entries).
    let dir_policy = build_studio_workspace();
    let app_policy = studio_app(dir_policy.path(), &[("STOKE_AI_DRAFT_ONLY_POLICY", "true")]);

    app_policy
        .scope(async || {
            let admin = create_admin_user("Baseline Admin", "baseline@fieldnotes.dev").await?;
            let state = laravel::resolve::<AppState>().await?;
            let before_draft = state
                .content_store
                .load()
                .entry(ARTICLE_DRAFT_ID)
                .cloned()
                .expect("draft article");
            let pre_edit_etag = before_draft.content_hash.clone();

            let fake = StokeEditorialAgent::fake()
                .script([Reply::call(
                    "upsert_entry_draft",
                    json!({
                        "collection": "articles",
                        "id": ARTICLE_DRAFT_ID,
                        "slug": "winter-draft",
                        "status": "published",
                        "data": { "title": "AI Rewritten Draft Title" }
                    }),
                )])
                .script([Reply::text("Downgraded update queued for review.")])
                .script([Reply::call(
                    "upsert_entry_draft",
                    json!({
                        "collection": "articles",
                        "slug": "brand-new-review-post",
                        "status": "published",
                        "data": { "title": "Brand New Post" }
                    }),
                )])
                .script([Reply::text("Downgraded new post queued for review.")])
                .prevent_stray_prompts();

            // 1. Update existing draft -> downgraded to in_review with pre-edit baseline!
            let chat1 = app_policy
                .post("/cp/api/ai/chat")
                .acting_as(&admin)
                .json(json!({ "message": "Rewrite and publish draft-notes" }))
                .await;
            chat1.assert_ok();
            let call_id_1 = parse_sse_events(&chat1.text())
                .into_iter()
                .find(|(n, _)| n == "tool_approval_request")
                .expect("pause 1")
                .1["pending_approvals"][0]["id"]
                .as_str()
                .unwrap()
                .to_owned();
            let conv_1 = app_policy
                .get("/cp/api/ai/conversations")
                .acting_as(&admin)
                .await
                .json()["conversations"][0]["id"]
                .as_str()
                .unwrap()
                .to_owned();
            let res1 = app_policy
                .post(format!("/cp/api/ai/conversations/{conv_1}/approvals"))
                .acting_as(&admin)
                .json(Decisions::approve(&call_id_1))
                .await;
            res1.assert_ok();
            let tool1 = parse_sse_events(&res1.text())
                .into_iter()
                .find(|(n, p)| n == "tool_result" && p["result"]["name"] == "upsert_entry_draft")
                .expect("tool 1");
            let review_id_1 = tool1.1["result"]["output"]["value"]["editorial_review_id"]
                .as_i64()
                .expect("review_id_1");
            let post_rev_id_1 = tool1.1["result"]["output"]["value"]["revision_id"]
                .as_i64()
                .expect("post_rev_id_1");

            let review_1 = EditorialReview::find_or_fail(review_id_1).await?;
            assert_eq!(
                review_1.base_etag.as_deref(),
                Some(pre_edit_etag.as_str()),
                "EditorialReview.base_etag must record the pre-edit ETag, not the post-write ETag"
            );
            let base_rev_id = review_1
                .base_revision_id
                .expect("existing entry downgrade must capture baseline revision");
            assert_ne!(
                base_rev_id, post_rev_id_1,
                "base_revision_id must point to the pre-edit baseline revision, not the new AI revision"
            );
            let base_rev = Revision::find_or_fail(base_rev_id).await?;
            assert!(
                base_rev.yaml_snapshot.contains("Winter Draft Notes"),
                "baseline revision must contain pre-edit content, got: {}",
                base_rev.yaml_snapshot
            );
            assert!(!base_rev.yaml_snapshot.contains("AI Rewritten Draft Title"));

            // 2. Brand-new entry downgraded -> base_etag & base_revision_id MUST be None!
            let chat2 = app_policy
                .post("/cp/api/ai/chat")
                .acting_as(&admin)
                .json(json!({ "message": "Create and publish brand-new-review-post" }))
                .await;
            chat2.assert_ok();
            let call_id_2 = parse_sse_events(&chat2.text())
                .into_iter()
                .find(|(n, _)| n == "tool_approval_request")
                .expect("pause 2")
                .1["pending_approvals"][0]["id"]
                .as_str()
                .unwrap()
                .to_owned();
            let convs2 = app_policy
                .get("/cp/api/ai/conversations")
                .acting_as(&admin)
                .await
                .json();
            let conv_2 = convs2["conversations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["awaitingApproval"] == json!(true))
                .expect("awaiting conv 2")["id"]
                .as_str()
                .unwrap()
                .to_owned();
            let res2 = app_policy
                .post(format!("/cp/api/ai/conversations/{conv_2}/approvals"))
                .acting_as(&admin)
                .json(Decisions::approve(&call_id_2))
                .await;
            res2.assert_ok();
            let tool2 = parse_sse_events(&res2.text())
                .into_iter()
                .find(|(n, p)| n == "tool_result" && p["result"]["name"] == "upsert_entry_draft")
                .expect("tool 2");
            let review_id_2 = tool2.1["result"]["output"]["value"]["editorial_review_id"]
                .as_i64()
                .expect("review_id_2");
            let review_2 = EditorialReview::find_or_fail(review_id_2).await?;
            assert_eq!(review_2.base_etag, None);
            assert_eq!(review_2.base_revision_id, None);

            fake.assert_prompted_times(4);
            Ok(())
        })
        .await
}

// ============================================================================
// 9. P1/P2 Regressions: Unauthorized Delete Fast-Fail, Conversation Lock &
//    Pagination, Decide Budget Gate, Multi-Call Reviews, Multi-Site Translator
// ============================================================================

#[laravel::test]
async fn p1_p2_security_lock_budget_multicall_and_multisite_regressions() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    // Add a 3rd site (`de`) to verify multi-site translator tool registration (P2 #11).
    let cfg_path = dir.path().join("config/stoke.yaml");
    let mut cfg_yaml = fs::read_to_string(&cfg_path).unwrap();
    cfg_yaml = cfg_yaml.replace(
        "media:",
        "  - handle: de\n    name: German\n    locale: de\n    url_prefix: /de\n    url: https://fieldnotes.dev\n    default: false\n    fallback_site: en\nmedia:",
    );
    fs::write(&cfg_path, cfg_yaml).unwrap();

    let app = studio_app(dir.path(), &[("STOKE_AI_DAILY_TOKEN_BUDGET", "1000")]);

    app.scope(async || {
        let _broadcast = broadcast::fake();
        let admin = create_admin_user("Regression Admin", "reg-admin@fieldnotes.dev").await?;
        let limited_viewer = create_user_with_permissions(
            "Articles Viewer Only",
            "viewer-only@fieldnotes.dev",
            "articles_viewer_only",
            json!(["entries.view:articles"]),
        )
        .await?;
        let state = laravel::resolve::<AppState>().await?;

        // 1. P2 #11: Multi-site 3+ locales register BOTH `translator` (fr) and `translator_de` (de).
        let multi_agent = StokeEditorialAgent::for_editor(
            Arc::new((*state).clone()),
            EditorSession {
                user_id: admin.id,
                is_super_admin: true,
                roles: Vec::new(),
                active_site: "en".to_owned(),
                draft_only_policy: false,
            },
        );
        let tool_names: Vec<String> = multi_agent
            .tools()
            .definitions()
            .into_iter()
            .map(|d| d.name().to_owned())
            .collect();
        assert!(tool_names.iter().any(|n| n == "translator"));
        assert!(
            tool_names.iter().any(|n| n == "translator_de"),
            "expected per-site translator_de tool on 3-site config, got {tool_names:?}"
        );

        // 2. P1 #3: Unauthorized `delete_entry` inside `AiEditorialTaskWorkflow` fails closed
        //    immediately (0 approval rounds) without pausing or creating an `EditorialReview`
        //    pointing to the restricted `pages` entry.
        let unauth_task_id = "01JW5UNAUTHDELETE000000001".to_owned();
        let unauth_fake = StokeEditorialAgent::fake()
            .script([
                Reply::call("delete_entry", json!({ "id": PAGE_PUB_ID, "force": true })),
                Reply::text("Cannot delete restricted page."),
            ])
            .prevent_stray_prompts();

        let wf_unauth = app
            .workflow(AiEditorialTaskWorkflow {
                task_id: unauth_task_id,
                user_id: limited_viewer.id,
                active_site: "en".to_owned(),
                prompt: "Delete the secret page".to_owned(),
            })
            .await;
        wf_unauth.assert_completed();
        let unauth_outcome: AiEditorialTaskOutcome = wf_unauth
            .info()
            .expect("info")
            .output()?
            .expect("outcome");
        assert_eq!(unauth_outcome.approval_rounds, 0);
        assert!(
            !EditorialReview::query()
                .filter(EditorialReview::entry_id.eq(PAGE_PUB_ID))
                .exists()
                .await?,
            "unauthorized delete_entry must never create an EditorialReview for a restricted entry"
        );
        assert!(state.content_store.load().entry(PAGE_PUB_ID).is_some());
        unauth_fake.assert_prompted_times(1);
        drop(unauth_fake);

        // 3. P1 #4 & #6: Bounded `show_conversation` pagination + `delete_conversation` lock guard.
        let chat_fake = StokeEditorialAgent::fake()
            .script([Reply::text("First reply")])
            .script([Reply::text("Second reply")])
            .prevent_stray_prompts();

        app.post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "message": "Hello 1" }))
            .await
            .assert_ok();
        let list_res = app.get("/cp/api/ai/conversations").acting_as(&admin).await;
        list_res.assert_ok();
        let conv_id = list_res.json()["conversations"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        app.post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "conversationId": conv_id, "message": "Hello 2" }))
            .await
            .assert_ok();

        let list_after = app.get("/cp/api/ai/conversations").acting_as(&admin).await;
        list_after.assert_ok();
        assert_eq!(list_after.json()["conversations"][0]["messageCount"], json!(4));
        assert_eq!(
            list_after.json()["conversations"][0]["awaitingApproval"],
            json!(false)
        );

        let page1 = app
            .get(format!("/cp/api/ai/conversations/{conv_id}?limit=2"))
            .acting_as(&admin)
            .await;
        page1.assert_ok();
        assert_eq!(page1.json()["messages"].as_array().unwrap().len(), 2);
        assert_eq!(page1.json()["pagination"]["hasMore"], json!(true));
        let cursor = page1.json()["pagination"]["nextBeforeId"]
            .as_i64()
            .expect("nextBeforeId");
        let page2 = app
            .get(format!(
                "/cp/api/ai/conversations/{conv_id}?limit=2&before_id={cursor}"
            ))
            .acting_as(&admin)
            .await;
        page2.assert_ok();
        assert_eq!(page2.json()["messages"].as_array().unwrap().len(), 2);
        assert_eq!(page2.json()["pagination"]["hasMore"], json!(false));

        // Hold conversation lock -> DELETE must return 409 conversation_busy!
        let busy_lock = cache::lock(&format!("ai:conv:busy:{conv_id}"), 30.seconds())?;
        assert!(busy_lock.acquire().await?);
        let busy_del = app
            .delete(format!("/cp/api/ai/conversations/{conv_id}"))
            .acting_as(&admin)
            .await;
        busy_del.assert_status(409);
        assert_eq!(busy_del.json()["error"], "conversation_busy");
        busy_lock.release().await?;

        // Once lock is released, DELETE succeeds!
        app.delete(format!("/cp/api/ai/conversations/{conv_id}"))
            .acting_as(&admin)
            .await
            .assert_ok();
        chat_fake.assert_prompted_times(2);
        drop(chat_fake);

        // 4. P1 #7: A multi-call approval pause applies each call's own decision.
        let multi_task_id = "01JW5MULTICALLTASK00000001".to_owned();
        let multi_fake = StokeEditorialAgent::fake()
            .script([Reply::calls(vec![
                (
                    "delete_entry".to_owned(),
                    json!({ "id": ARTICLE_DRAFT_ID, "force": true }),
                ),
                (
                    "delete_entry".to_owned(),
                    json!({ "id": ARTICLE_REF_ID, "force": true }),
                ),
            ])])
            .script([Reply::text("Applied per-call decisions.")])
            .prevent_stray_prompts();

        let wf_multi = app
            .workflow(AiEditorialTaskWorkflow {
                task_id: multi_task_id.clone(),
                user_id: admin.id,
                active_site: "en".to_owned(),
                prompt: "Delete both draft articles".to_owned(),
            })
            .await;
        wf_multi.assert_waiting_for(ai_editorial_task_token(&multi_task_id));

        let show_multi = app
            .get(format!("/cp/api/ai/tasks/{multi_task_id}"))
            .acting_as(&admin)
            .await;
        show_multi.assert_ok();
        let call_ids: Vec<String> = show_multi.json()["pendingCallIds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(call_ids.len(), 2);

        // Approve call 0 (`ARTICLE_DRAFT_ID`), reject call 1 (`ARTICLE_REF_ID`).
        let mut by_id = BTreeMap::new();
        by_id.insert(call_ids[0].clone(), Decision::Approve);
        by_id.insert(
            call_ids[1].clone(),
            Decision::Reject {
                reason: Some("Keep referring note.".to_owned()),
            },
        );
        let mixed_decisions = Decisions {
            by_id,
            fallback: None,
        };

        app.post(format!("/cp/api/ai/tasks/{multi_task_id}/decide"))
            .acting_as(&admin)
            .json(&mixed_decisions)
            .await
            .assert_ok();

        wf_multi.advance().await.assert_completed();
        assert!(state.content_store.load().entry(ARTICLE_DRAFT_ID).is_none());
        assert!(state.content_store.load().entry(ARTICLE_REF_ID).is_some());
        multi_fake.assert_prompted_times(2);
        drop(multi_fake);

        // 5. P1 #7: `decide_task` rejects with 429 `ai_budget_exhausted` when daily budget spent,
        //    leaving the workflow waiting without consuming the token.
        let budget_task_id = "01JW5BUDGETDECIDE000000001".to_owned();
        let budget_fake = StokeEditorialAgent::fake()
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_REF_ID, "force": true }),
            )])
            .prevent_stray_prompts();

        let wf_budget = app
            .workflow(AiEditorialTaskWorkflow {
                task_id: budget_task_id.clone(),
                user_id: admin.id,
                active_site: "en".to_owned(),
                prompt: "Delete referring note".to_owned(),
            })
            .await;
        wf_budget.assert_waiting_for(ai_editorial_task_token(&budget_task_id));

        let show_budget = app
            .get(format!("/cp/api/ai/tasks/{budget_task_id}"))
            .acting_as(&admin)
            .await;
        let budget_call_id = show_budget.json()["pendingCallIds"][0]
            .as_str()
            .unwrap()
            .to_owned();

        // Exhaust the 1000-token daily budget!
        record_daily_token_usage(1_000).await?;

        let decide_blocked = app
            .post(format!("/cp/api/ai/tasks/{budget_task_id}/decide"))
            .acting_as(&admin)
            .json(Decisions::approve(&budget_call_id))
            .await;
        decide_blocked.assert_status(429);
        assert_eq!(decide_blocked.json()["error"], "ai_budget_exhausted");

        // Workflow is STILL waiting because the wait token was NOT consumed!
        let still_waiting = app
            .get(format!("/cp/api/ai/tasks/{budget_task_id}"))
            .acting_as(&admin)
            .await;
        still_waiting.assert_ok();
        assert_eq!(still_waiting.json()["awaitingApproval"], json!(true));
        budget_fake.assert_prompted_times(1);

        Ok(())
    })
    .await
}

// ============================================================================
// 10. Wave 5 Review Regressions
// ============================================================================

/// Sends one Studio chat turn and returns its SSE events and conversation ID.
async fn studio_chat(
    app: &Application,
    user: &User,
    body: Value,
) -> (Vec<(String, Value)>, String) {
    let response = app
        .post("/cp/api/ai/chat")
        .acting_as(user)
        .json(body)
        .await;
    response.assert_ok();
    let events = parse_sse_events(&response.text());
    let conversation_id = events
        .iter()
        .find(|(name, _)| name == "stream_end")
        .expect("stream_end")
        .1["conversation_id"]
        .as_str()
        .expect("conversation_id")
        .to_owned();
    (events, conversation_id)
}

/// Sends a chat turn whose tool calls all need approval, approves them, and returns the results.
async fn chat_and_approve(app: &Application, user: &User) -> Vec<Value> {
    let (_, conversation_id) = studio_chat(app, user, json!({ "message": "Go" })).await;
    let resumed = app
        .post(format!("/cp/api/ai/conversations/{conversation_id}/approvals"))
        .acting_as(user)
        .json(Decisions::approve_all())
        .await;
    resumed.assert_ok();
    tool_results(&parse_sse_events(&resumed.text()))
}

fn tool_results(events: &[(String, Value)]) -> Vec<Value> {
    events
        .iter()
        .filter(|(name, payload)| name == "tool_result" && payload["preliminary"] != json!(true))
        .map(|(_, payload)| payload["result"].clone())
        .collect()
}

fn task(task_id: &str, owner: &User) -> AiEditorialTaskWorkflow {
    AiEditorialTaskWorkflow {
        task_id: task_id.to_owned(),
        user_id: owner.id,
        active_site: "en".to_owned(),
        prompt: "Tidy up the drafts".to_owned(),
    }
}

#[laravel::test]
async fn only_the_task_owner_can_approve_or_edit_tool_calls() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let owner = create_admin_user("Task Owner", "task-owner@fieldnotes.dev").await?;
        let ai_admin = create_user_with_permissions(
            "AI Admin",
            "ai-admin@fieldnotes.dev",
            "ai_manager",
            json!(["ai.manage"]),
        )
        .await?;
        let state = laravel::resolve::<AppState>().await?;
        let fake = StokeEditorialAgent::fake()
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_DRAFT_ID, "force": true }),
            )])
            .prevent_stray_prompts();

        let task_id = "01JW5OWNERONLY00000000001";
        let run = app.workflow(task(task_id, &owner)).await;
        run.assert_waiting_for(ai_editorial_task_token(task_id));

        let shown = app
            .get(format!("/cp/api/ai/tasks/{task_id}"))
            .acting_as(&ai_admin)
            .await;
        shown.assert_ok();
        assert_eq!(shown.json()["canApprove"], json!(false));
        let call_id = shown.json()["pendingCallIds"][0].as_str().unwrap().to_owned();

        let decide_url = format!("/cp/api/ai/tasks/{task_id}/decide");
        let edit_to_published = Decisions {
            by_id: BTreeMap::from([(
                call_id.clone(),
                Decision::Edit {
                    arguments: json!({ "id": ARTICLE_PUB_ID, "force": true }),
                },
            )]),
            fallback: None,
        };
        for decisions in [
            Decisions::approve(&call_id),
            Decisions::approve_all(),
            edit_to_published,
        ] {
            let refused = app
                .post(&decide_url)
                .acting_as(&ai_admin)
                .json(decisions)
                .await;
            refused.assert_status(403);
            assert_eq!(refused.json()["error"], "owner_approval_required");
        }

        // An admin's rejection ends the task. Its reason would otherwise reach the owner's agent as
        // an instruction, so a second prompt here would fail as stray.
        app.post(&decide_url)
            .acting_as(&ai_admin)
            .json(Decisions {
                by_id: BTreeMap::from([(
                    call_id,
                    Decision::Reject {
                        reason: Some("Create a draft instead".to_owned()),
                    },
                )]),
                fallback: None,
            })
            .await
            .assert_ok();
        run.advance().await.assert_completed();
        fake.assert_prompted_times(1);

        let graph = state.content_store.load();
        assert!(graph.entry(ARTICLE_DRAFT_ID).is_some());
        assert!(graph.entry(ARTICLE_PUB_ID).is_some());
        let audit = AuditLog::query()
            .filter(AuditLog::action.eq("cp.ai.tasks.decide"))
            .first()
            .await?
            .expect("decision audit");
        assert!(audit.diff_summary.unwrap().contains("Create a draft instead"));
        Ok(())
    })
    .await
}

#[laravel::test]
async fn tasks_list_and_require_decisions_for_every_pending_call() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let owner = create_admin_user("Bulk Owner", "bulk@fieldnotes.dev").await?;
        let state = laravel::resolve::<AppState>().await?;
        let calls = (0..25)
            .map(|i| {
                (
                    "upsert_entry_draft".to_owned(),
                    json!({
                        "collection": "articles",
                        "slug": format!("bulk-{i}"),
                        "status": "published",
                        "data": { "title": format!("Bulk {i}") }
                    }),
                )
            })
            .collect();
        let _fake = StokeEditorialAgent::fake()
            .script([Reply::calls(calls)])
            .script([Reply::text("Published all of them.")])
            .prevent_stray_prompts();

        let task_id = "01JW5MANYPENDING000000001";
        let run = app.workflow(task(task_id, &owner)).await;
        run.assert_waiting_for(ai_editorial_task_token(task_id));

        let shown = app
            .get(format!("/cp/api/ai/tasks/{task_id}"))
            .acting_as(&owner)
            .await
            .json();
        let ids: Vec<String> = shown["pendingCallIds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ids.len(), 25);
        assert_eq!(shown["pendingApprovals"].as_array().unwrap().len(), 25);
        assert_eq!(shown["pendingApprovals"][24]["arguments"]["slug"], "bulk-24");

        // Leaving one call undecided is refused before it can fail the task.
        let decide_url = format!("/cp/api/ai/tasks/{task_id}/decide");
        let partial = Decisions {
            by_id: ids[..24]
                .iter()
                .map(|id| (id.clone(), Decision::Approve))
                .collect(),
            fallback: None,
        };
        app.post(&decide_url)
            .acting_as(&owner)
            .json(partial)
            .await
            .assert_status(409);

        app.post(&decide_url)
            .acting_as(&owner)
            .json(Decisions::approve_all())
            .await
            .assert_ok();
        run.advance().await.assert_completed();
        let published = state
            .content_store
            .load()
            .entries_by_id
            .values()
            .filter(|e| e.slug.starts_with("bulk-") && e.status == EntryStatus::Published)
            .count();
        assert_eq!(published, 25);

        let done = app
            .get(format!("/cp/api/ai/tasks/{task_id}"))
            .acting_as(&owner)
            .await
            .json();
        assert_eq!(done["pendingCallIds"], json!([]));
        assert_eq!(done["pendingApprovals"], json!([]));
        Ok(())
    })
    .await
}

#[laravel::test]
async fn tasks_cut_short_by_the_step_limit_are_not_reported_completed() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[("STOKE_AI_MAX_STEPS", "2")]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let owner = create_admin_user("Limit Owner", "limit@fieldnotes.dev").await?;

        let cut_short = StokeEditorialAgent::fake()
            .script([
                Reply::call("list_collections", json!({})),
                Reply::call("list_collections", json!({})),
            ])
            .prevent_stray_prompts();
        let run = app.workflow(task("01JW5MAXSTEPS000000000001", &owner)).await;
        run.assert_completed();
        let outcome: AiEditorialTaskOutcome = run.info().unwrap().output()?.unwrap();
        assert_eq!(outcome.status, "max_steps");
        drop(cut_short);

        // Answering on the last allowed step is still a finished task.
        let _finished = StokeEditorialAgent::fake()
            .script([
                Reply::call("list_collections", json!({})),
                Reply::text("There are two collections."),
            ])
            .prevent_stray_prompts();
        let run = app.workflow(task("01JW5MAXSTEPS000000000002", &owner)).await;
        run.assert_completed();
        let outcome: AiEditorialTaskOutcome = run.info().unwrap().output()?.unwrap();
        assert_eq!(outcome.status, "completed");
        Ok(())
    })
    .await
}

#[laravel::test]
async fn tasks_survive_an_unreachable_broadcaster() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    // No `broadcast::fake()`: every event goes to a port nothing listens on.
    let app = studio_app(dir.path(), &[("REVERB_PORT", "9")]);

    app.scope(async || {
        let owner = create_admin_user("Offline Owner", "offline@fieldnotes.dev").await?;
        let _fake = StokeEditorialAgent::fake()
            .script([
                Reply::call("list_collections", json!({})),
                Reply::text("Done without Reverb."),
            ])
            .prevent_stray_prompts();
        let run = app.workflow(task("01JW5NOREVERB000000000001", &owner)).await;
        run.assert_completed();
        let outcome: AiEditorialTaskOutcome = run.info().unwrap().output()?.unwrap();
        assert_eq!(outcome.status, "completed");
        assert_eq!(outcome.output, "Done without Reverb.");
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_task_turn_cut_off_by_a_restart_is_not_run_again() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let owner = create_admin_user("Restart Owner", "restart@fieldnotes.dev").await?;
        let fake = StokeEditorialAgent::fake()
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_DRAFT_ID, "force": true }),
            )])
            .prevent_stray_prompts();
        let task_id = "01JW5RESTARTED00000000001";
        let run = app.workflow(task(task_id, &owner)).await;
        run.assert_waiting_for(ai_editorial_task_token(task_id));

        // Leave the journal as a worker killed mid-resume would: the turn was started by another
        // process and has no recorded result.
        let run_id = run.info().unwrap().id().to_string();
        let now = laravel::now().timestamp();
        db::query!(
            "INSERT INTO workflow_steps (run_id, kind, name, status, tries, output, started_at, finished_at) VALUES ({run_id}, 'step', 'agent_resume_0_started', 'completed', 1, '\"earlier-worker\"', {now}, {now})"
        )
        .insert()
        .await?;

        app.post(format!("/cp/api/ai/tasks/{task_id}/decide"))
            .acting_as(&owner)
            .json(Decisions::approve_all())
            .await
            .assert_ok();
        run.advance().await.assert_completed();

        let outcome: AiEditorialTaskOutcome = run.info().unwrap().output()?.unwrap();
        assert_eq!(outcome.status, "interrupted");
        fake.assert_prompted_times(1);
        let state = laravel::resolve::<AppState>().await?;
        assert!(state.content_store.load().entry(ARTICLE_DRAFT_ID).is_some());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn parallel_edits_to_one_entry_both_survive() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create_admin_user("Parallel Admin", "parallel@fieldnotes.dev").await?;
        let edit = |data: Value| {
            (
                "upsert_entry_draft".to_owned(),
                json!({
                    "collection": "articles",
                    "id": ARTICLE_DRAFT_ID,
                    "slug": "winter-draft",
                    "data": data
                }),
            )
        };
        let _fake = StokeEditorialAgent::fake()
            .script([
                Reply::calls(vec![
                    edit(json!({ "title": "New Title" })),
                    edit(json!({ "summary": "New summary." })),
                ]),
                Reply::text("Updated both."),
            ])
            .prevent_stray_prompts();
        let (events, _) = studio_chat(&app, &admin, json!({ "message": "Update both" })).await;
        for result in tool_results(&events) {
            assert_eq!(result["failed"], json!(false), "{result}");
        }

        let state = laravel::resolve::<AppState>().await?;
        let entry = state
            .content_store
            .load()
            .entry(ARTICLE_DRAFT_ID)
            .cloned()
            .unwrap();
        assert_eq!(
            entry.data.get("title"),
            Some(&FieldValue::String("New Title".to_owned()))
        );
        assert_eq!(
            entry.data.get("summary"),
            Some(&FieldValue::String("New summary.".to_owned()))
        );
        Ok(())
    })
    .await
}

#[laravel::test]
async fn scheduling_and_publishing_match_the_control_panel() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create_admin_user("Schedule Admin", "schedule@fieldnotes.dev").await?;
        let state = laravel::resolve::<AppState>().await?;
        let upsert = |slug: &str, status: &str, published_at: Option<&str>| {
            (
                "upsert_entry_draft".to_owned(),
                json!({
                    "collection": "articles",
                    "slug": slug,
                    "status": status,
                    "published_at": published_at,
                    "data": { "title": slug }
                }),
            )
        };
        let _fake = StokeEditorialAgent::fake()
            .script([Reply::calls(vec![
                upsert("no-date", "scheduled", None),
                upsert("past-date", "scheduled", Some("2020-01-01T09:00:00Z")),
                upsert("launch", "scheduled", Some("2099-01-01T09:00:00Z")),
                upsert("live-now", "published", None),
            ])])
            .script([Reply::text("Done.")])
            .script([Reply::calls(vec![upsert(
                "launch",
                "scheduled",
                Some("2099-02-01T09:00:00Z"),
            )])])
            .script([Reply::text("Moved.")])
            .prevent_stray_prompts();

        let results = chat_and_approve(&app, &admin).await;
        assert_eq!(results.len(), 4);
        assert_eq!(results[0]["failed"], json!(true), "a schedule needs a date");
        assert_eq!(results[1]["failed"], json!(true), "the date must be in the future");
        assert_eq!(results[2]["failed"], json!(false), "{}", results[2]);
        assert_eq!(results[3]["failed"], json!(false), "{}", results[3]);

        let live_id = results[3]["output"]["value"]["id"].as_str().unwrap();
        let live = state.content_store.load().entry(live_id).cloned().unwrap();
        assert_eq!(live.status, EntryStatus::Published);
        assert!(live.published_at.is_some(), "publishing sets a missing date");

        let entry_id = results[2]["output"]["value"]["id"].as_str().unwrap();
        let first = EntrySchedule::query()
            .filter(EntrySchedule::entry_id.eq(entry_id))
            .first()
            .await?
            .expect("scheduling creates the publish schedule");
        assert!(first.workflow_run_id.is_some());

        // Moving the date replaces the schedule, so the old run can no longer publish the entry.
        let moved = chat_and_approve(&app, &admin).await;
        assert_eq!(moved[0]["failed"], json!(false), "{}", moved[0]);
        let schedules = EntrySchedule::query()
            .filter(EntrySchedule::entry_id.eq(entry_id))
            .get()
            .await?;
        assert_eq!(schedules.len(), 1);
        assert_ne!(schedules[0].schedule_nonce, first.schedule_nonce);
        assert_ne!(schedules[0].workflow_run_id, first.workflow_run_id);
        assert!(schedules[0].scheduled_at > first.scheduled_at);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn publishing_closes_open_reviews_and_rejecting_never_deletes_live_entries()
-> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create_admin_user("Review Admin", "review@fieldnotes.dev").await?;
        let author = create_user_with_permissions(
            "Author",
            "author@fieldnotes.dev",
            "article_author",
            json!(["entries.view:articles", "entries.create:articles", "entries.edit:articles"]),
        )
        .await?;
        let state = laravel::resolve::<AppState>().await?;
        let publish = Reply::call(
            "upsert_entry_draft",
            json!({
                "collection": "articles",
                "slug": "reviewed-post",
                "status": "published",
                "data": { "title": "Reviewed Post" }
            }),
        );
        let _fake = StokeEditorialAgent::fake()
            .script([publish.clone()])
            .script([Reply::text("Sent for review.")])
            .script([publish])
            .script([Reply::text("Published.")])
            .prevent_stray_prompts();

        // The author can't publish, so the new post is held in review.
        let held = chat_and_approve(&app, &author).await;
        let review_id = held[0]["output"]["value"]["editorial_review_id"]
            .as_i64()
            .expect("review");
        let entry_id = held[0]["output"]["value"]["id"].as_str().unwrap().to_owned();

        // A publisher's approval through the assistant supersedes that review.
        let published = chat_and_approve(&app, &admin).await;
        assert_eq!(published[0]["output"]["value"]["status"], "published");
        assert_eq!(
            EditorialReview::find_or_fail(review_id).await?.status,
            "cancelled"
        );

        // Even a review that was left open must not take a live entry down.
        let stale = create!(EditorialReview {
            entry_id: entry_id.clone(),
            collection: "articles",
            site: "en",
            status: "in_review",
            author_id: Some(author.id),
        })
        .await?;
        app.post(format!("/cp/ai/reviews/{}/reject", stale.id))
            .acting_as(&admin)
            .json(json!({ "force": true }))
            .await
            .assert_ok();
        assert_eq!(
            EditorialReview::find_or_fail(stale.id).await?.status,
            "rejected"
        );
        let entry = state.content_store.load().entry(&entry_id).cloned();
        assert_eq!(entry.map(|e| e.status), Some(EntryStatus::Published));
        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_saved_edit_is_reported_saved_when_its_history_cannot_be_recorded() -> laravel::Result<()>
{
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let broadcasts = broadcast::fake();
        let admin = create_admin_user("Outage Admin", "outage@fieldnotes.dev").await?;
        let _fake = StokeEditorialAgent::fake()
            .script([
                Reply::call(
                    "upsert_entry_draft",
                    json!({
                        "collection": "articles",
                        "id": ARTICLE_DRAFT_ID,
                        "slug": "winter-draft",
                        "data": { "title": "Saved During Outage" }
                    }),
                ),
                Reply::text("Saved."),
            ])
            .prevent_stray_prompts();
        db::query!("ALTER TABLE revisions RENAME TO revisions_offline")
            .statement()
            .await?;

        let (events, _) = studio_chat(&app, &admin, json!({ "message": "Rename it" })).await;
        let result = &tool_results(&events)[0];
        assert_eq!(result["failed"], json!(false), "{result}");
        assert_eq!(result["output"]["value"]["revision_id"], json!(null));
        assert!(
            result["output"]["value"]["warnings"][0]
                .as_str()
                .unwrap()
                .contains("The entry was saved")
        );
        assert!(
            !broadcasts.broadcast_named("entry.saved").is_empty(),
            "open Control Panel tabs still hear about the save"
        );
        Ok(())
    })
    .await
}

#[laravel::test]
async fn approvals_run_on_the_site_they_were_proposed_for() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create_admin_user("Site Admin", "site@fieldnotes.dev").await?;
        let state = laravel::resolve::<AppState>().await?;
        let _fake = StokeEditorialAgent::fake()
            .script([Reply::call(
                "upsert_entry_draft",
                json!({
                    "collection": "articles",
                    "slug": "a-propos",
                    "status": "published",
                    "data": { "title": "A propos" }
                }),
            )])
            .script([Reply::text("Publie.")])
            .prevent_stray_prompts();

        let (_, conversation_id) = studio_chat(
            &app,
            &admin,
            json!({ "message": "Create the about page", "site": "fr" }),
        )
        .await;
        let approvals_url = format!("/cp/api/ai/conversations/{conversation_id}/approvals");

        let mismatch = app
            .post(&approvals_url)
            .acting_as(&admin)
            .json(json!({ "fallback": Decision::Approve, "site": "en" }))
            .await;
        mismatch.assert_status(409);
        assert_eq!(mismatch.json()["error"], "site_mismatch");

        // The session's active site is the default (`en`), but the call was proposed on `fr`.
        app.post(&approvals_url)
            .acting_as(&admin)
            .json(Decisions::approve_all())
            .await
            .assert_ok();
        let sites: Vec<String> = state
            .content_store
            .load()
            .entries_by_id
            .values()
            .filter(|e| e.slug == "a-propos")
            .map(|e| e.site.clone())
            .collect();
        assert_eq!(sites, ["fr"]);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn sites_added_after_boot_are_available_to_the_assistant() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create_admin_user("New Site Admin", "new-site@fieldnotes.dev").await?;
        let state = laravel::resolve::<AppState>().await?;
        let config_path = dir.path().join("config/stoke.yaml");
        let config = fs::read_to_string(&config_path).unwrap().replace(
            "media:",
            "  - handle: de\n    name: German\n    locale: de\n    url_prefix: /de\n    url: https://fieldnotes.dev\n    default: false\n    fallback_site: en\nmedia:",
        );
        fs::write(&config_path, config).unwrap();
        state.content_store.reload_full().await.expect("reload");

        let _fake = StokeEditorialAgent::fake()
            .script([
                Reply::call(
                    "upsert_entry_draft",
                    json!({
                        "collection": "articles",
                        "slug": "ueber-uns",
                        "data": { "title": "Ueber uns" }
                    }),
                ),
                Reply::text("Erstellt."),
            ])
            .prevent_stray_prompts();
        let (events, _) = studio_chat(
            &app,
            &admin,
            json!({ "message": "Create the about page", "site": "de" }),
        )
        .await;
        let result = &tool_results(&events)[0];
        assert_eq!(result["output"]["value"]["site"], "de", "{result}");
        Ok(())
    })
    .await
}

#[laravel::test]
async fn interrupted_tool_calls_are_not_offered_for_approval() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create_admin_user("Reload Admin", "reload@fieldnotes.dev").await?;
        let fake = StokeEditorialAgent::fake()
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_DRAFT_ID, "force": true }),
            )])
            .script([Reply::text("Picking up where we left off.")])
            .prevent_stray_prompts();
        let (_, conversation_id) =
            studio_chat(&app, &admin, json!({ "message": "Delete the draft" })).await;

        // Closing the tab mid-call leaves the call unanswered on a message that isn't paused, which
        // is also the state after an approval was claimed but its run was cut off.
        db::query!(
            "UPDATE agent_conversation_messages SET status = 'completed' WHERE conversation_id = {conversation_id}"
        )
        .update()
        .await?;

        let conversation_url = format!("/cp/api/ai/conversations/{conversation_id}");
        let shown = app.get(&conversation_url).acting_as(&admin).await.json();
        assert_eq!(shown["pendingApprovals"], json!([]));
        let listed = app
            .get("/cp/api/ai/conversations")
            .acting_as(&admin)
            .await
            .json();
        assert_eq!(listed["conversations"][0]["awaitingApproval"], json!(false));

        app.post(format!("{conversation_url}/approvals"))
            .acting_as(&admin)
            .json(Decisions::approve_all())
            .await
            .assert_status(409);

        // The next message continues the conversation, with the call answered as interrupted.
        studio_chat(
            &app,
            &admin,
            json!({ "conversationId": conversation_id, "message": "Continue" }),
        )
        .await;
        fake.assert_prompted_times(2);
        let shown = app.get(&conversation_url).acting_as(&admin).await.json();
        let roles: Vec<&str> = shown["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["user", "assistant", "tool", "user", "assistant"]);
        assert!(shown["messages"][2]["payload"].to_string().contains("interrupted"));

        let state = laravel::resolve::<AppState>().await?;
        assert!(state.content_store.load().entry(ARTICLE_DRAFT_ID).is_some());
        Ok(())
    })
    .await
}

// ============================================================================
// Wave 1 Fixer B Regression Suite (Diagnostics RBAC, Blueprint 403/404 Oracle,
// Navigation Backlink RBAC, Multi-Collection FTS5 Scoping, Approval-Gate
// Site/ID Parity, Review Deduplication, Task Budget & Bare All-Reject)
// ============================================================================

#[laravel::test]
async fn wave1_fixer_b_rbac_diagnostics_blueprint_oracle_backlinks_and_fts_scoping()
-> laravel::Result<()> {
    let dir = build_studio_workspace();
    let root = dir.path();

    // Add a second allowed collection (`notes`) so multi-collection RBAC (`allowed.len() == 2`)
    // is exercised against SQLite FTS5 `search_scoped` while 60 higher-ranked `pages` entries
    // try to starve the result set.
    fs::create_dir_all(root.join("blueprints/collections/notes")).unwrap();
    fs::create_dir_all(root.join("content/collections/notes/en")).unwrap();
    fs::write(
        root.join("blueprints/collections/notes/note.yaml"),
        "handle: note\nnamespace: collections/notes\ntitle: Note\nsections:\n  main:\n    display: Content\n    placement: main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n",
    )
    .unwrap();
    fs::write(
        root.join("content/collections/notes/collection.yaml"),
        "title: Notes\nroute: /notes/{slug}\ndefault_blueprint: collections/notes/note\n",
    )
    .unwrap();
    fs::write(
        root.join("content/collections/notes/en/short-note.md"),
        "---\nid: 01JW5NOTE00000000000000001\nblueprint: collections/notes/note\nsite: en\nslug: short-note\nstatus: draft\ntitle: Unrelated Short Note\n---\nNothing matching here.\n",
    )
    .unwrap();

    // Seed 60 `pages` entries packed with the keyword `nebula` so naive global LIMIT 50 would
    // starve the single `articles` entry mentioning `nebula`!
    for i in 0..60 {
        fs::write(
            root.join(format!("content/collections/pages/en/nebula-page-{i:02}.md")),
            format!(
                "---\nid: 01JW5NEBPAG000000000000{i:03}\nblueprint: collections/pages/page\nsite: en\nslug: nebula-page-{i:02}\nstatus: published\npublished_at: 2026-12-01T10:00:00Z\ntitle: Nebula Nebula Nebula Page {i:02}\n---\nNebula nebula nebula restricted page {i:02}.\n"
            ),
        )
        .unwrap();
    }
    fs::write(
        root.join("content/collections/articles/en/nebula-article.md"),
        "---\nid: 01JW5NEBART000000000000001\nblueprint: collections/articles/article\nsite: en\nslug: nebula-article\nstatus: draft\ntitle: Field Report on Nebula\n---\nA single mention of nebula in articles.\n",
    )
    .unwrap();

    // Seed an invalid entry in restricted `pages` AND a broken navigation tree in
    // `content/trees/navigations/en/main.yaml` (pointing to a missing entry ID) to verify
    // `filter_diagnostics_for_session` RBAC isolation!
    fs::write(
        root.join("content/collections/pages/en/broken-page.md"),
        "---\nid: 01JW5BRKPAG000000000000001\nblueprint: collections/pages/page\nsite: en\nslug: broken-page\nstatus: draft\n---\nMissing required title field in restricted pages.\n",
    )
    .unwrap();
    fs::write(
        root.join("content/trees/navigations/en/main.yaml"),
        format!(
            "title: Main Navigation\ntree:\n  - id: nav_1\n    title: Winter Draft Link\n    entry_id: {ARTICLE_DRAFT_ID}\n  - id: nav_broken\n    title: Missing Target\n    entry_id: 01JW5MISSINGENTRY000000000\n"
        ),
    )
    .unwrap();

    let app = studio_app(root, &[]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();

        // User A: ONLY `blueprints.manage` (no collection, navigation, or settings access).
        let bp_manager = create_user_with_permissions(
            "Blueprint Manager",
            "bp-mgr@fieldnotes.dev",
            "bp_only",
            json!(["blueprints.manage"]),
        )
        .await?;

        // User B: `entries.view:articles` + `entries.view:notes` (NO `pages`, NO `navigations.view`).
        let articles_notes_reader = create_user_with_permissions(
            "Articles Reader",
            "art-notes@fieldnotes.dev",
            "art_notes_reader",
            json!(["entries.view:articles", "entries.view:notes"]),
        )
        .await?;

        // User C: `entries.view:articles` + `navigations.view:main`.
        let nav_reader = create_user_with_permissions(
            "Nav Reader",
            "nav-reader@fieldnotes.dev",
            "nav_reader",
            json!(["entries.view:articles", "navigations.view:main"]),
        )
        .await?;

        // 1. [P0 #2] `blueprints.manage` user running `validate_project` MUST NOT see
        //    `content/collections/pages/*` or `content/trees/navigations/*` diagnostics!
        let _fake_bp = StokeEditorialAgent::fake()
            .script([
                Reply::call("validate_project", json!({ "scope": "all" })),
                Reply::text("Checked."),
            ])
            .prevent_stray_prompts();
        let (bp_events, _) =
            studio_chat(&app, &bp_manager, json!({ "message": "Validate project" })).await;
        let bp_val = &tool_results(&bp_events)[0]["output"]["value"];
        let bp_files: Vec<&str> = bp_val["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["file"].as_str())
            .collect();
        assert!(
            !bp_files.iter().any(|f| f.starts_with("content/collections/pages/")),
            "blueprints.manage must NOT leak restricted collection content diagnostics: {bp_files:?}"
        );
        assert!(
            !bp_files
                .iter()
                .any(|f| f.starts_with("content/trees/navigations/")),
            "blueprints.manage must NOT leak navigation tree diagnostics: {bp_files:?}"
        );

        // User C (with `navigations.view:main`) DOES see `content/trees/navigations/en/main.yaml`
        // AND sees `navigation:en/main` in `get_entry` backlinks.
        let _fake_nav = StokeEditorialAgent::fake()
            .script([
                Reply::call("validate_project", json!({ "scope": "all" })),
                Reply::call("get_entry", json!({ "id": ARTICLE_DRAFT_ID })),
                Reply::text("Done."),
            ])
            .prevent_stray_prompts();
        let (nav_events, _) = studio_chat(
            &app,
            &nav_reader,
            json!({ "message": "Validate and inspect draft" }),
        )
        .await;
        let nav_results = tool_results(&nav_events);
        let nav_diag_files: Vec<&str> = nav_results[0]["output"]["value"]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["file"].as_str())
            .collect();
        assert!(
            nav_diag_files
                .iter()
                .any(|f| f.contains("content/trees/navigations/en/main.yaml")),
            "user with navigations.view:main should see nav diagnostics: {nav_diag_files:?}"
        );
        let nav_backlinks: Vec<&str> = nav_results[1]["output"]["value"]["backlinks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(
            nav_backlinks.contains(&"navigation:en/main"),
            "user with navigations.view:main should see navigation backlink: {nav_backlinks:?}"
        );

        // 2. [P2 #13.8, #13.10 & P1 #5] Articles+Notes reader:
        //    - `get_blueprint` on BOTH existing & non-existent `collections/pages/*` returns 403
        //      (zero 403-vs-404 oracle!).
        //    - `get_entry` hides `navigation:en/main` backlink (no `navigations.view`).
        //    - `search_content` (`mode: "keyword"`, `limit: 5`, across 2 allowed collections)
        //      pushes collection RBAC into SQLite FTS5 `search_scoped` and finds `nebula-article`
        //      despite 60 higher-ranked `pages` hits!
        let _fake_reader = StokeEditorialAgent::fake()
            .script([
                Reply::call("get_blueprint", json!({ "key": "collections/pages/page" })),
                Reply::call(
                    "get_blueprint",
                    json!({ "key": "collections/pages/nonexistent-secret" }),
                ),
                Reply::call("get_entry", json!({ "id": ARTICLE_DRAFT_ID })),
                Reply::call(
                    "search_content",
                    json!({ "query": "nebula", "mode": "keyword", "limit": 5 }),
                ),
                Reply::text("Checked reader tools."),
            ])
            .prevent_stray_prompts();
        let (reader_events, _) = studio_chat(
            &app,
            &articles_notes_reader,
            json!({ "message": "Check blueprints, entry, and search nebula" }),
        )
        .await;
        let reader_results = tool_results(&reader_events);
        assert_eq!(reader_results[0]["failed"], json!(true));
        assert!(
            reader_results[0]["output"]["value"]
                .as_str()
                .unwrap_or_default()
                .contains("Permission denied"),
            "existing restricted blueprint must fail with Permission denied: {}",
            reader_results[0]
        );
        assert_eq!(reader_results[1]["failed"], json!(true));
        assert!(
            reader_results[1]["output"]["value"]
                .as_str()
                .unwrap_or_default()
                .contains("Permission denied"),
            "non-existent restricted blueprint must ALSO fail with Permission denied (no 403/404 oracle): {}",
            reader_results[1]
        );

        let reader_backlinks: Vec<&str> = reader_results[2]["output"]["value"]["backlinks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(
            !reader_backlinks.contains(&"navigation:en/main"),
            "navigation backlink must be hidden without navigations.view: {reader_backlinks:?}"
        );

        let hits = reader_results[3]["output"]["value"]["hits"]
            .as_array()
            .expect("search hits");
        assert!(
            hits.iter()
                .any(|h| h["entry_id"] == "01JW5NEBART000000000000001"),
            "multi-collection FTS5 search_scoped must not be starved by 60 restricted pages hits: {hits:?}"
        );
        assert!(
            hits.iter().all(|h| h["collection"] != "pages"),
            "restricted pages hits must never leak: {hits:?}"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave1_fixer_b_approval_gate_parity_and_review_dedup() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[("STOKE_AI_DRAFT_ONLY_POLICY", "false")]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create_admin_user("Parity Admin", "parity@fieldnotes.dev").await?;
        let state = laravel::resolve::<AppState>().await?;

        // 1. [P0 #3] Stale/unconfigured `active_site` in EditorSession MUST still trigger approval
        //    when `site` is omitted and `slug` matches a published entry in the default site (`en`).
        let stale_session = EditorSession {
            user_id: admin.id,
            is_super_admin: true,
            roles: Vec::new(),
            active_site: "removed_site".to_owned(),
            draft_only_policy: false,
        };
        let stale_agent =
            StokeEditorialAgent::for_editor(Arc::new((*state).clone()), stale_session);
        let _fake_stale = StokeEditorialAgent::fake()
            .script([Reply::call(
                "upsert_entry_draft",
                json!({
                    "collection": "articles",
                    "slug": "published-guide",
                    "data": { "title": "Attempted Bypass" }
                }),
            )])
            .prevent_stray_prompts();
        let stale_resp = stale_agent
            .prompt("Update published guide without site")
            .await?;
        assert!(
            stale_resp.is_awaiting_approval(),
            "stale active_site must resolve via effective_site_handle and require approval for published entry"
        );

        // 2. [P0 #3] Explicit unknown `id` with a published `slug` must NOT fall back to slug lookup
        //    and mutate the published entry!
        let normal_session = EditorSession {
            user_id: admin.id,
            is_super_admin: true,
            roles: Vec::new(),
            active_site: "en".to_owned(),
            draft_only_policy: false,
        };
        let normal_agent =
            StokeEditorialAgent::for_editor(Arc::new((*state).clone()), normal_session);
        let _fake_id = StokeEditorialAgent::fake()
            .script([
                Reply::call(
                    "upsert_entry_draft",
                    json!({
                        "collection": "articles",
                        "id": "01JW5UNKNOWNID000000000000",
                        "slug": "published-guide",
                        "data": { "title": "Hijack Attempt" }
                    }),
                ),
                Reply::text("Done."),
            ])
            .prevent_stray_prompts();
        let id_resp = normal_agent
            .prompt("Try explicit unknown ID with published slug")
            .await?;
        assert!(!id_resp.is_awaiting_approval());
        let pub_after = state
            .content_store
            .load()
            .entry(ARTICLE_PUB_ID)
            .expect("published guide intact")
            .clone();
        assert_eq!(
            pub_after.data.get("title"),
            Some(&FieldValue::String("Published Flat-File Guide".to_owned())),
            "published entry must never be mutated via explicit-ID slug fallback"
        );

        // 3. [P1 #4] Repeated policy-downgraded writes under `draft_only_policy` update the
        //    existing open `in_review` `EditorialReview` in place, preserve its pre-AI
        //    `base_etag`/`base_revision_id`, and skip inserting a Revision on a no-op save.
        let original_draft_etag = state
            .content_store
            .load()
            .entry(ARTICLE_DRAFT_ID)
            .expect("draft")
            .content_hash
            .clone();
        let draft_only_session = EditorSession {
            user_id: admin.id,
            is_super_admin: true,
            roles: Vec::new(),
            active_site: "en".to_owned(),
            draft_only_policy: true,
        };

        // First downgraded write on ARTICLE_DRAFT_ID (approve the write tool call).
        let agent1 =
            StokeEditorialAgent::for_editor(Arc::new((*state).clone()), draft_only_session.clone());
        let _f1 = StokeEditorialAgent::fake()
            .script([Reply::call(
                "upsert_entry_draft",
                json!({
                    "collection": "articles",
                    "id": ARTICLE_DRAFT_ID,
                    "slug": "winter-draft",
                    "status": "published",
                    "data": { "title": "Winter Draft v1" },
                    "commit_message": "First downgraded revision"
                }),
            )])
            .script([Reply::text("Saved v1.")])
            .prevent_stray_prompts();
        let paused1 = agent1.clone().prompt("Publish v1").await?;
        assert!(paused1.is_awaiting_approval());
        let _done1 = agent1
            .resume_approvals(paused1.messages, Decisions::approve_all())
            .await?;

        let reviews_after_1 = EditorialReview::query()
            .filter(EditorialReview::entry_id.eq(ARTICLE_DRAFT_ID))
            .filter(EditorialReview::status.eq("in_review"))
            .get()
            .await?;
        assert_eq!(reviews_after_1.len(), 1);
        let original_review_id = reviews_after_1[0].id;
        let original_base_rev = reviews_after_1[0].base_revision_id;
        assert_eq!(
            reviews_after_1[0].base_etag.as_deref(),
            Some(original_draft_etag.as_str())
        );
        assert!(original_base_rev.is_some());

        // Second downgraded write with new content -> updates SAME open review in place!
        let agent2 =
            StokeEditorialAgent::for_editor(Arc::new((*state).clone()), draft_only_session.clone());
        let _f2 = StokeEditorialAgent::fake()
            .script([Reply::call(
                "upsert_entry_draft",
                json!({
                    "collection": "articles",
                    "id": ARTICLE_DRAFT_ID,
                    "slug": "winter-draft",
                    "status": "published",
                    "data": { "title": "Winter Draft v2" },
                    "commit_message": "Second downgraded revision"
                }),
            )])
            .script([Reply::text("Saved v2.")])
            .prevent_stray_prompts();
        let paused2 = agent2.clone().prompt("Publish v2").await?;
        assert!(paused2.is_awaiting_approval());
        let _done2 = agent2
            .resume_approvals(paused2.messages, Decisions::approve_all())
            .await?;

        let reviews_after_2 = EditorialReview::query()
            .filter(EditorialReview::entry_id.eq(ARTICLE_DRAFT_ID))
            .filter(EditorialReview::status.eq("in_review"))
            .get()
            .await?;
        assert_eq!(
            reviews_after_2.len(),
            1,
            "repeated downgraded write must NOT create a duplicate open EditorialReview"
        );
        assert_eq!(reviews_after_2[0].id, original_review_id);
        assert_eq!(
            reviews_after_2[0].notes.as_deref(),
            Some("Second downgraded revision")
        );
        assert_eq!(
            reviews_after_2[0].base_etag.as_deref(),
            Some(original_draft_etag.as_str()),
            "original pre-AI base_etag must be preserved"
        );
        assert_eq!(
            reviews_after_2[0].base_revision_id, original_base_rev,
            "original pre-AI base_revision_id must be preserved"
        );

        let rev_count_before_noop = Revision::query()
            .filter(Revision::entry_id.eq(ARTICLE_DRAFT_ID))
            .count()
            .await?;

        // Third write with identical content (no-op save) -> skips inserting a new Revision!
        let agent3 =
            StokeEditorialAgent::for_editor(Arc::new((*state).clone()), draft_only_session);
        let _f3 = StokeEditorialAgent::fake()
            .script([Reply::call(
                "upsert_entry_draft",
                json!({
                    "collection": "articles",
                    "id": ARTICLE_DRAFT_ID,
                    "slug": "winter-draft",
                    "status": "published",
                    "data": { "title": "Winter Draft v2" },
                    "commit_message": "No-op save"
                }),
            )])
            .script([Reply::text("No-op done.")])
            .prevent_stray_prompts();
        let paused3 = agent3.clone().prompt("Publish v2 again").await?;
        assert!(paused3.is_awaiting_approval());
        let _done3 = agent3
            .resume_approvals(paused3.messages, Decisions::approve_all())
            .await?;

        let rev_count_after_noop = Revision::query()
            .filter(Revision::entry_id.eq(ARTICLE_DRAFT_ID))
            .count()
            .await?;
        assert_eq!(
            rev_count_after_noop, rev_count_before_noop,
            "no-op save must not insert a redundant Revision row"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave1_fixer_b_editorial_task_budget_exhausted_and_bare_all_reject() -> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(dir.path(), &[("STOKE_AI_DAILY_TOKEN_BUDGET", "100")]);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create_admin_user("Budget Admin", "budget-task@fieldnotes.dev").await?;

        // 1. Bare all-reject resumption succeeds even after daily token budget is exhausted!
        let task_reject = "task_bare_reject_01".to_owned();
        let reject_token = ai_editorial_task_token(&task_reject);
        let _fake_reject = StokeEditorialAgent::fake()
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_DRAFT_ID, "force": true }),
            )])
            .prevent_stray_prompts();

        let wf_reject = app
            .workflow(AiEditorialTaskWorkflow {
                task_id: task_reject.clone(),
                user_id: admin.id,
                active_site: "en".to_owned(),
                prompt: "Delete winter draft.".to_owned(),
            })
            .await;
        wf_reject.assert_waiting_for(&reject_token);

        // Exhaust the workspace daily token budget while the task is paused.
        record_daily_token_usage(100).await?;

        // Resuming with bare all-reject (reason: None) makes zero LLM calls and completes cleanly!
        let bare_reject_all = Decisions {
            by_id: BTreeMap::new(),
            fallback: Some(Decision::Reject { reason: None }),
        };
        let wf_reject_done = wf_reject.resume(reject_token, bare_reject_all).await;
        wf_reject_done.assert_completed();
        let reject_outcome: AiEditorialTaskOutcome = wf_reject_done
            .info()
            .expect("reject run info")
            .output()?
            .expect("reject outcome");
        assert_eq!(reject_outcome.status, "completed");

        // 2. Starting a new task when budget is ALREADY exhausted finishes cleanly with
        //    `status: "budget_exhausted"` (NOT failed!).
        let task_budget = "task_budget_pre0_01".to_owned();
        let _fake_unused = StokeEditorialAgent::fake().prevent_stray_prompts();
        let wf_budget = app
            .workflow(AiEditorialTaskWorkflow {
                task_id: task_budget.clone(),
                user_id: admin.id,
                active_site: "en".to_owned(),
                prompt: "Draft a new post.".to_owned(),
            })
            .await;
        wf_budget.assert_completed();
        let budget_outcome: AiEditorialTaskOutcome = wf_budget
            .info()
            .expect("budget run info")
            .output()?
            .expect("budget outcome");
        assert_eq!(budget_outcome.status, "budget_exhausted");
        let show = app
            .get(format!("/cp/api/ai/tasks/{task_budget}"))
            .acting_as(&admin)
            .await;
        show.assert_ok();
        assert_eq!(show.json()["taskStatus"], "budget_exhausted");
        assert_eq!(show.json()["outcome"]["status"], "budget_exhausted");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave2_fixer3_stream_guard_live_provider_delete_oracle_and_proposal_cleanup()
-> laravel::Result<()> {
    let dir = build_studio_workspace();
    let root = dir.path();
    let base_cfg = fs::read_to_string(root.join("config/stoke.yaml")).unwrap();
    fs::write(
        root.join("config/stoke.yaml"),
        format!("{base_cfg}\nai:\n  enabled: true\n  provider: openai\n  draft_only_policy: false\n"),
    )
    .unwrap();
    // Omit `STOKE_AI_PROVIDER` from env so live `config/stoke.yaml` provider updates take effect.
    let app = app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("WORKFLOW_STORE", "database"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-studio-app"),
            ("REVERB_APP_KEY", TEST_REVERB_APP_KEY),
            ("REVERB_APP_SECRET", TEST_REVERB_APP_SECRET),
            ("REVERB_HOST", "127.0.0.1"),
            ("REVERB_PORT", "8080"),
            ("REVERB_SCHEME", "http"),
            ("OPENAI_API_KEY", "sk-test-fake-studio-key"),
            ("ANTHROPIC_API_KEY", "sk-ant-studio-w2f3"),
            ("GEMINI_API_KEY", "AIzaSyStudioW2F3Key12345678901234"),
            ("STOKE_AI_RATE_LIMIT_RPM", "120"),
        ])
        .refresh_database()
        .create();

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let state = laravel::resolve::<AppState>().await?;
        let admin = create_admin_user("Wave2 Studio Admin", "w2-admin@fieldnotes.dev").await?;

        // 1. `StokeEditorialAgent::with_stream_guard` keeps an opaque guard alive across clones
        //    and releases it once every clone (including spawned stream execution) exits.
        struct DropFlag(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let guard: Arc<dyn std::any::Any + Send + Sync> = Arc::new(DropFlag(Arc::clone(&dropped)));
        let admin_session = EditorSession {
            user_id: admin.id,
            is_super_admin: true,
            roles: Vec::new(),
            active_site: "en".to_owned(),
            draft_only_policy: false,
        };
        let guarded_agent = StokeEditorialAgent::for_editor(
            Arc::new((*state).clone()),
            admin_session.clone(),
        )
        .with_stream_guard(guard);
        let cloned_guard_holder = guarded_agent.clone();
        drop(guarded_agent);
        assert!(
            !dropped.load(std::sync::atomic::Ordering::SeqCst),
            "stream_guard must stay alive while clones exist"
        );
        drop(cloned_guard_holder);
        assert!(
            dropped.load(std::sync::atomic::Ordering::SeqCst),
            "stream_guard must drop once the last agent clone exits"
        );

        // 2. Live workspace `ai.provider` & `ai.fallback_providers` are honored on
        //    `StokeEditorialAgent::options()` AND on delegated `seo_assistant` / `translator`
        //    sub-agents without rebooting!
        fs::write(
            root.join("config/stoke.yaml"),
            format!(
                "{base_cfg}\nai:\n  enabled: true\n  provider: anthropic\n  fallback_providers:\n    - gemini\n  draft_only_policy: false\n"
            ),
        )
        .unwrap();
        state
            .content_store
            .reload_full()
            .await
            .expect("reload live studio provider");

        let live_agent = StokeEditorialAgent::for_editor(
            Arc::new((*state).clone()),
            admin_session.clone(),
        );
        let live_opts = live_agent.options();
        assert!(
            live_opts.provider.is_some(),
            "AgentOptions.provider must be populated from live workspace config"
        );
        assert_eq!(
            live_opts.fallbacks.len(),
            1,
            "AgentOptions.fallbacks must include live workspace fallback_providers"
        );

        let ed_fake = StokeEditorialAgent::fake()
            .script([
                Reply::calls(vec![
                    (
                        "seo_assistant".to_owned(),
                        json!({ "prompt": "SEO for Published Flat-File Guide" }),
                    ),
                    (
                        "translator".to_owned(),
                        json!({ "prompt": "Translate guide title to French" }),
                    ),
                ]),
                Reply::text("Done with live provider."),
            ])
            .prevent_stray_prompts();
        let seo_fake = SeoAssistantAgent::fake()
            .reply(GeneratedSeoMeta {
                seo_title: "Flat-File CMS Guide | Fieldnotes".to_owned(),
                seo_description:
                    "Complete flat-file architecture guide for editors using deterministic Markdown stores."
                        .to_owned(),
                excerpt: "Deterministic flat-file architecture guide.".to_owned(),
                suggested_keywords: vec!["flat-file".to_owned()],
            })
            .prevent_stray_prompts();
        let tr_fake = TranslatorAgent::fake()
            .reply(TranslatedEntryPatch {
                title: Some("Guide Fichiers Plats".to_owned()),
                slug: Some("guide-fichiers-plats".to_owned()),
                fields: BTreeMap::from([("title".to_owned(), json!("Guide Fichiers Plats"))]),
                body_markdown: Some("Contenu traduit.".to_owned()),
                translator_notes: None,
            })
            .prevent_stray_prompts();

        let _res = live_agent.prompt("Delegate SEO and translation.").await?;
        assert_eq!(ed_fake.recorded()[0].provider, "anthropic");
        assert_eq!(
            seo_fake.recorded()[0].provider, "anthropic",
            "delegated seo_assistant must inherit live workspace ai.provider"
        );
        assert_eq!(
            tr_fake.recorded()[0].provider, "anthropic",
            "delegated translator must inherit live workspace ai.provider"
        );
        drop(ed_fake);
        drop(seo_fake);
        drop(tr_fake);

        // 3. `delete_entry` non-enumeration & restricted collection non-leak:
        //    Caller has `entries.view:articles` + `entries.delete:articles` (NO `pages` access).
        let articles_deleter = create_user_with_permissions(
            "Articles Deleter",
            "articles-del@fieldnotes.dev",
            "articles_deleter",
            json!(["entries.view:articles", "entries.delete:articles"]),
        )
        .await?;
        let deleter_roles = articles_deleter.roles().get().await?;
        let deleter_session = EditorSession {
            user_id: articles_deleter.id,
            is_super_admin: false,
            roles: deleter_roles,
            active_site: "en".to_owned(),
            draft_only_policy: false,
        };
        let deleter_agent = StokeEditorialAgent::for_editor(
            Arc::new((*state).clone()),
            deleter_session,
        );

        let hidden_call = ToolCall {
            id: "call_hidden".to_owned(),
            name: "delete_entry".to_owned(),
            arguments: json!({ "id": PAGE_PUB_ID }),
            result_id: None,
        };
        let missing_call = ToolCall {
            id: "call_missing".to_owned(),
            name: "delete_entry".to_owned(),
            arguments: json!({ "id": "01NONEXISTENT0000000000000" }),
            result_id: None,
        };
        let hidden_reason = deleter_agent
            .approval_reason_for_call(&hidden_call)
            .expect("unreadable existing entry must pause identically to non-existent entry");
        let missing_reason = deleter_agent
            .approval_reason_for_call(&missing_call)
            .expect("missing entry pauses for caller with delete access");
        assert_eq!(
            hidden_reason,
            format!("Deleting entry '{PAGE_PUB_ID}' requires explicit approval."),
            "approval reason must not leak collection handle, title, or backlink count"
        );
        assert_eq!(
            missing_reason,
            "Deleting entry '01NONEXISTENT0000000000000' requires explicit approval."
        );
        assert!(!hidden_reason.contains("pages"));
        assert!(!hidden_reason.contains("Confidential"));

        // Executing `delete_entry` on the restricted `pages` entry returns generic 403 without
        // revealing the restricted collection handle `'pages'`.
        let del_fake = StokeEditorialAgent::fake()
            .script([Reply::call("delete_entry", json!({ "id": PAGE_PUB_ID }))])
            .script([Reply::text("Handled denied delete.")])
            .prevent_stray_prompts();
        let paused_hidden = deleter_agent
            .clone()
            .prompt("Delete hidden page")
            .await?;
        assert!(paused_hidden.is_awaiting_approval());
        let resumed_hidden = deleter_agent
            .resume_approvals(paused_hidden.messages, Decisions::approve_all())
            .await?;
        drop(del_fake);
        let denied_tool_result = resumed_hidden
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .find_map(|part| match part {
                ContentPart::ToolResult(r) if r.name == "delete_entry" => Some(r),
                _ => None,
            })
            .expect("delete_entry tool result in resumed messages");
        assert!(denied_tool_result.failed);
        let err_text = serde_json::to_string(&denied_tool_result.output)?;
        assert!(
            err_text.contains("you do not have permission to delete this entry"),
            "expected generic forbidden error, got: {err_text}"
        );
        assert!(
            !err_text.contains("pages"),
            "error must NOT leak restricted collection name 'pages': {err_text}"
        );

        // 4. `delete_entry` rejects pending `seo_metadata` `ai_proposals` for the deleted entry!
        let proposal = create!(app::models::AiProposal {
            kind: "seo_metadata",
            target_key: ARTICLE_DRAFT_ID,
            collection: Some("articles".to_owned()),
            site: Some("en".to_owned()),
            status: "pending",
            payload_json: json!({ "seo_title": "Draft SEO" }).to_string(),
            requested_by_user_id: Some(admin.id),
        })
        .await?;

        let del_admin_fake = StokeEditorialAgent::fake()
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_DRAFT_ID, "force": true }),
            )])
            .script([Reply::text("Deleted draft.")])
            .prevent_stray_prompts();
        let admin_agent = StokeEditorialAgent::for_editor(
            Arc::new((*state).clone()),
            admin_session,
        );
        let paused_del = admin_agent.clone().prompt("Delete winter draft").await?;
        assert!(paused_del.is_awaiting_approval());
        let _done_del = admin_agent
            .resume_approvals(paused_del.messages, Decisions::approve_all())
            .await?;
        drop(del_admin_fake);

        let updated_proposal = app::models::AiProposal::find(proposal.id)
            .await?
            .expect("proposal row");
        assert_eq!(
            updated_proposal.status, "rejected",
            "deleting an entry via AI tool must reject its pending seo_metadata proposals"
        );
        assert!(updated_proposal.decided_at.is_some());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave2_studio_rbac_budget_bare_reject_concurrent_decide_and_pagination()
-> laravel::Result<()> {
    let dir = build_studio_workspace();
    let app = studio_app(
        dir.path(),
        &[("STOKE_AI_DAILY_TOKEN_BUDGET", "5000")],
    );

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create_admin_user("Wave2 Studio Admin", "w2-studio-admin@fieldnotes.dev").await?;

        // 1. Zero-permission CP user gets 403 `forbidden` on chat, approvals, and start_task.
        let stripped_user = create!(User {
            name: "Stripped Account",
            email: "stripped-w2@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;

        let zero_chat = app
            .post("/cp/api/ai/chat")
            .acting_as(&stripped_user)
            .json(json!({ "message": "Hello world" }))
            .await;
        zero_chat.assert_forbidden();
        assert_eq!(zero_chat.json()["error"], "forbidden");

        let zero_task = app
            .post("/cp/api/ai/tasks")
            .acting_as(&stripped_user)
            .json(json!({ "prompt": "Start task" }))
            .await;
        zero_task.assert_forbidden();
        assert_eq!(zero_task.json()["error"], "forbidden");

        let zero_approvals = app
            .post("/cp/api/ai/conversations/01JW2FAKECONV0000000000001/approvals")
            .acting_as(&stripped_user)
            .json(Decisions::approve_all())
            .await;
        zero_approvals.assert_forbidden();
        assert_eq!(zero_approvals.json()["error"], "forbidden");

        // 2. Huge `list_conversations?page=...` returns 200 OK empty list instead of SQL OFFSET 500.
        let huge_page = app
            .get("/cp/api/ai/conversations?page=999999999999999999")
            .acting_as(&admin)
            .await;
        huge_page.assert_ok();
        let huge_json: Value = huge_page.json();
        assert_eq!(huge_json["ok"], true);
        assert_eq!(huge_json["conversations"].as_array().unwrap().len(), 0);
        assert_eq!(huge_json["pagination"]["page"], 100_000);

        let overflow_page = app
            .get("/cp/api/ai/conversations?page=99999999999999999999999999")
            .acting_as(&admin)
            .await;
        overflow_page.assert_ok();
        assert_eq!(
            overflow_page.json()["conversations"].as_array().unwrap().len(),
            0
        );

        // 3. Bare reject-all succeeds over HTTP on BOTH `resume_approvals` AND `decide_task`
        //    even after the workspace daily token budget is completely exhausted!
        //    (a) Pause a chat conversation on a destructive tool call while budget is available.
        let chat_fake = StokeEditorialAgent::fake()
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_DRAFT_ID, "force": true }),
            )])
            .prevent_stray_prompts();
        let chat_res = app
            .post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "message": "Delete winter draft" }))
            .await;
        chat_res.assert_ok();
        let chat_events = parse_sse_events(&chat_res.text());
        let pause_evt = chat_events
            .iter()
            .find(|(n, _)| n == "tool_approval_request")
            .expect("chat must pause for delete_entry approval");
        let chat_call_id = pause_evt.1["pending_approvals"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let conv_id = app
            .get("/cp/api/ai/conversations")
            .acting_as(&admin)
            .await
            .json()["conversations"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        drop(chat_fake);

        //    (b) Pause a durable `AiEditorialTaskWorkflow` on a destructive tool call while budget
        //        is still available.
        let budget_task_id = "01JW2BUDGETREJECT000000001".to_owned();
        let task_fake = StokeEditorialAgent::fake()
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_DRAFT_ID, "force": true }),
            )])
            .prevent_stray_prompts();
        let task_run = app
            .workflow(AiEditorialTaskWorkflow {
                task_id: budget_task_id.clone(),
                user_id: admin.id,
                active_site: "en".to_owned(),
                prompt: "Delete winter draft via task".to_owned(),
            })
            .await;
        task_run.assert_waiting_for(ai_editorial_task_token(&budget_task_id));
        drop(task_fake);

        let task_info: Value = app
            .get(format!("/cp/api/ai/tasks/{budget_task_id}"))
            .acting_as(&admin)
            .await
            .json();
        let task_call_id = task_info["pendingCallIds"][0].as_str().unwrap().to_owned();

        //    (c) Exhaust the daily workspace token budget completely.
        record_daily_token_usage(5_000).await?;

        //    Approve still fails with 429 `ai_budget_exhausted` (and does NOT consume the approval).
        let approve_blocked = app
            .post(format!("/cp/api/ai/conversations/{conv_id}/approvals"))
            .acting_as(&admin)
            .json(Decisions::approve(&chat_call_id))
            .await;
        approve_blocked.assert_status(429);
        assert_eq!(approve_blocked.json()["error"], "ai_budget_exhausted");

        let task_approve_blocked = app
            .post(format!("/cp/api/ai/tasks/{budget_task_id}/decide"))
            .acting_as(&admin)
            .json(Decisions::approve(&task_call_id))
            .await;
        task_approve_blocked.assert_status(429);
        assert_eq!(task_approve_blocked.json()["error"], "ai_budget_exhausted");

        //    Bare reject-all (`reason: None`) succeeds over HTTP on conversation approvals!
        let bare_reject_chat_fake = StokeEditorialAgent::fake().prevent_stray_prompts();
        let bare_chat_reject = app
            .post(format!("/cp/api/ai/conversations/{conv_id}/approvals"))
            .acting_as(&admin)
            .json(Decisions {
                by_id: BTreeMap::from([(chat_call_id.clone(), Decision::Reject { reason: None })]),
                fallback: None,
            })
            .await;
        bare_chat_reject.assert_ok();
        drop(bare_reject_chat_fake);

        //    Bare reject-all (`reason: None`) succeeds over HTTP on durable task decide!
        let bare_task_reject = app
            .post(format!("/cp/api/ai/tasks/{budget_task_id}/decide"))
            .acting_as(&admin)
            .json(Decisions {
                by_id: BTreeMap::from([(task_call_id.clone(), Decision::Reject { reason: None })]),
                fallback: None,
            })
            .await;
        bare_task_reject.assert_ok();
        assert_eq!(bare_task_reject.json()["resumed"], true);

        // 4. Concurrent `decide_task` returns `409 approval_mismatch` on the second racing call!
        app.travel(25.hours());
        let race_task_id = "01JW2CONCURRENTDECIDE00001".to_owned();
        let race_fake = StokeEditorialAgent::fake()
            .script([Reply::call(
                "delete_entry",
                json!({ "id": ARTICLE_DRAFT_ID, "force": true }),
            )])
            .prevent_stray_prompts();
        let race_run = app
            .workflow(AiEditorialTaskWorkflow {
                task_id: race_task_id.clone(),
                user_id: admin.id,
                active_site: "en".to_owned(),
                prompt: "Pause for concurrent decide race".to_owned(),
            })
            .await;
        race_run.assert_waiting_for(ai_editorial_task_token(&race_task_id));
        drop(race_fake);

        let race_info: Value = app
            .get(format!("/cp/api/ai/tasks/{race_task_id}"))
            .acting_as(&admin)
            .await
            .json();
        let race_call_id = race_info["pendingCallIds"][0].as_str().unwrap().to_owned();
        let reject_body = Decisions {
            by_id: BTreeMap::from([(race_call_id, Decision::Reject { reason: None })]),
            fallback: None,
        };

        let (resp_a, resp_b) = tokio::join!(
            app.post(format!("/cp/api/ai/tasks/{race_task_id}/decide"))
                .acting_as(&admin)
                .json(reject_body.clone()),
            app.post(format!("/cp/api/ai/tasks/{race_task_id}/decide"))
                .acting_as(&admin)
                .json(reject_body),
        );
        let mut statuses = [resp_a.status(), resp_b.status()];
        statuses.sort();
        assert_eq!(
            statuses,
            [200, 409],
            "concurrent decide_task must allow exactly one 200 and reject the racer with 409"
        );
        let conflict_resp = if resp_a.status() == 409 {
            resp_a
        } else {
            resp_b
        };
        assert_eq!(conflict_resp.json()["error"], "approval_mismatch");

        Ok(())
    })
    .await
}
