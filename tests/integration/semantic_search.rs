//! End-to-end integration tests for `R8.1` Wave 4 — Semantic & Hybrid (FTS5 + Vector RRF) Search:
//!
//! 1. Isolated CLI `stoke search:reindex --semantic` with incremental BLAKE3 `content_hash` skip,
//!    status-only SQL metadata sync without re-embedding, stale row pruning, and disabled-AI failure.
//! 2. SQLite packed little-endian `f32` cosine similarity ranking, strict dimension-match guard
//!    against mismatched/corrupted blobs, and pure-Rust Reciprocal Rank Fusion (`k = 60`).
//! 3. Public Content API (`GET /api/v1/content/search?mode=hybrid|semantic`): strict draft and
//!    future-dated scheduled isolation (even if SQL `entry_embeddings.status` is stale), XSS-safe
//!    snippets, zero `source_path` leakage, and graceful FTS5/keyword fallback when disabled.
//! 4. Control Panel Search (`GET /cp/api/search?mode=hybrid|semantic`): super-admin draft +
//!    semantic visibility, strict collection-scoped RBAC enforcement, and graceful FTS5 fallback.
//! 5. Streamable HTTP MCP `semantic_search` and `search_content(mode="keyword"|"semantic"|"hybrid")`:
//!    `AI_NOT_CONFIGURED` when disabled, `mcp:read` enforcement, published-only default vs.
//!    `include_drafts: true`, and RRF hybrid merge.
//! 6. Unique `ReindexEntryEmbeddingJob` (`queue = "ai"`, `tries = 3`, `unique_for = 5.minutes()`):
//!    `Option<JobId>` deduplication, upsert & delete execution, and `auto_index_on_save` store hook.

use std::fs;
use std::path::Path;

use app::console::SearchReindexReport;
use app::http::middleware::mcp_auth::generate_pat;
use app::models::{EntryEmbedding, McpToken, Role, User};
use app::services::semantic_search::{
    ReconcileSemanticEmbeddingsJob, ReindexEntryEmbeddingJob, pack_f32_le,
};
use app::state::AppState;
use laravel::Application;
use laravel::ai::{self, Embedding, RecordedEmbedding};
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use serde_json::{Value, json};
use stoke_core::schema::{EntryStatus, FieldValue};
use stoke_core::store::UpsertEntryInput;
use tempfile::TempDir;

const ID_HYBRID: &str = "01JW4ART000000000000000001";
const ID_SEMANTIC_ONLY: &str = "01JW4ART000000000000000002";
const ID_KEYWORD_ONLY: &str = "01JW4ART000000000000000003";
const ID_DRAFT: &str = "01JW4ART000000000000000004";
const ID_FUTURE: &str = "01JW4ART000000000000000005";
const ID_PAGE_ABOUT: &str = "01JW4PAG000000000000000001";

fn write_file(root: &Path, rel: &str, contents: &str) {
    let abs = root.join(rel);
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&abs, contents).expect("write fixture file");
}

/// Builds a normalized unit vector in `dims` dimensions aligned with `(a, b, c)` on axes `0..3`.
fn topic_vector(a: f32, b: f32, c: f32, dims: usize) -> Embedding {
    let mut vals = vec![0.0_f32; dims];
    let norm = (a * a + b * b + c * c).sqrt().max(1e-6);
    if dims >= 1 {
        vals[0] = a / norm;
    }
    if dims >= 2 {
        vals[1] = b / norm;
    }
    if dims >= 3 {
        vals[2] = c / norm;
    }
    Embedding::new(vals)
}

/// Deterministic topic-aware fake embedding function mapping photography/framing queries and
/// documents onto axis 0, Rust/storage concepts onto axis 1, and misc content onto axis 2.
fn deterministic_topic_embeddings(req: &RecordedEmbedding) -> Vec<Embedding> {
    let dims = req.dimensions.unwrap_or(1536) as usize;
    req.inputs
        .iter()
        .map(|input| {
            let lower = input.as_text().unwrap_or_default().to_ascii_lowercase();
            if lower.contains("secret draft photography") || lower.contains("future photography") {
                // Maximum alignment (1.0) on axis 0 so any draft/future leak would immediately win rank #1.
                topic_vector(1.0, 0.0, 0.0, dims)
            } else if lower.contains("composing responsive imagery") {
                // Very high alignment on axis 0 (pure semantic match, zero "focal" keyword).
                topic_vector(0.98, 0.20, 0.0, dims)
            } else if lower.contains("framing photographs around subjects") {
                // Photography semantic query aligned directly on axis 0.
                topic_vector(1.0, 0.0, 0.0, dims)
            } else if lower.contains("studio photography guide") {
                // Pages collection entry strongly aligned on axis 0.
                topic_vector(0.92, 0.39, 0.0, dims)
            } else if lower.contains("focal") && lower.contains("framing") {
                // Matches BOTH keyword "focal" AND photography semantic axis 0.
                topic_vector(0.86, 0.51, 0.0, dims)
            } else if lower.contains("focal") && lower.contains("borrow checker") {
                // Keyword-only "focal" entry, semantically Rust-oriented (axis 1).
                topic_vector(0.05, 0.998, 0.0, dims)
            } else if lower.contains("focal") || lower.contains("crop") || lower.contains("photo") {
                // Photography/focal search query aligned on axis 0.
                topic_vector(1.0, 0.0, 0.0, dims)
            } else if lower.contains("rust") || lower.contains("borrow") {
                topic_vector(0.0, 1.0, 0.0, dims)
            } else {
                topic_vector(0.0, 0.0, 1.0, dims)
            }
        })
        .collect()
}

fn build_workspace(
    ai_enabled: bool,
    embeddings_enabled: bool,
    auto_index_on_save: bool,
) -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    write_file(
        root,
        "config/stoke.yaml",
        &format!(
            r##"
brand:
  name: Stoke Semantic Test
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
mcp:
  enabled: true
  http_path: /mcp
  allowed_origins:
    - http://localhost:8000
    - http://127.0.0.1:8000
  draft_only_policy: false
  rate_limit_rpm: 120
ai:
  enabled: {ai_enabled}
  provider: openai
  embeddings:
    enabled: {embeddings_enabled}
    dimensions: 1536
    cache_ttl_days: 30
    auto_index_on_save: {auto_index_on_save}
"##
        ),
    );

    write_file(
        root,
        "blueprints/collections/articles/article.yaml",
        r#"
handle: article
namespace: collections/articles
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: summary
        display: Summary
        type: textarea
"#,
    );

    write_file(
        root,
        "blueprints/collections/pages/page.yaml",
        r#"
handle: page
namespace: collections/pages
title: Page
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: summary
        display: Summary
        type: textarea
"#,
    );

    write_file(
        root,
        "content/collections/articles/collection.yaml",
        "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show.html\ndefault_blueprint: collections/articles/article\n",
    );

    write_file(
        root,
        "content/collections/pages/collection.yaml",
        "title: Pages\nroute: /{slug}\ntemplate: pages/show.html\ndefault_blueprint: collections/pages/page\n",
    );

    // 1. Published hybrid hit (matches BOTH keyword "focal" and photography semantics + XSS payload)
    write_file(
        root,
        "content/collections/articles/focal-framing-guide.md",
        &format!(
            "---\nid: {ID_HYBRID}\nblueprint: collections/articles/article\ntitle: Practical focal point guide\nslug: focal-framing-guide\nstatus: published\npublished_at: 2025-05-01T10:00:00Z\nsummary: Practical framing tips with <script>alert('xss')</script> safety.\n---\n\nSelecting the right focal coordinate keeps framing crisp across breakpoints.\n"
        ),
    );

    // 2. Published semantic-only hit (NO word "focal" anywhere, high photography vector score)
    write_file(
        root,
        "content/collections/articles/composing-responsive-imagery.md",
        &format!(
            "---\nid: {ID_SEMANTIC_ONLY}\nblueprint: collections/articles/article\ntitle: Composing responsive imagery\nslug: composing-responsive-imagery\nstatus: published\npublished_at: 2025-05-02T10:00:00Z\nsummary: Balancing visual subjects cleanly across mobile and desktop crops.\n---\n\nPhotography composition depends on preserving the subject across aspect ratios.\n"
        ),
    );

    // 3. Published keyword-only hit (contains "focal" in title, semantically Rust borrow checker)
    write_file(
        root,
        "content/collections/articles/focal-rust-checklist.md",
        &format!(
            "---\nid: {ID_KEYWORD_ONLY}\nblueprint: collections/articles/article\ntitle: Focal checklist for Rust lifetimes\nslug: focal-rust-checklist\nstatus: published\npublished_at: 2025-05-03T10:00:00Z\nsummary: Memory ownership and borrow checker verification notes.\n---\n\nThe Rust borrow checker prevents data races at compile time.\n"
        ),
    );

    // 4. Draft entry with maximum 1.0 photography alignment (must NEVER leak publicly!)
    write_file(
        root,
        "content/collections/articles/secret-draft-photography.md",
        &format!(
            "---\nid: {ID_DRAFT}\nblueprint: collections/articles/article\ntitle: Secret draft photography focal notes\nslug: secret-draft-photography\nstatus: draft\nsummary: Confidential editorial draft about photography.\n---\n\nSecret draft photography content that must stay private.\n"
        ),
    );

    // 5. Future-dated published entry (must NEVER leak publicly!)
    write_file(
        root,
        "content/collections/articles/future-photography.md",
        &format!(
            "---\nid: {ID_FUTURE}\nblueprint: collections/articles/article\ntitle: Future photography focal release\nslug: future-photography\nstatus: published\npublished_at: 2099-01-01T00:00:00Z\nsummary: Scheduled future photography announcement.\n---\n\nFuture photography content scheduled for next century.\n"
        ),
    );

    // 6. Published entry in `pages` collection (for CP collection-scoped RBAC checks)
    write_file(
        root,
        "content/collections/pages/studio-guide.md",
        &format!(
            "---\nid: {ID_PAGE_ABOUT}\nblueprint: collections/pages/page\ntitle: Studio photography guide\nslug: studio-guide\nstatus: published\npublished_at: 2025-05-04T10:00:00Z\nsummary: Studio photography focal overview for editors.\n---\n\nStudio photography guide covering framing standards.\n"
        ),
    );

    write_file(
        root,
        "templates/articles/show.html",
        "<!doctype html><html><body><h1>{{ title }}</h1></body></html>",
    );
    write_file(
        root,
        "templates/pages/show.html",
        "<!doctype html><html><body><h1>{{ title }}</h1></body></html>",
    );

    dir
}

fn app_for_workspace(root: &Path, with_openai_key: bool) -> Application {
    let mut envs: Vec<(&str, &str)> = vec![
        ("APP_ENV", "testing"),
        (
            "APP_KEY",
            "base64:dGVzdC1zdG9rZS1zZW1hbnRpYy1zZWFyY2gta2V5LTM=",
        ),
        ("APP_URL", "http://localhost:8000"),
        ("DB_CONNECTION", "sqlite"),
        ("DATABASE_URL", "sqlite::memory:"),
        ("CACHE_STORE", "memory"),
        ("QUEUE_CONNECTION", "database"),
    ];
    if with_openai_key {
        envs.push(("OPENAI_API_KEY", "sk-test-semantic-search-key"));
    }

    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs(envs)
        .refresh_database()
        .create()
}

fn parse_mcp_http_payload(body: &str) -> Value {
    let trimmed = body.trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).expect("valid JSON body");
    }
    for line in trimmed.lines() {
        if let Some(data) = line.strip_prefix("data:") {
            let candidate = data.trim();
            if candidate.starts_with('{') {
                return serde_json::from_str(candidate).expect("valid SSE JSON frame");
            }
        }
    }
    panic!("expected JSON-RPC payload in HTTP MCP response, got:\n{body}");
}

async fn init_mcp_http_session(app: &Application, bearer: &str) -> String {
    let init = app
        .post("/mcp")
        .json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "semantic-test", "version": "0.1.0" }
            }
        }))
        .header("Host", "localhost:8000")
        .header("Origin", "http://localhost:8000")
        .header("Accept", "application/json, text/event-stream")
        .header("Authorization", format!("Bearer {bearer}"))
        .await;
    init.assert_ok();
    let session_id = init
        .header("mcp-session-id")
        .expect("Mcp-Session-Id header")
        .to_owned();

    let notif = app
        .post("/mcp")
        .json(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .header("Host", "localhost:8000")
        .header("Origin", "http://localhost:8000")
        .header("Accept", "application/json, text/event-stream")
        .header("Authorization", format!("Bearer {bearer}"))
        .header("Mcp-Session-Id", &session_id)
        .await;
    assert_eq!(notif.status().as_u16(), 202);
    session_id
}

async fn call_mcp_http_tool(
    app: &Application,
    bearer: &str,
    session_id: &str,
    id: u64,
    tool_name: &str,
    arguments: Value,
) -> (bool, Value) {
    let resp = app
        .post("/mcp")
        .json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments
            }
        }))
        .header("Host", "localhost:8000")
        .header("Origin", "http://localhost:8000")
        .header("Accept", "application/json, text/event-stream")
        .header("Authorization", format!("Bearer {bearer}"))
        .header("Mcp-Session-Id", session_id)
        .await;
    resp.assert_ok();
    let rpc = parse_mcp_http_payload(&resp.text());
    let result = &rpc["result"];
    let is_error = result["isError"].as_bool().unwrap_or(false);
    let text = result["content"][0]["text"]
        .as_str()
        .expect("MCP tool result text");
    let parsed: Value = serde_json::from_str(text).expect("valid MCP JSON payload");
    (is_error, parsed)
}

async fn mint_pat(name: &str, scopes: Value) -> String {
    let generated = generate_pat().expect("generate pat");
    let expires_at = Some(laravel::now().plus(24.hours()).timestamp());
    let _ = create!(McpToken {
        name: name.to_owned(),
        token_hash: generated.token_hash,
        token_prefix: generated.token_prefix,
        scopes: scopes,
        draft_only: false,
        rate_limit_rpm: 120,
        revoked_at: None,
        expires_at: expires_at,
    })
    .await
    .expect("create mcp token");
    generated.plaintext
}

// =============================================================================
// 1. CLI `stoke search:reindex --semantic`: BLAKE3 hash-skip, status sync, pruning
// =============================================================================

#[laravel::test]
async fn reindex_semantic_skips_unchanged_hashes_updates_status_without_reembedding_and_prunes_deleted()
-> laravel::Result<()> {
    let ws = build_workspace(true, true, false);
    let app = app_for_workspace(ws.path(), true);

    app.scope(async || {
        let fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        // 1. First rebuild indexes all 6 entries in a single batch call.
        let first = app.command("search:reindex --semantic --json").await;
        first.assert_successful();
        let report1: SearchReindexReport = serde_json::from_str(first.output())?;
        assert!(report1.ok);
        assert!(report1.sql_fts_synced);
        let sem1 = report1.semantic.expect("semantic summary present");
        assert_eq!(sem1.indexed, 6);
        assert_eq!(sem1.skipped, 0);
        assert_eq!(sem1.removed, 0);
        fake.assert_generated_times(1);
        assert_eq!(EntryEmbedding::query().count().await?, 6);

        // 2. Second rebuild with zero content changes skips all 6 with ZERO provider calls!
        let second = app.command("search:reindex --semantic --json").await;
        second.assert_successful();
        let report2: SearchReindexReport = serde_json::from_str(second.output())?;
        let sem2 = report2.semantic.expect("semantic summary");
        assert_eq!(sem2.indexed, 0);
        assert_eq!(sem2.skipped, 6);
        assert_eq!(sem2.removed, 0);
        fake.assert_generated_times(1);

        // 3. Status-only change on `ID_DRAFT` (`draft` -> `in_review`) updates SQL `status`
        //    WITHOUT calling the embedding provider!
        let draft_path = ws
            .path()
            .join("content/collections/articles/secret-draft-photography.md");
        let updated_draft = fs::read_to_string(&draft_path)?
            .replace("status: draft", "status: in_review");
        fs::write(&draft_path, updated_draft)?;

        let third = app.command("search:reindex --semantic --json").await;
        third.assert_successful();
        let report3: SearchReindexReport = serde_json::from_str(third.output())?;
        let sem3 = report3.semantic.expect("semantic summary");
        assert_eq!(sem3.indexed, 0);
        assert_eq!(sem3.skipped, 6);
        assert_eq!(sem3.removed, 0);
        fake.assert_generated_times(1);

        let draft_row = EntryEmbedding::query()
            .filter(EntryEmbedding::entry_id.eq(ID_DRAFT))
            .first()
            .await?
            .expect("draft embedding row");
        assert_eq!(draft_row.status, "in_review");

        // 4. Modify 1 entry's body AND delete 1 entry -> only 1 entry re-embedded, 4 skipped, 1 pruned.
        let page_path = ws.path().join("content/collections/pages/studio-guide.md");
        let updated_page = format!("{}\nAdditional lighting guidance.\n", fs::read_to_string(&page_path)?);
        fs::write(&page_path, updated_page)?;
        fs::remove_file(
            ws.path()
                .join("content/collections/articles/focal-rust-checklist.md"),
        )?;

        let fourth = app.command("search:reindex --semantic --json").await;
        fourth.assert_successful();
        let report4: SearchReindexReport = serde_json::from_str(fourth.output())?;
        let sem4 = report4.semantic.expect("semantic summary");
        assert_eq!(sem4.indexed, 1);
        assert_eq!(sem4.skipped, 4);
        assert_eq!(sem4.removed, 1);
        fake.assert_generated_times(2);
        assert_eq!(fake.recorded()[1].inputs.len(), 1);
        assert_eq!(EntryEmbedding::query().count().await?, 5);

        Ok::<(), laravel::Error>(())
    })
    .await?;

    // 5. When embeddings are disabled, `search:reindex --semantic --json` fails cleanly with exit 1.
    let disabled_ws = build_workspace(false, false, false);
    let disabled_app = app_for_workspace(disabled_ws.path(), false);
    let err_res = disabled_app
        .command("search:reindex --semantic --json")
        .await;
    err_res.assert_exit_code(1);
    let err_report: SearchReindexReport = serde_json::from_str(err_res.output())?;
    assert!(!err_report.ok);
    assert!(
        err_report
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("not enabled")
    );

    Ok(())
}

// =============================================================================
// 2. SQLite Cosine Ranking, Strict Dimension-Match Guard & Hybrid RRF Merging
// =============================================================================

#[laravel::test]
async fn sqlite_cosine_ranking_rejects_dimension_mismatches_and_rrf_boosts_hybrid_matches()
-> laravel::Result<()> {
    let ws = build_workspace(true, true, false);
    let app = app_for_workspace(ws.path(), true);

    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        app.command("search:reindex --semantic --json")
            .await
            .assert_successful();

        // Corrupt `ID_PAGE_ABOUT`'s stored blob to a truncated 3-float vector (12 bytes instead of
        // 1536 * 4) AND insert an extra row with `dimensions = 8` — strict dimension guards must
        // skip both without crashing or producing NaN!
        let bad_blob = pack_f32_le(&[1.0, 0.0, 0.0]);
        db::query!(
            "UPDATE entry_embeddings SET embedding_blob = {bad_blob} WHERE entry_id = {ID_PAGE_ABOUT}"
        )
        .update()
        .await?;

        let now = laravel::now().timestamp();
        let small_blob = pack_f32_le(&[1.0; 8]);
        db::query!(
            "INSERT INTO entry_embeddings (entry_id, collection, site, status, content_hash, provider, model, dimensions, embedding, embedding_blob, created_at, updated_at) \
             VALUES ('bogus_dim_row', 'articles', 'default', 'published', 'hash', 'openai', 'text-embedding-3-small', 8, NULL, {small_blob}, {now}, {now})"
        )
        .insert()
        .await?;

        let state = laravel::resolve::<AppState>().await?;
        let semantic = state.semantic_search();

        // Pure semantic query for photography ("framing photographs around subjects"):
        // - `ID_SEMANTIC_ONLY` (~0.98) > `ID_HYBRID` (~0.86)
        // - `ID_PAGE_ABOUT` skipped (corrupted blob length mismatch)
        // - `ID_DRAFT` and `ID_FUTURE` excluded (published_only = true)
        // - `ID_KEYWORD_ONLY` (~0.05) excluded by `min_similarity = 0.2`
        let hits = semantic
            .search_similar(
                "framing photographs around subjects",
                None,
                Some("default"),
                true,
                0.2,
                10,
            )
            .await
            .expect("semantic search succeeds");

        let hit_ids: Vec<&str> = hits.iter().map(|h| h.entry_id.as_str()).collect();
        assert_eq!(hit_ids, vec![ID_SEMANTIC_ONLY, ID_HYBRID]);
        assert!(hits[0].score > hits[1].score);
        assert!(hits.iter().all(|h| h.score.is_finite()));

        // Now verify Hybrid RRF ranking on `GET /api/v1/content/search?q=focal&mode=hybrid`:
        // - `ID_HYBRID` matches BOTH keyword "focal" (rank 1/2) AND photography semantics (rank 2)
        //   -> RRF boosts `ID_HYBRID` to #1!
        // - `ID_SEMANTIC_ONLY` has ZERO "focal" keyword occurrences yet appears via semantic vector!
        let hybrid_resp = app
            .get("/api/v1/content/search?q=focal&mode=hybrid")
            .await;
        hybrid_resp.assert_ok();
        let body: Value = hybrid_resp.json();
        assert_eq!(body["meta"]["mode"], "hybrid");
        assert_eq!(body["meta"]["fallback"], false);

        let items = body["data"].as_array().expect("data array");
        let ids: Vec<&str> = items.iter().map(|i| i["id"].as_str().unwrap()).collect();
        assert_eq!(
            ids.first().copied(),
            Some(ID_HYBRID),
            "RRF must boost dual keyword+semantic hit `ID_HYBRID` to rank #1: {body}"
        );
        assert!(
            ids.contains(&ID_SEMANTIC_ONLY),
            "hybrid search must surface semantic-only hit `ID_SEMANTIC_ONLY`: {body}"
        );
        assert!(
            ids.contains(&ID_KEYWORD_ONLY),
            "hybrid search must retain keyword hit `ID_KEYWORD_ONLY`: {body}"
        );

        Ok(())
    })
    .await
}

// =============================================================================
// 3. Public Content API: Draft/Future Isolation, XSS Safety & Graceful Fallback
// =============================================================================

#[laravel::test]
async fn public_content_api_hybrid_isolates_drafts_escapes_snippets_and_falls_back_when_disabled()
-> laravel::Result<()> {
    // Part A: Enabled semantic search with tampered SQL status on draft row
    let ws = build_workspace(true, true, false);
    let app = app_for_workspace(ws.path(), true);

    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        app.command("search:reindex --semantic --json")
            .await
            .assert_successful();

        // Simulate stale SQL metadata where a draft's `entry_embeddings.status` still says
        // `"published"` — live `ContentGraph` visibility guard MUST still block it!
        db::query!(
            "UPDATE entry_embeddings SET status = 'published' WHERE entry_id = {ID_DRAFT}"
        )
        .update()
        .await?;

        for path in [
            "/api/v1/content/search?q=focal&mode=hybrid",
            "/api/v1/content/search?q=focal&mode=semantic",
        ] {
            let resp = app.get(path).await;
            resp.assert_ok();
            let raw = resp.text();
            let body: Value = serde_json::from_str(&raw)?;
            let ids: Vec<&str> = body["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["id"].as_str().unwrap())
                .collect();

            assert!(
                !ids.contains(&ID_DRAFT),
                "draft must NEVER leak on {path}: {body}"
            );
            assert!(
                !ids.contains(&ID_FUTURE),
                "future-dated entry must NEVER leak on {path}: {body}"
            );
            assert!(
                !raw.contains("<script>"),
                "XSS payload must be escaped in {path}: {raw}"
            );
            assert!(
                !raw.contains("source_path") && !raw.contains("content/collections"),
                "filesystem paths must never leak in {path}: {raw}"
            );
        }

        Ok::<(), laravel::Error>(())
    })
    .await?;

    // Part B: Disabled semantic search gracefully falls back to keyword search with 200 OK.
    let disabled_ws = build_workspace(false, false, false);
    let disabled_app = app_for_workspace(disabled_ws.path(), false);

    let fallback_resp = disabled_app
        .get("/api/v1/content/search?q=focal&mode=hybrid")
        .await;
    fallback_resp.assert_ok();
    let fb_body: Value = fallback_resp.json();
    assert_eq!(fb_body["meta"]["mode"], "keyword");
    assert_eq!(fb_body["meta"]["fallback"], true);
    let fb_ids: Vec<&str> = fb_body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert!(fb_ids.contains(&ID_HYBRID));
    assert!(!fb_ids.contains(&ID_DRAFT));
    assert!(!fb_ids.contains(&ID_FUTURE));

    Ok(())
}

// =============================================================================
// 4. Control Panel Search (`GET /cp/api/search?mode=hybrid`): RBAC & Fallback
// =============================================================================

#[laravel::test]
async fn cp_search_hybrid_enforces_collection_rbac_includes_authorized_drafts_and_falls_back()
-> laravel::Result<()> {
    // Part A: Enabled semantic search + RBAC isolation
    let ws = build_workspace(true, true, false);
    let app = app_for_workspace(ws.path(), true);

    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        app.command("search:reindex --semantic --json")
            .await
            .assert_successful();

        let admin = create!(User {
            name: "Admin Editor",
            email: "admin@semantic.test",
            password: "SemanticAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let pages_user = create!(User {
            name: "Pages Only",
            email: "pages@semantic.test",
            password: "SemanticPagesPass2026!",
            is_super_admin: false,
        })
        .await?;
        let pages_role = create!(Role {
            handle: "pages-only",
            title: "Pages Only",
            permissions: json!(["entries.view:pages"]),
        })
        .await?;
        let uid = pages_user.id;
        let rid = pages_role.id;
        db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
            .insert()
            .await?;

        // 1. Unauthenticated request fails closed with 401.
        let unauth = app
            .get("/cp/api/search?q=focal&mode=hybrid")
            .header("Accept", "application/json")
            .await;
        unauth.assert_status(401);

        // 2. Super-admin hybrid search includes authorized drafts AND semantic-only articles.
        let admin_resp = app
            .get("/cp/api/search?q=focal&mode=hybrid")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        admin_resp.assert_ok();
        assert_eq!(admin_resp.header("cache-control"), Some("private, no-store"));
        let admin_body: Value = admin_resp.json();
        assert_eq!(admin_body["mode"], "hybrid");
        let admin_ids: Vec<&str> = admin_body["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert!(admin_ids.contains(&ID_DRAFT), "admin CP search should see drafts: {admin_body}");
        assert!(
            admin_ids.contains(&ID_SEMANTIC_ONLY),
            "admin CP hybrid search should surface semantic-only entry: {admin_body}"
        );
        assert!(admin_ids.contains(&ID_PAGE_ABOUT));

        // 3. Collection-scoped `pages-only` user MUST NEVER see any `articles` entries (published or draft)
        //    in either `hybrid` or `semantic` mode!
        for path in [
            "/cp/api/search?q=focal&mode=hybrid",
            "/cp/api/search?q=focal&mode=semantic",
        ] {
            let scoped = app
                .get(path)
                .header("Accept", "application/json")
                .acting_as(&pages_user)
                .await;
            scoped.assert_ok();
            let scoped_body: Value = scoped.json();
            let scoped_entries = scoped_body["entries"].as_array().unwrap();
            assert_eq!(
                scoped_entries.len(),
                1,
                "pages-only user must only see `pages` entry on {path}: {scoped_body}"
            );
            assert_eq!(scoped_entries[0]["id"], ID_PAGE_ABOUT);
            assert_eq!(scoped_entries[0]["collection"], "pages");
        }

        Ok::<(), laravel::Error>(())
    })
    .await?;

    // Part B: Disabled embeddings gracefully falls back to FTS5 (`mode == "keyword"`).
    let disabled_ws = build_workspace(false, false, false);
    let disabled_app = app_for_workspace(disabled_ws.path(), false);
    disabled_app
        .scope(async || {
            let admin = create!(User {
                name: "Admin Fallback",
                email: "fallback@semantic.test",
                password: "SemanticFallbackPass2026!",
                is_super_admin: true,
            })
            .await?;

            let resp = disabled_app
                .get("/cp/api/search?q=focal&mode=hybrid")
                .header("Accept", "application/json")
                .acting_as(&admin)
                .await;
            resp.assert_ok();
            let body: Value = resp.json();
            assert_eq!(body["mode"], "keyword");
            assert!(
                !body["entries"].as_array().unwrap().is_empty(),
                "FTS5 fallback should still return keyword matches: {body}"
            );
            Ok(())
        })
        .await
}

// =============================================================================
// 5. Streamable HTTP MCP `semantic_search` & `search_content`
// =============================================================================

#[laravel::test]
async fn mcp_http_semantic_search_and_search_content_enforce_config_scopes_and_visibility()
-> laravel::Result<()> {
    // Part A: Disabled AI -> clean `AI_NOT_CONFIGURED` on `semantic_search`, fallback on `hybrid`
    let disabled_ws = build_workspace(false, false, false);
    let disabled_app = app_for_workspace(disabled_ws.path(), false);

    disabled_app
        .scope(async || {
            let read_pat = mint_pat("mcp-read-disabled", json!(["mcp:read"])).await;
            let sid = init_mcp_http_session(&disabled_app, &read_pat).await;

            let (is_err, sem_err) = call_mcp_http_tool(
                &disabled_app,
                &read_pat,
                &sid,
                2,
                "semantic_search",
                json!({ "query": "framing photographs" }),
            )
            .await;
            assert!(is_err);
            assert_eq!(sem_err["error"]["code"], "AI_NOT_CONFIGURED");

            let (is_err, hybrid_fb) = call_mcp_http_tool(
                &disabled_app,
                &read_pat,
                &sid,
                3,
                "search_content",
                json!({ "query": "focal", "mode": "hybrid" }),
            )
            .await;
            assert!(!is_err, "hybrid fallback should succeed: {hybrid_fb}");
            assert_eq!(hybrid_fb["effective_mode"], "keyword");
            assert_eq!(hybrid_fb["fallback"], true);
            assert!(hybrid_fb["total"].as_u64().unwrap() >= 1);

            Ok::<(), laravel::Error>(())
        })
        .await?;

    // Part B: Enabled AI -> real Streamable HTTP `semantic_search` & `search_content`
    let ws = build_workspace(true, true, false);
    let app = app_for_workspace(ws.path(), true);

    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        app.command("search:reindex --semantic --json")
            .await
            .assert_successful();

        let read_pat = mint_pat("mcp-read", json!(["mcp:read"])).await;
        let write_only_pat = mint_pat("mcp-write-only", json!(["mcp:write"])).await;

        let read_sid = init_mcp_http_session(&app, &read_pat).await;
        let write_sid = init_mcp_http_session(&app, &write_only_pat).await;

        // 1. Token without `mcp:read` fails closed with `UNAUTHORIZED_SCOPE`.
        let (is_err, unauth_err) = call_mcp_http_tool(
            &app,
            &write_only_pat,
            &write_sid,
            2,
            "semantic_search",
            json!({ "query": "framing photographs around subjects" }),
        )
        .await;
        assert!(is_err);
        assert_eq!(unauth_err["error"]["code"], "UNAUTHORIZED_SCOPE");

        // 2. Published-only default excludes `ID_DRAFT` and `ID_FUTURE`.
        let (is_err, pub_sem) = call_mcp_http_tool(
            &app,
            &read_pat,
            &read_sid,
            3,
            "semantic_search",
            json!({ "query": "framing photographs around subjects" }),
        )
        .await;
        assert!(!is_err, "unexpected MCP error: {pub_sem}");
        let pub_ids: Vec<&str> = pub_sem["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(pub_ids, vec![ID_SEMANTIC_ONLY, ID_PAGE_ABOUT, ID_HYBRID]);
        assert!(!pub_ids.contains(&ID_DRAFT));
        assert!(!pub_ids.contains(&ID_FUTURE));

        // 3. Explicit `include_drafts: true` allows editorial agent to find `ID_DRAFT`.
        let (is_err, draft_sem) = call_mcp_http_tool(
            &app,
            &read_pat,
            &read_sid,
            4,
            "semantic_search",
            json!({
                "query": "framing photographs around subjects",
                "collection": "articles",
                "include_drafts": true
            }),
        )
        .await;
        assert!(!is_err, "unexpected MCP error: {draft_sem}");
        let draft_ids: Vec<&str> = draft_sem["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert!(draft_ids.contains(&ID_DRAFT));
        assert!(!draft_ids.contains(&ID_PAGE_ABOUT));

        // 4. `search_content(mode="hybrid")` executes RRF over FTS5 + semantic over HTTP.
        let (is_err, hybrid_res) = call_mcp_http_tool(
            &app,
            &read_pat,
            &read_sid,
            5,
            "search_content",
            json!({ "query": "focal", "mode": "hybrid" }),
        )
        .await;
        assert!(!is_err, "unexpected MCP error: {hybrid_res}");
        assert_eq!(hybrid_res["effective_mode"], "hybrid");
        assert_eq!(hybrid_res["fallback"], false);
        let hybrid_ids: Vec<&str> = hybrid_res["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(hybrid_ids.first().copied(), Some(ID_HYBRID));
        assert!(hybrid_ids.contains(&ID_SEMANTIC_ONLY));
        assert!(!hybrid_ids.contains(&ID_DRAFT));

        Ok(())
    })
    .await
}

// =============================================================================
// 6. `ReindexEntryEmbeddingJob` Uniqueness, Execution & `auto_index_on_save` Hook
// =============================================================================

#[laravel::test]
async fn reindex_entry_embedding_job_deduplicates_indexes_and_hooks_auto_index_on_save()
-> laravel::Result<()> {
    let ws = build_workspace(true, true, true);
    let app = app_for_workspace(ws.path(), true);

    let created_id = app
        .scope(async || {
            let fake = ai::fake_embeddings()
                .reply_with(deterministic_topic_embeddings)
                .prevent_stray_embeddings();

            // 1. Unique dispatch deduplication (`unique_for = 5.minutes()`, keyed by `"{entry_id}:{site}"`).
        let first = ReindexEntryEmbeddingJob::new(ID_HYBRID, "default")
            .dispatch()
            .await?;
        assert!(
            first.is_some(),
            "first unique ReindexEntryEmbeddingJob dispatch must return Some(JobId)"
        );

        let duplicate = ReindexEntryEmbeddingJob::new(ID_HYBRID, "default")
            .dispatch()
            .await?;
        assert!(
            duplicate.is_none(),
            "duplicate dispatch within unique_for window must return Ok(None)"
        );

        let other_entry = ReindexEntryEmbeddingJob::new(ID_PAGE_ABOUT, "default")
            .dispatch()
            .await?;
        assert!(
            other_entry.is_some(),
            "distinct (entry_id, site) must not share the unique lock"
        );

        // Verify jobs were routed to the `"ai"` queue.
        let queued_on_ai: i64 = db::query!("SELECT COUNT(*) FROM jobs WHERE queue = 'ai'")
            .scalar::<i64>()
            .await?
            .unwrap_or(0);
        assert_eq!(queued_on_ai, 2);

        // 2. Process queued `"ai"` jobs -> embeds both entries into `entry_embeddings`.
        app.command("queue:work --queue=ai --max-jobs=2 --stop-when-empty")
            .await
            .assert_successful();

        assert_eq!(EntryEmbedding::query().count().await?, 2);
        fake.assert_generated_times(2);

        // 3. Delete `ID_PAGE_ABOUT` AND create a new entry inside this scope — `auto_index_on_save`
        //    registers `context::on_finish_for` hooks that dispatch `ReindexEntryEmbeddingJob` for
        //    both mutations as the scope finishes.
        let state = laravel::resolve::<AppState>().await?;
        state
            .content_store
            .delete_entry(ID_PAGE_ABOUT, None)
            .await
            .expect("delete page entry");

        let mut data = indexmap::IndexMap::new();
        data.insert(
            "title".to_owned(),
            FieldValue::String("Auto indexed photography entry".to_owned()),
        );
        let created = state
            .content_store
            .upsert_entry(UpsertEntryInput {
                id: None,
                collection: "articles".to_owned(),
                blueprint: Some("collections/articles/article".to_owned()),
                site: Some("default".to_owned()),
                origin_id: None,
                slug: "auto-indexed-photo".to_owned(),
                status: EntryStatus::Published,
                published_at: None,
                updated_at: None,
                updated_by: None,
                data,
                body_markdown: Some("Composing responsive imagery automatically.".to_owned()),
                expected_etag: None,
                coercion_options: Default::default(),
            })
            .await
            .expect("upsert auto-indexed entry");

        // Return the created ID to verify after this scope finishes and flushes `on_finish_for`.
        Ok::<String, laravel::Error>(created.id.clone())
    })
    .await?;

    // After the previous `app.scope` exited, `context::on_finish_for` dispatched jobs for both
    // the deleted page and the newly created article.
    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        let queued_ai: i64 = db::query!("SELECT COUNT(*) FROM jobs WHERE queue = 'ai'")
            .scalar::<i64>()
            .await?
            .unwrap_or(0);
        assert_eq!(
            queued_ai, 2,
            "expected auto_index_on_save to enqueue ReindexEntryEmbeddingJob for both delete and upsert"
        );

        app.command("queue:work --queue=ai --stop-when-empty")
            .await
            .assert_successful();

        let deleted_remaining = EntryEmbedding::query()
            .filter(EntryEmbedding::entry_id.eq(ID_PAGE_ABOUT))
            .count()
            .await?;
        assert_eq!(
            deleted_remaining, 0,
            "deleted entry's embedding row must be pruned automatically by ReindexEntryEmbeddingJob"
        );

        let row = EntryEmbedding::query()
            .filter(EntryEmbedding::entry_id.eq(&created_id))
            .first()
            .await?;
        assert!(
            row.is_some(),
            "auto-indexed entry '{created_id}' should now exist in entry_embeddings"
        );
        Ok(())
    })
    .await
}

// =============================================================================
// 7. Review Hardening: External `--path` Isolation & Public Rate-Limit Fallback
// =============================================================================

#[laravel::test]
async fn external_path_semantic_reindex_never_mutates_host_and_public_rate_limit_falls_back()
-> laravel::Result<()> {
    let ws = build_workspace(true, true, false);
    // Tighten `ai.rate_limit_rpm` to 1 to verify public API hybrid search degrades cleanly to
    // keyword search once throttled (protecting upstream embedding quota).
    let cfg_path = ws.path().join("config/stoke.yaml");
    let tight_cfg = fs::read_to_string(&cfg_path)?
        .replace("provider: openai", "provider: openai\n  rate_limit_rpm: 1");
    fs::write(&cfg_path, tight_cfg)?;

    let ext_no_db = build_workspace(true, true, false);
    let app = app_for_workspace(ws.path(), true);

    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        // 1. Reindex host workspace first -> 6 embeddings in host DB.
        app.command("search:reindex --semantic --json")
            .await
            .assert_successful();
        assert_eq!(EntryEmbedding::query().count().await?, 6);

        // 2. External `--path` without an existing DB must fail cleanly, create NO sqlite file,
        //    and leave host `entry_embeddings` completely untouched.
        let ext_res = app
            .command(&format!(
                "search:reindex --semantic --path {} --json",
                ext_no_db.path().display()
            ))
            .await;
        ext_res.assert_exit_code(1);
        let ext_report: SearchReindexReport = serde_json::from_str(ext_res.output())?;
        assert!(!ext_report.ok);
        assert!(!ext_no_db.path().join("storage/stoke.sqlite").exists());
        assert_eq!(EntryEmbedding::query().count().await?, 6);

        // 3. First public hybrid query consumes the 1 RPM allowance and runs in hybrid mode.
        let first = app
            .get("/api/v1/content/search?q=focal&mode=hybrid")
            .await;
        first.assert_ok();
        let first_body: Value = first.json();
        assert_eq!(first_body["meta"]["mode"], "hybrid");
        assert_eq!(first_body["meta"]["fallback"], false);

        // 4. Second immediate query from the same IP network exceeds 1 RPM and degrades gracefully
        //    to zero-cost keyword search instead of burning upstream embedding quota.
        let second = app
            .get("/api/v1/content/search?q=focal&mode=hybrid")
            .await;
        second.assert_ok();
        let second_body: Value = second.json();
        assert_eq!(second_body["meta"]["mode"], "keyword");
        assert_eq!(second_body["meta"]["fallback"], true);
        assert!(
            !second_body["data"].as_array().unwrap().is_empty(),
            "rate-limited fallback must still serve published keyword results: {second_body}"
        );

        Ok(())
    })
    .await
}

// =============================================================================
// 8. P1/P2 Review Regression Suite: Chunked SQLite Scan, RBAC Pushdown,
//    Budget Enforcement, External MCP Fail-Closed, Pool Cleanup & Origin Siblings
// =============================================================================

#[laravel::test]
async fn chunked_sqlite_scan_rbac_pushdown_budget_pool_cleanup_and_external_mcp_fail_closed()
-> laravel::Result<()> {
    use app::compat::ai::record_daily_token_usage;
    use app::console::build_mcp_server_for_workspace;
    use laravel::config::database::{ConnectionConfig as DbConnectionConfig, SqliteOptions};

    let ws = build_workspace(true, true, false);
    let cfg_path = ws.path().join("config/stoke.yaml");
    let budget_cfg = fs::read_to_string(&cfg_path)?.replace(
        "provider: openai",
        "provider: openai\n  daily_token_budget: 100",
    );
    fs::write(&cfg_path, budget_cfg)?;

    let app = app_for_workspace(ws.path(), true);

    app.scope(async || {
        let fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        // 1. Seed 270 synthetic high-scoring `articles` rows (> SQLITE_VECTOR_SCAN_CHUNK_SIZE=256)
        //    BEFORE indexing our real entries so real entries land in keyset chunk #2 (id > 256)
        //    AND `articles` outnumber the CP fetch limit by ~8x.
        let now = laravel::now().timestamp();
        let top_blob = pack_f32_le(topic_vector(1.0, 0.0, 0.0, 1536).as_slice());
        let mut synthetic_rows = Vec::with_capacity(270);
        for i in 0..270 {
            synthetic_rows.push(db::values! {
                entry_id: format!("01JW4SYNTHETIC{:012}", i),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                status: "published".to_owned(),
                content_hash: format!("synthetic_hash_{i}"),
                provider: "openai".to_owned(),
                model: "text-embedding-3-small".to_owned(),
                dimensions: 1536_i32,
                embedding: Option::<db::Vector>::None,
                embedding_blob: Some(top_blob.clone()),
                created_at: now,
                updated_at: now,
            });
        }
        for chunk in synthetic_rows.chunks(50) {
            db::table("entry_embeddings").insert(chunk.to_vec()).await?;
        }

        // Now upsert our real `pages` entry (`ID_PAGE_ABOUT`, id > 270 -> chunk #2!) via semantic index.
        let state = laravel::resolve::<AppState>().await?;
        let graph = state.content_store.load();
        let page_entry = graph.entry(ID_PAGE_ABOUT).expect("page entry");
        let semantic = state.semantic_search();
        assert!(semantic.upsert_entry(page_entry, &graph).await.unwrap());

        // 2. Verify SQLite chunked scan reaches chunk #2 (id > 256) and RBAC SQL collection
        //    pushdown returns `ID_PAGE_ABOUT` for a `pages`-only editor despite 270 higher-scoring
        //    `articles` rows in chunk #1!
        let pages_role = create!(Role {
            handle: "pages-only-no-starve",
            title: "Pages Only Editor",
            permissions: json!(["entries.view:pages"]),
        })
        .await?;
        let restricted = create!(User {
            name: "Pages Restricted",
            email: "pages-no-starve@example.com",
            password: "hashed-password",
            is_super_admin: false,
        })
        .await?;
        let uid = restricted.id;
        let rid = pages_role.id;
        db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
            .insert()
            .await?;

        let cp_resp = app
            .get("/cp/api/search?q=framing+photographs+around+subjects&mode=semantic")
            .header("Accept", "application/json")
            .acting_as(&restricted)
            .await;
        cp_resp.assert_ok();
        let cp_body: Value = cp_resp.json();
        assert_eq!(cp_body["mode"], "semantic");
        let entry_ids: Vec<&str> = cp_body["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            entry_ids,
            vec![ID_PAGE_ABOUT],
            "RBAC collection SQL pushdown + chunked SQLite scan must return ID_PAGE_ABOUT even with 270 higher-scoring forbidden articles: {cp_body}"
        );

        // 3. External `--path` workspace with INVALID `ai.provider` must fail closed to
        //    `NoopSemanticSearch` in `build_mcp_server_for_workspace` (never inheriting host AI).
        let bad_ext = build_workspace(true, true, false);
        let bad_cfg = fs::read_to_string(bad_ext.path().join("config/stoke.yaml"))?
            .replace("provider: openai", "provider: nonexistent_provider_typo");
        fs::write(bad_ext.path().join("config/stoke.yaml"), bad_cfg)?;
        let bad_db = bad_ext.path().join("storage/stoke.sqlite");
        fs::create_dir_all(bad_db.parent().unwrap())?;
        let bad_conn = db::manager().connect(DbConnectionConfig::sqlite(
            SqliteOptions::new()
                .filename(&bad_db)
                .create_if_missing(true),
        ))?;
        db::query!(&bad_conn, "CREATE TABLE entry_embeddings (id INTEGER PRIMARY KEY)")
            .statement()
            .await?;
        bad_conn.close().await;

        let ext_mcp = build_mcp_server_for_workspace(bad_ext.path(), true, false)
            .await
            .expect("build external mcp server");
        assert!(
            !ext_mcp.semantic_search_index().is_enabled(),
            "external MCP workspace with invalid AI provider must fail closed (NoopSemanticSearch)"
        );

        // 4. External `--path` `search:reindex --semantic` must clean up its ephemeral named
        //    DB connection from `db::manager()` after finishing (no pool leak).
        let good_ext = build_workspace(true, true, false);
        let good_db = good_ext.path().join("storage/stoke.sqlite");
        fs::create_dir_all(good_db.parent().unwrap())?;
        let good_conn = db::manager().connect(DbConnectionConfig::sqlite(
            SqliteOptions::new()
                .filename(&good_db)
                .create_if_missing(true),
        ))?;
        db::query!(
            &good_conn,
            "CREATE TABLE entry_embeddings (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                entry_id TEXT NOT NULL,
                collection TEXT NOT NULL,
                site TEXT NOT NULL,
                status TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                dimensions INTEGER NOT NULL,
                embedding TEXT NULL,
                embedding_blob BLOB NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(entry_id, site)
            )"
        )
        .statement()
        .await?;
        good_conn.close().await;

        let ext_reindex = app
            .command(&format!(
                "search:reindex --semantic --path {} --json",
                good_ext.path().display()
            ))
            .await;
        ext_reindex.assert_successful();
        assert!(
            !db::manager()
                .connection_names()
                .iter()
                .any(|n| n.starts_with("stoke_reindex_semantic_")),
            "ephemeral external reindex DB connection must be unregistered on exit: {:?}",
            db::manager().connection_names()
        );

        // 5. Exhausting `ai.daily_token_budget` blocks further `rebuild_all` calls before billing.
        let calls_before = fake.recorded().len();
        record_daily_token_usage(100).await?;
        let err = semantic
            .rebuild_all(&graph)
            .await
            .expect_err("exhausted daily token budget must block rebuild_all");
        assert!(
            err.to_string().contains("budget"),
            "expected budget exhaustion error, got: {err}"
        );
        assert_eq!(
            fake.recorded().len(),
            calls_before,
            "budget-blocked rebuild_all must make zero embedding provider calls"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn auto_index_on_save_requeues_localized_siblings_inheriting_origin_id()
-> laravel::Result<()> {
    let ws = build_workspace(true, true, true);
    let cfg_path = ws.path().join("config/stoke.yaml");
    let multi_site_cfg = fs::read_to_string(&cfg_path)?.replace(
        "    default: true",
        "    default: true\n  - handle: de\n    name: Deutsch\n    locale: de\n    url_prefix: /de\n    url: http://localhost:8000/de\n    fallback_site: default",
    );
    fs::write(&cfg_path, multi_site_cfg)?;

    let sibling_id = "01JW4ART000000000000000099";
    write_file(
        ws.path(),
        "content/collections/articles/de/focal-framing-guide.md",
        &format!(
            "---\nid: {sibling_id}\norigin_id: {ID_HYBRID}\nblueprint: collections/articles/article\nsite: de\nslug: focal-framing-guide\nstatus: published\npublished_at: 2025-05-01T10:00:00Z\n---\n"
        ),
    );

    let app = app_for_workspace(ws.path(), true);

    app.scope(async || {
        let state = laravel::resolve::<AppState>().await?;
        let mut data = indexmap::IndexMap::new();
        data.insert(
            "title".to_owned(),
            FieldValue::String("Updated origin focal title".to_owned()),
        );
        state
            .content_store
            .upsert_entry(UpsertEntryInput {
                id: Some(ID_HYBRID.to_owned()),
                collection: "articles".to_owned(),
                blueprint: Some("collections/articles/article".to_owned()),
                site: Some("default".to_owned()),
                origin_id: None,
                slug: "focal-framing-guide".to_owned(),
                status: EntryStatus::Published,
                published_at: None,
                updated_at: None,
                updated_by: None,
                data,
                body_markdown: Some("Updated origin body for inherited siblings.".to_owned()),
                expected_etag: None,
                coercion_options: Default::default(),
            })
            .await
            .expect("update origin entry");
        Ok::<(), laravel::Error>(())
    })
    .await?;

    // After the scope finishes, `context::on_finish_for` must have enqueued jobs for BOTH
    // the origin entry (`default`) AND its `de` sibling inheriting fields via `origin_id`.
    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        let queued_ai: i64 = db::query!("SELECT COUNT(*) FROM jobs WHERE queue = 'ai'")
            .scalar::<i64>()
            .await?
            .unwrap_or(0);
        assert_eq!(
            queued_ai, 2,
            "editing origin entry must enqueue ReindexEntryEmbeddingJob for both origin and inheriting sibling"
        );

        app.command("queue:work --queue=ai --stop-when-empty")
            .await
            .assert_successful();

        assert_eq!(EntryEmbedding::query().count().await?, 2);
        let sibling_row = EntryEmbedding::query()
            .filter(EntryEmbedding::entry_id.eq(sibling_id))
            .filter(EntryEmbedding::site.eq("de"))
            .first()
            .await?;
        assert!(
            sibling_row.is_some(),
            "inheriting sibling '{sibling_id}' (de) must be embedded after origin edit"
        );
        Ok(())
    })
    .await
}

// =============================================================================
// 9. Wave 1 Hardening: Live Config Reload on HTTP MCP, EntryDeleted Pruning
//    Without auto_index_on_save, 2-Hop Transitive Lineage, GraphReloaded Job,
//    and Empty-Collection Zero-Billing Short-Circuit
// =============================================================================

#[laravel::test]
async fn mcp_http_semantic_search_observes_live_config_reload_without_restart()
-> laravel::Result<()> {
    // Boot with AI + embeddings DISABLED so the HTTP MCP runtime initializes while disabled.
    let ws = build_workspace(false, false, false);
    let app = app_for_workspace(ws.path(), true);

    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        let read_pat = mint_pat("mcp-live-reload", json!(["mcp:read"])).await;
        let sid = init_mcp_http_session(&app, &read_pat).await;

        // 1. Before live config update, HTTP MCP returns `AI_NOT_CONFIGURED`.
        let (is_err, err_before) = call_mcp_http_tool(
            &app,
            &read_pat,
            &sid,
            2,
            "semantic_search",
            json!({ "query": "framing photographs around subjects" }),
        )
        .await;
        assert!(is_err);
        assert_eq!(err_before["error"]["code"], "AI_NOT_CONFIGURED");

        // 2. Live-enable AI + embeddings via `ContentStore::update_config` (same path as CP Settings).
        let state = laravel::resolve::<AppState>().await?;
        state
            .content_store
            .update_config(|cfg| {
                cfg.ai.enabled = true;
                cfg.ai.provider = Some("openai".to_owned());
                cfg.ai.embeddings.enabled = true;
                Ok(())
            })
            .await
            .expect("live config update");

        // Index embeddings now that live config enables them.
        let graph = state.content_store.load();
        let report = state
            .semantic_search()
            .rebuild_all(&graph)
            .await
            .expect("live rebuild succeeds");
        assert_eq!(report.indexed, 6);

        // 3. The ALREADY-INITIALIZED HTTP MCP server immediately serves semantic search results!
        let (is_err, ok_after) = call_mcp_http_tool(
            &app,
            &read_pat,
            &sid,
            3,
            "semantic_search",
            json!({ "query": "framing photographs around subjects" }),
        )
        .await;
        assert!(!is_err, "live config reload must enable HTTP MCP semantic_search: {ok_after}");
        let ids: Vec<&str> = ok_after["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec![ID_SEMANTIC_ONLY, ID_PAGE_ABOUT, ID_HYBRID]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn entry_deleted_prunes_embeddings_without_auto_index_and_empty_collection_skips_api()
-> laravel::Result<()> {
    // `auto_index_on_save = false`, `rate_limit_rpm = 1`
    let ws = build_workspace(true, true, false);
    let cfg_path = ws.path().join("config/stoke.yaml");
    let tight_cfg = fs::read_to_string(&cfg_path)?
        .replace("provider: openai", "provider: openai\n  rate_limit_rpm: 1");
    fs::write(&cfg_path, tight_cfg)?;

    let app = app_for_workspace(ws.path(), true);

    // Seed embeddings first, then delete `ID_PAGE_ABOUT` with `auto_index_on_save == false`.
    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        app.command("search:reindex --semantic --json")
            .await
            .assert_successful();
        assert_eq!(EntryEmbedding::query().count().await?, 6);

        let state = laravel::resolve::<AppState>().await?;
        state
            .content_store
            .delete_entry(ID_PAGE_ABOUT, None)
            .await
            .expect("delete entry with auto_index_on_save=false");
        Ok::<(), laravel::Error>(())
    })
    .await?;

    // Process the queued deletion prune job with ZERO scripted embeddings (any API call panics!).
    app.scope(async || {
        let _strict_no_calls = ai::fake_embeddings().prevent_stray_embeddings();

        let queued_ai: i64 = db::query!("SELECT COUNT(*) FROM jobs WHERE queue = 'ai'")
            .scalar::<i64>()
            .await?
            .unwrap_or(0);
        assert_eq!(
            queued_ai, 1,
            "EntryDeleted must enqueue SQL prune job even when auto_index_on_save=false"
        );

        app.command("queue:work --queue=ai --stop-when-empty")
            .await
            .assert_successful();

        assert_eq!(
            EntryEmbedding::query()
                .filter(EntryEmbedding::entry_id.eq(ID_PAGE_ABOUT))
                .count()
                .await?,
            0,
            "deleted row must be pruned from entry_embeddings with zero external API calls"
        );

        // Querying an empty/nonexistent collection on public Content API must short-circuit
        // BEFORE calling `rate_limit::attempt` or the embedding API!
        let empty_col = app
            .get("/api/v1/content/search?q=focal&mode=semantic&collection=does_not_exist")
            .await;
        empty_col.assert_ok();
        let empty_body: Value = empty_col.json();
        assert_eq!(empty_body["meta"]["total"], 0);
        assert_eq!(empty_body["meta"]["mode"], "semantic");
        assert_eq!(empty_body["meta"]["fallback"], false);
        assert!(empty_body["data"].as_array().unwrap().is_empty());

        Ok::<(), laravel::Error>(())
    })
    .await?;

    // Because the empty-collection request did NOT consume the 1 RPM rate-limit bucket, a real
    // semantic query immediately afterward still succeeds in `semantic` mode!
    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        let real_resp = app
            .get("/api/v1/content/search?q=focal&mode=semantic&collection=articles")
            .await;
        real_resp.assert_ok();
        let body: Value = real_resp.json();
        assert_eq!(body["meta"]["mode"], "semantic");
        assert_eq!(body["meta"]["fallback"], false);
        assert!(!body["data"].as_array().unwrap().is_empty());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn auto_index_traverses_transitive_lineage_and_reconciles_on_graph_reloaded()
-> laravel::Result<()> {
    let ws = build_workspace(true, true, true);
    let cfg_path = ws.path().join("config/stoke.yaml");
    let multi_site_cfg = fs::read_to_string(&cfg_path)?.replace(
        "    default: true",
        "    default: true\n  - handle: de\n    name: Deutsch\n    locale: de\n    url_prefix: /de\n    url: http://localhost:8000/de\n    fallback_site: default\n  - handle: de_at\n    name: Deutsch (AT)\n    locale: de-AT\n    url_prefix: /de-at\n    url: http://localhost:8000/de-at\n    fallback_site: de",
    );
    fs::write(&cfg_path, multi_site_cfg)?;

    let hop1_id = "01JW4ART000000000000000091";
    let hop2_id = "01JW4ART000000000000000092";
    write_file(
        ws.path(),
        "content/collections/articles/de/focal-framing-guide.md",
        &format!(
            "---\nid: {hop1_id}\norigin_id: {ID_HYBRID}\nblueprint: collections/articles/article\nsite: de\nslug: focal-framing-guide\nstatus: published\npublished_at: 2025-05-01T10:00:00Z\n---\n"
        ),
    );
    write_file(
        ws.path(),
        "content/collections/articles/de_at/focal-framing-guide.md",
        &format!(
            "---\nid: {hop2_id}\norigin_id: {hop1_id}\nblueprint: collections/articles/article\nsite: de_at\nslug: focal-framing-guide\nstatus: published\npublished_at: 2025-05-01T10:00:00Z\n---\n"
        ),
    );

    let app = app_for_workspace(ws.path(), true);

    // 1. Editing root origin must enqueue root + 1-hop (`de`) + 2-hop (`de_at`) = 3 jobs.
    app.scope(async || {
        let state = laravel::resolve::<AppState>().await?;
        let mut data = indexmap::IndexMap::new();
        data.insert(
            "title".to_owned(),
            FieldValue::String("Transitive lineage focal title".to_owned()),
        );
        state
            .content_store
            .upsert_entry(UpsertEntryInput {
                id: Some(ID_HYBRID.to_owned()),
                collection: "articles".to_owned(),
                blueprint: Some("collections/articles/article".to_owned()),
                site: Some("default".to_owned()),
                origin_id: None,
                slug: "focal-framing-guide".to_owned(),
                status: EntryStatus::Published,
                published_at: None,
                updated_at: None,
                updated_by: None,
                data,
                body_markdown: Some("Root body inherited across two localization hops.".to_owned()),
                expected_etag: None,
                coercion_options: Default::default(),
            })
            .await
            .expect("update root origin");
        Ok::<(), laravel::Error>(())
    })
    .await?;

    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        let queued_ai: i64 = db::query!("SELECT COUNT(*) FROM jobs WHERE queue = 'ai'")
            .scalar::<i64>()
            .await?
            .unwrap_or(0);
        assert_eq!(
            queued_ai, 3,
            "editing root origin must enqueue root plus 1-hop and 2-hop transitive descendants"
        );

        app.command("queue:work --queue=ai --stop-when-empty")
            .await
            .assert_successful();

        assert_eq!(
            EntryEmbedding::query()
                .filter(EntryEmbedding::entry_id.eq(hop2_id))
                .count()
                .await?,
            1,
            "2-hop transitive descendant '{hop2_id}' must be embedded"
        );

        // 2. Triggering `reload_full` (`StoreEvent::GraphReloaded`) dispatches a unique debounced
        //    `ReconcileSemanticEmbeddingsJob`; a duplicate explicit dispatch is absorbed (`Ok(None)`).
        let state = laravel::resolve::<AppState>().await?;
        state.content_store.reload_full().await.expect("reload full");
        Ok::<(), laravel::Error>(())
    })
    .await?;

    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        let duplicate = ReconcileSemanticEmbeddingsJob::new(999).dispatch().await?;
        assert!(
            duplicate.is_none(),
            "duplicate ReconcileSemanticEmbeddingsJob within unique_for window must absorb (Ok(None))"
        );

        app.command("queue:work --queue=ai --stop-when-empty")
            .await
            .assert_successful();

        // All 8 entries (6 base + 2 localized hops) should now be reconciled in `entry_embeddings`.
        assert_eq!(EntryEmbedding::query().count().await?, 8);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn embedding_upsert_and_rebuild_skip_stale_hashes_and_prune_entries_deleted_mid_flight()
-> laravel::Result<()> {
    let ws = build_workspace(true, true, false);
    let app = app_for_workspace(ws.path(), true);

    app.scope(async || {
        let _fake = ai::fake_embeddings()
            .reply_with(deterministic_topic_embeddings)
            .prevent_stray_embeddings();

        let state = laravel::resolve::<AppState>().await?;
        let semantic = state.semantic_search();

        // 1. Capture a stale snapshot of `ID_HYBRID` and `ID_PAGE_ABOUT`, then mutate `ID_HYBRID`
        //    and delete `ID_PAGE_ABOUT` before calling `upsert_entry` / `rebuild_all` with the
        //    stale snapshot (simulating mutations arriving while HTTP embeddings were in flight).
        let stale_graph = state.content_store.load();
        let stale_hybrid = stale_graph.entry(ID_HYBRID).expect("stale hybrid").clone();
        let stale_page = stale_graph
            .entry(ID_PAGE_ABOUT)
            .expect("stale page")
            .clone();

        // Seed an initial row for `ID_PAGE_ABOUT` first so we also prove delete-pruning removes it.
        assert!(semantic.upsert_entry(&stale_page, &stale_graph).await.unwrap());
        assert_eq!(
            EntryEmbedding::query()
                .filter(EntryEmbedding::entry_id.eq(ID_PAGE_ABOUT))
                .count()
                .await?,
            1
        );

        // Now delete `ID_PAGE_ABOUT` and update `ID_HYBRID` in live `ContentStore`.
        state
            .content_store
            .delete_entry(ID_PAGE_ABOUT, None)
            .await
            .expect("delete page");

        let mut updated_data = indexmap::IndexMap::new();
        updated_data.insert(
            "title".to_owned(),
            FieldValue::String("Newer live hybrid title".to_owned()),
        );
        state
            .content_store
            .upsert_entry(UpsertEntryInput {
                id: Some(ID_HYBRID.to_owned()),
                collection: "articles".to_owned(),
                blueprint: Some("collections/articles/article".to_owned()),
                site: Some("default".to_owned()),
                origin_id: None,
                slug: "focal-framing-guide".to_owned(),
                status: EntryStatus::Published,
                published_at: None,
                updated_at: None,
                updated_by: None,
                data: updated_data,
                body_markdown: Some("Fresh live body written before slow embed finished.".to_owned()),
                expected_etag: None,
                coercion_options: Default::default(),
            })
            .await
            .expect("update hybrid entry");

        // Index the NEW live `ID_HYBRID` first.
        let fresh_graph = state.content_store.load();
        let fresh_hybrid = fresh_graph.entry(ID_HYBRID).expect("fresh hybrid");
        assert!(semantic.upsert_entry(fresh_hybrid, &fresh_graph).await.unwrap());
        let fresh_hash = EntryEmbedding::query()
            .filter(EntryEmbedding::entry_id.eq(ID_HYBRID))
            .first()
            .await?
            .expect("fresh hybrid row")
            .content_hash;

        // 2. Stale `upsert_entry` for the edited `ID_HYBRID` MUST NOT overwrite the fresh hash.
        let stale_upsert_res = semantic.upsert_entry(&stale_hybrid, &stale_graph).await.unwrap();
        assert!(
            !stale_upsert_res,
            "stale upsert_entry whose live content_hash diverged must return Ok(false)"
        );
        let after_stale_hash = EntryEmbedding::query()
            .filter(EntryEmbedding::entry_id.eq(ID_HYBRID))
            .first()
            .await?
            .expect("hybrid row still exists")
            .content_hash;
        assert_eq!(
            after_stale_hash, fresh_hash,
            "stale embedding must never overwrite newer live content_hash"
        );

        // 3. Stale `upsert_entry` for deleted `ID_PAGE_ABOUT` (after forcing a hash mismatch so
        //    embedding actually runs) MUST prune the row instead of resurrecting it.
        db::query!(
            "UPDATE entry_embeddings SET content_hash = 'old_hash' WHERE entry_id = {ID_PAGE_ABOUT}"
        )
        .update()
        .await?;
        let deleted_upsert_res = semantic.upsert_entry(&stale_page, &stale_graph).await.unwrap();
        assert!(!deleted_upsert_res);
        assert_eq!(
            EntryEmbedding::query()
                .filter(EntryEmbedding::entry_id.eq(ID_PAGE_ABOUT))
                .count()
                .await?,
            0,
            "deleted entry must be pruned and never resurrected by an in-flight upsert_entry"
        );

        // 4. Stale `rebuild_all` using `stale_graph` MUST NOT insert `ID_PAGE_ABOUT` or overwrite
        //    `ID_HYBRID`'s fresh hash!
        let report = semantic.rebuild_all(&stale_graph).await.unwrap();
        assert!(report.indexed >= 1);
        assert_eq!(
            EntryEmbedding::query()
                .filter(EntryEmbedding::entry_id.eq(ID_PAGE_ABOUT))
                .count()
                .await?,
            0,
            "rebuild_all must not resurrect entry deleted while embeddings were in flight"
        );
        let final_hybrid_hash = EntryEmbedding::query()
            .filter(EntryEmbedding::entry_id.eq(ID_HYBRID))
            .first()
            .await?
            .expect("hybrid row")
            .content_hash;
        assert_eq!(
            final_hybrid_hash, fresh_hash,
            "rebuild_all must not overwrite live content_hash with stale chunk data"
        );

        Ok(())
    })
    .await
}
