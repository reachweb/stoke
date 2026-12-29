//! End-to-end integration tests for Phase 5 Wave 4 (`T5.6` CP Git & `T5.7` AI / MCP Inbox + Token Manager).
//!
//! Verifies:
//! 1. Streamable HTTP `/mcp` `upsert_entry(status="published")` under `draft_only_policy: true`
//!    downgrades to `in_review`, stays 404 on public route, lands in `GET /cp/ai-inbox`, and
//!    `POST /cp/ai/reviews/{id}/approve` publishes it (`200 OK` on public route + immediate
//!    `EditorialReviewUpdated` & `EntrySaved` Reverb broadcasts + 409 on duplicate approve).
//! 2. `POST /cp/ai/reviews/{id}/reject` cleanly discards newly created AI drafts from disk AND
//!    reverts edits made to existing drafts back to their captured baseline snapshot.
//! 3. Token lifecycle: `POST /cp/settings/tokens` returns plaintext strictly once with
//!    `Cache-Control: private, no-store`, subsequent `GET /cp/settings/tokens` never contains
//!    plaintext or SHA-256 hash, Bearer auth works on `/mcp`, live `PUT /cp/settings/tokens/policy`
//!    updates enforcement immediately, and `DELETE /cp/settings/tokens/{id}` immediately causes
//!    `/mcp` to return `401 Unauthorized`.
//! 4. CP Git routes (`GET /cp/git`, `GET /cp/git/diff`, `POST /cp/git/commit`) enforce the
//!    allowlist/blocklist (blocking `.env` & path traversal with `422`) and commit allowlisted
//!    content attributed to the authenticated editor.
//! 5. Fail-closed RBAC: unauthorized users receive `403 Forbidden` across `/cp/git*`,
//!    `/cp/ai-inbox`, `/cp/ai/reviews/*`, and `/cp/settings/tokens*`.

use std::fs;
use std::path::Path;
use std::process::Command;

use app::events::{EditorialReviewUpdated, EntrySaved, McpActionLogged};
use app::http::middleware::mcp_auth::hash_pat;
use app::models::{EditorialReview, Role, User};
use laravel::Application;
use laravel::broadcast;
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use tempfile::TempDir;

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&path, content).expect("write fixture file");
}

fn build_workspace(draft_only_policy: bool) -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    write_file(
        root,
        "config/stoke.yaml",
        &format!(
            r#"
brand:
  name: Fieldnotes Journal
  cp_prefix: /cp
mcp:
  enabled: true
  http_path: /mcp
  allowed_origins:
    - http://127.0.0.1:8000
    - http://localhost:8000
  draft_only_policy: {draft_only_policy}
  rate_limit_rpm: 120
git:
  enabled: true
  branch: main
  auto_commit: false
sites:
  - handle: default
    name: Fieldnotes Journal
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
"#
        ),
    );

    write_file(
        root,
        "blueprints/collections/articles/article.yaml",
        r#"
handle: article
title: Article
sections:
  main:
    display: Content
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: summary
        display: Summary
        type: textarea
      - handle: seo_title
        display: SEO Title
        type: text
      - handle: seo_description
        display: SEO Description
        type: textarea
"#,
    );

    write_file(
        root,
        "content/collections/articles/collection.yaml",
        r#"
title: Articles
route: /articles/{slug}
template: articles/show.html
default_blueprint: collections/articles/article
"#,
    );

    write_file(
        root,
        "content/collections/articles/existing-draft.md",
        r#"---
id: 01JW4EXISTDRAFT00000000001
blueprint: collections/articles/article
slug: existing-draft
status: draft
title: Original Draft Title
summary: Original draft summary before AI edit.
---

Original draft body paragraph.
"#,
    );

    write_file(
        root,
        "content/collections/articles/welcome.md",
        r#"---
id: 01JW4WELCOME00000000000001
blueprint: collections/articles/article
slug: welcome
status: published
title: Welcome to Fieldnotes
summary: Published welcome entry.
---

Published welcome body.
"#,
    );

    write_file(
        root,
        "templates/articles/show.html",
        "<!doctype html><html><head><title>{{ entry.title }}</title></head><body><h1>{{ entry.title }}</h1><p>{{ entry.summary }}</p></body></html>",
    );

    dir
}

fn build_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("APP_URL", "http://localhost:8000"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-w4-test"),
            ("REVERB_APP_KEY", "stoke-w4-key"),
            ("REVERB_APP_SECRET", "stoke-w4-secret"),
            ("REVERB_HOST", "127.0.0.1"),
            ("REVERB_PORT", "8080"),
            ("REVERB_SCHEME", "http"),
        ])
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

async fn create_super_admin() -> laravel::Result<User> {
    let user = create!(User {
        name: "Samira Malik",
        email: "samira@fieldnotes.dev",
        password: "super-secret-password-123",
        is_super_admin: true,
    })
    .await?;
    Ok(user)
}

fn parse_mcp_http_payload(body: &str) -> Value {
    let trimmed = body.trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).expect("valid JSON response body");
    }
    for line in trimmed.lines() {
        if let Some(data) = line.strip_prefix("data:") {
            let candidate = data.trim();
            if candidate.starts_with('{') {
                return serde_json::from_str(candidate).expect("valid JSON inside SSE data frame");
            }
        }
    }
    panic!("expected JSON-RPC payload in HTTP response body, got:\n{body}");
}

fn mcp_post(app: &Application, body: &Value) -> laravel::testing::TestRequest {
    app.post("/mcp")
        .json(body)
        .header("Host", "localhost:8000")
        .header("Origin", "http://localhost:8000")
        .header("Accept", "application/json, text/event-stream")
}

async fn initialize_mcp_session(app: &Application, bearer: &str) -> String {
    let init_resp = mcp_post(
        app,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "wave4-integration-bot", "version": "1.0.0" }
            }
        }),
    )
    .header("Authorization", format!("Bearer {bearer}"))
    .await;
    init_resp.assert_ok();
    let session_id = init_resp
        .header("mcp-session-id")
        .expect("Mcp-Session-Id header")
        .to_owned();

    let notif = mcp_post(
        app,
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    )
    .header("Authorization", format!("Bearer {bearer}"))
    .header("Mcp-Session-Id", &session_id)
    .await;
    assert_eq!(notif.status().as_u16(), 202);
    session_id
}

async fn call_mcp_tool(
    app: &Application,
    bearer: &str,
    session_id: &str,
    id: u64,
    tool_name: &str,
    arguments: Value,
) -> Value {
    let resp = mcp_post(
        app,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments,
            }
        }),
    )
    .header("Authorization", format!("Bearer {bearer}"))
    .header("Mcp-Session-Id", session_id)
    .await;
    resp.assert_ok();
    let rpc = parse_mcp_http_payload(&resp.text());
    let text = rpc["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected tool text payload in {rpc}"));
    serde_json::from_str(text).expect("tool JSON text")
}

fn init_git_repo(root: &Path) {
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_AUTHOR_NAME", "Initial Author")
            .env("GIT_AUTHOR_EMAIL", "init@fieldnotes.dev")
            .env("GIT_COMMITTER_NAME", "Initial Author")
            .env("GIT_COMMITTER_EMAIL", "init@fieldnotes.dev")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.name", "Initial Author"]);
    run(&["config", "user.email", "init@fieldnotes.dev"]);
    run(&["add", "."]);
    run(&["commit", "-m", "initial fixture commit"]);
}

#[laravel::test]
async fn mcp_draft_only_upsert_lands_in_ai_inbox_and_approve_publishes_live() -> laravel::Result<()>
{
    let dir = build_workspace(true);
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;
        let broadcasts = broadcast::fake();

        // 1. Mint a PAT via CP Token Manager (`POST /cp/settings/tokens`).
        let create_resp = app
            .post("/cp/settings/tokens")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "name": "editorial-bot",
                "scopes": ["mcp:read", "mcp:write", "mcp:publish"],
                "draftOnly": false,
                "expiresInDays": 90,
                "rateLimitRpm": 60
            }))
            .await;
        create_resp.assert_created();
        assert!(
            create_resp
                .header("cache-control")
                .is_some_and(|v| v.contains("no-store"))
        );
        let create_json: Value = create_resp.json();
        let plaintext = create_json["token"]
            .as_str()
            .expect("plaintext PAT returned once")
            .to_owned();
        assert!(plaintext.starts_with("stoke_pat_"));

        // 2. Call Streamable HTTP `/mcp` `upsert_entry` requesting `status: "published"`.
        let session_id = initialize_mcp_session(&app, &plaintext).await;
        let tool_payload = call_mcp_tool(
            &app,
            &plaintext,
            &session_id,
            2,
            "upsert_entry",
            json!({
                "collection": "articles",
                "slug": "q4-launch-notes",
                "status": "published",
                "data": {
                    "title": "Q4 Product Launch Notes",
                    "summary": "AI-authored summary held by Draft-Only Policy."
                },
                "body_markdown": "## Highlights\n\nZero-JS flat-file publishing."
            }),
        )
        .await;

        assert_eq!(tool_payload["policy_downgraded_to_draft"], true);
        assert_eq!(tool_payload["status"], "in_review");
        let review_id = tool_payload["editorial_review_id"]
            .as_i64()
            .expect("editorial_review_id recorded");

        // 3. Public route MUST still return 404 while held in review!
        let before_public = app.get("/articles/q4-launch-notes").await;
        before_public.assert_not_found();

        // 4. `GET /cp/ai-inbox` shows the MCP activity timeline + pending draft review.
        let inbox_resp = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        inbox_resp.assert_ok();
        let inbox_json: Value = inbox_resp.json();
        assert_eq!(inbox_json["summary"]["heldCount"], 1);
        assert_eq!(inbox_json["summary"]["draftOnlyPolicy"], true);

        let reviews = inbox_json["reviews"].as_array().expect("reviews array");
        let pending = reviews
            .iter()
            .find(|r| r["id"].as_i64() == Some(review_id))
            .expect("held review present in AI Inbox");
        assert_eq!(pending["status"], "in_review");
        assert_eq!(pending["entryTitle"], "Q4 Product Launch Notes");
        assert_eq!(pending["isAiAuthored"], true);
        assert_eq!(pending["isNewEntry"], true);
        assert_eq!(pending["afterData"]["title"], "Q4 Product Launch Notes");
        assert_eq!(pending["canApprove"], true);

        let activity = inbox_json["activity"].as_array().expect("activity array");
        assert!(activity.iter().any(|row| {
            row["toolName"] == "upsert_entry"
                && row["statusKind"] == "held"
                && row["transportBadge"] == "HTTP PAT: editorial-bot"
        }));

        // `McpActionLogged` & initial `EditorialReviewUpdated` broadcast on `private-cp.ai.inbox`.
        broadcasts.assert_broadcasted::<McpActionLogged>();
        broadcasts.assert_broadcasted::<EditorialReviewUpdated>();

        // 5. Approve via `POST /cp/ai/reviews/{id}/approve`.
        let approve_resp = app
            .post(format!("/cp/ai/reviews/{review_id}/approve"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "feedback": "Looks great, shipping." }))
            .await;
        approve_resp.assert_ok();
        let approve_json: Value = approve_resp.json();
        assert_eq!(approve_json["ok"], true);
        assert_eq!(approve_json["status"], "approved");

        // Broadcasts fired immediately for live CP updates.
        broadcasts.assert_broadcasted::<EditorialReviewUpdated>();
        broadcasts.assert_broadcasted::<EntrySaved>();

        // 6. Public route now returns `200 OK` with rendered HTML!
        let after_public = app.get("/articles/q4-launch-notes").await;
        after_public.assert_ok();
        assert!(after_public.text().contains("Q4 Product Launch Notes"));

        // 7. Duplicate approve is rejected cleanly with `409 Conflict`.
        let dup_approve = app
            .post(format!("/cp/ai/reviews/{review_id}/approve"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(dup_approve.status().as_u16(), 409);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn ai_inbox_reject_discards_new_draft_and_reverts_existing_draft() -> laravel::Result<()> {
    let dir = build_workspace(true);
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;
        let broadcasts = broadcast::fake();

        let create_resp = app
            .post("/cp/settings/tokens")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "name": "reject-test-bot",
                "scopes": ["mcp:read", "mcp:write", "mcp:publish"],
                "expiresInDays": 30
            }))
            .await;
        create_resp.assert_created();
        let plaintext = create_resp.json()["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let session_id = initialize_mcp_session(&app, &plaintext).await;

        // Case A: Brand-new AI draft -> Reject & Discard deletes file from disk.
        let new_payload = call_mcp_tool(
            &app,
            &plaintext,
            &session_id,
            10,
            "upsert_entry",
            json!({
                "collection": "articles",
                "slug": "unwanted-ai-draft",
                "status": "published",
                "data": {
                    "title": "Unwanted AI Draft",
                    "summary": "Should be discarded."
                }
            }),
        )
        .await;
        let new_review_id = new_payload["editorial_review_id"].as_i64().unwrap();
        let new_rel = new_payload["source_path"].as_str().unwrap();
        assert!(dir.path().join(new_rel).exists());

        let reject_new = app
            .post(format!("/cp/ai/reviews/{new_review_id}/reject"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "reason": "Off-topic draft." }))
            .await;
        reject_new.assert_ok();
        let reject_new_json: Value = reject_new.json();
        assert_eq!(reject_new_json["action"], "discarded");
        assert!(!dir.path().join(new_rel).exists());
        broadcasts.assert_broadcasted::<EditorialReviewUpdated>();

        // Case B: Edit to existing draft entry -> captures baseline revision & Reject reverts cleanly.
        let edit_payload = call_mcp_tool(
            &app,
            &plaintext,
            &session_id,
            11,
            "upsert_entry",
            json!({
                "id": "01JW4EXISTDRAFT00000000001",
                "collection": "articles",
                "slug": "existing-draft",
                "status": "published",
                "data": {
                    "title": "AI Proposed Replacement Title",
                    "summary": "AI rewritten summary."
                },
                "body_markdown": "AI rewritten body."
            }),
        )
        .await;
        let edit_review_id = edit_payload["editorial_review_id"].as_i64().unwrap();

        // Confirm `GET /cp/ai-inbox` exposes both `beforeData` and `afterData` for `FieldDiffViewer`.
        let inbox = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        inbox.assert_ok();
        let inbox_json: Value = inbox.json();
        let edit_review = inbox_json["reviews"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"].as_i64() == Some(edit_review_id))
            .expect("edit review in inbox");
        assert_eq!(edit_review["isNewEntry"], false);
        assert_eq!(edit_review["beforeData"]["title"], "Original Draft Title");
        assert_eq!(
            edit_review["afterData"]["title"],
            "AI Proposed Replacement Title"
        );

        let reject_edit = app
            .post(format!("/cp/ai/reviews/{edit_review_id}/reject"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "reason": "Keep original copy." }))
            .await;
        reject_edit.assert_ok();
        assert_eq!(reject_edit.json()["action"], "reverted");

        // Verify disk content restored cleanly to original draft title & status.
        let restored_md = fs::read_to_string(
            dir.path()
                .join("content/collections/articles/existing-draft.md"),
        )?;
        assert!(restored_md.contains("Original Draft Title"));
        assert!(!restored_md.contains("AI Proposed Replacement Title"));
        assert!(restored_md.contains("status: draft"));

        let row = EditorialReview::find(edit_review_id).await?.unwrap();
        assert_eq!(row.status, "rejected");
        assert_eq!(row.feedback.as_deref(), Some("Keep original copy."));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn mcp_token_lifecycle_never_leaks_secrets_and_revocation_cuts_off_immediately()
-> laravel::Result<()> {
    let dir = build_workspace(true);
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;

        // 1. Mint PAT.
        let create_resp = app
            .post("/cp/settings/tokens")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "name": "docs-sync",
                "scopes": ["mcp:read", "mcp:write", "mcp:publish"],
                "draftOnly": false,
                "expiresInDays": 30,
                "rateLimitRpm": 45
            }))
            .await;
        create_resp.assert_created();
        assert!(
            create_resp
                .header("cache-control")
                .is_some_and(|v| v.contains("no-store"))
        );
        let create_json: Value = create_resp.json();
        let plaintext = create_json["token"].as_str().unwrap().to_owned();
        let expected_hash = hash_pat(&plaintext);
        let token_id = create_json["record"]["id"].as_i64().unwrap();

        // 2. Subsequent `GET /cp/settings/tokens` MUST NEVER contain plaintext or SHA-256 hash,
        //    and MUST emit `Cache-Control: private, no-store` on both API & Inertia responses.
        let list_resp = app
            .get("/cp/settings/tokens")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        list_resp.assert_ok();
        assert!(
            list_resp
                .header("cache-control")
                .is_some_and(|v| v.contains("no-store"))
        );
        let list_text = list_resp.text();
        assert!(!list_text.contains(&plaintext));
        assert!(!list_text.contains(&expected_hash));
        assert!(list_text.contains("docs-sync"));

        let html_tokens_resp = app.get("/cp/settings/tokens").acting_as(&admin).await;
        html_tokens_resp.assert_ok();
        assert!(
            html_tokens_resp
                .header("cache-control")
                .is_some_and(|v| v.contains("no-store"))
        );

        // 3. Token authenticates cleanly on Streamable HTTP `/mcp`.
        let session_id = initialize_mcp_session(&app, &plaintext).await;

        // 4. Toggle live Draft-only policy OFF via `PUT /cp/settings/tokens/policy` and verify
        //    the `mcp:publish` token can now publish directly without restart (note: token was
        //    created while site policy was ON so `token_row.draft_only` was forced true — create
        //    a fresh non-draft-only token after disabling policy to verify live switch).
        let policy_resp = app
            .put("/cp/settings/tokens/policy")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "draftOnlyPolicy": false }))
            .await;
        policy_resp.assert_ok();
        assert_eq!(policy_resp.json()["draftOnlyPolicy"], false);

        let direct_tok_resp = app
            .post("/cp/settings/tokens")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "name": "direct-publisher",
                "scopes": ["mcp:read", "mcp:write", "mcp:publish"],
                "draftOnly": false
            }))
            .await;
        direct_tok_resp.assert_created();
        let direct_pat = direct_tok_resp.json()["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let direct_sid = initialize_mcp_session(&app, &direct_pat).await;
        let direct_out = call_mcp_tool(
            &app,
            &direct_pat,
            &direct_sid,
            20,
            "upsert_entry",
            json!({
                "collection": "articles",
                "slug": "live-direct-publish",
                "status": "published",
                "data": { "title": "Direct Live Article" }
            }),
        )
        .await;
        assert_eq!(direct_out["policy_downgraded_to_draft"], false);
        assert_eq!(direct_out["status"], "published");

        // 5. Revoke first PAT -> immediate next `/mcp` request returns `401 Unauthorized`!
        let del_resp = app
            .delete(format!("/cp/settings/tokens/{token_id}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        del_resp.assert_ok();

        let after_revoke = mcp_post(
            &app,
            &json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "tools/list",
                "params": {}
            }),
        )
        .header("Authorization", format!("Bearer {plaintext}"))
        .header("Mcp-Session-Id", &session_id)
        .await;
        after_revoke.assert_unauthorized();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn cp_git_endpoints_enforce_allowlist_and_commit_with_editor_attribution()
-> laravel::Result<()> {
    let dir = build_workspace(true);
    init_git_repo(dir.path());
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;

        // Modify an allowlisted flat file AND create a blocked `.env` file.
        write_file(
            dir.path(),
            "content/collections/articles/welcome.md",
            r#"---
id: 01JW4WELCOME00000000000001
blueprint: collections/articles/article
slug: welcome
status: published
title: Welcome to Fieldnotes (Updated)
summary: Updated welcome copy.
---

Published welcome body with fresh paragraph.
"#,
        );
        write_file(dir.path(), ".env", "SECRET_KEY=never_commit_me\n");

        // 1. `GET /cp/git` reports only allowlisted changes (never `.env`).
        let git_resp = app
            .get("/cp/git")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        git_resp.assert_ok();
        let git_json: Value = git_resp.json();
        assert_eq!(git_json["summary"]["isRepo"], true);
        let changes = git_json["changes"].as_array().expect("changes array");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0]["path"], "content/collections/articles/welcome.md");

        // 2. `GET /cp/git/diff` serves allowlisted file diff and rejects `.env` / traversal with 422.
        let ok_diff = app
            .get("/cp/git/diff?path=content/collections/articles/welcome.md")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        ok_diff.assert_ok();
        assert!(
            ok_diff.json()["diff"]["unified"]
                .as_str()
                .unwrap_or("")
                .contains("Welcome to Fieldnotes (Updated)")
        );

        let blocked_env_diff = app
            .get("/cp/git/diff?path=.env")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        blocked_env_diff.assert_unprocessable();

        let blocked_trav_diff = app
            .get("/cp/git/diff?path=../etc/passwd")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        blocked_trav_diff.assert_unprocessable();

        // 3. `POST /cp/git/commit` rejects `.env` and pathspec wildcard globs with 422.
        let bad_commit = app
            .post("/cp/git/commit")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "paths": [".env"],
                "message": "oops secret"
            }))
            .await;
        bad_commit.assert_unprocessable();

        let glob_commit = app
            .post("/cp/git/commit")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "paths": ["content/*"],
                "message": "wildcard injection attempt"
            }))
            .await;
        glob_commit.assert_unprocessable();

        // 4. `POST /cp/git/commit` cleanly commits allowlisted content with authenticated attribution.
        let good_commit = app
            .post("/cp/git/commit")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "paths": ["content/collections/articles/welcome.md"],
                "message": "content: refresh welcome article"
            }))
            .await;
        good_commit.assert_ok();
        let commit_json: Value = good_commit.json();
        assert_eq!(commit_json["ok"], true);
        assert_eq!(commit_json["commit"]["summary"], "content: refresh welcome article");

        // 5. Subsequent `GET /cp/git` has zero remaining changes and lists the new commit by Samira Malik.
        let after_resp = app
            .get("/cp/git")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        after_resp.assert_ok();
        let after_json: Value = after_resp.json();
        assert_eq!(after_json["changes"].as_array().unwrap().len(), 0);
        let commits = after_json["commits"].as_array().unwrap();
        assert_eq!(commits[0]["summary"], "content: refresh welcome article");
        assert_eq!(commits[0]["authorName"], "Samira Malik");
        assert_eq!(commits[0]["authorEmail"], "samira@fieldnotes.dev");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn unauthorized_users_receive_403_across_git_ai_inbox_reviews_and_tokens()
-> laravel::Result<()> {
    let dir = build_workspace(true);
    init_git_repo(dir.path());
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;
        let unpriv_role = create!(Role {
            handle: "reader_only",
            title: "Reader",
            permissions: json!(["entries.view:articles"]),
        })
        .await?;
        let unpriv = create!(User {
            name: "No Access User",
            email: "noaccess@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&unpriv, &unpriv_role).await?;

        // Seed one token and one pending review as admin so we can test 403 on concrete IDs.
        let tok_res = app
            .post("/cp/settings/tokens")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "name": "seeded-token",
                "scopes": ["mcp:read", "mcp:write", "mcp:publish"]
            }))
            .await;
        tok_res.assert_created();
        let tok_json: Value = tok_res.json();
        let tok_id = tok_json["record"]["id"].as_i64().unwrap();
        let pat = tok_json["token"].as_str().unwrap().to_owned();

        let sid = initialize_mcp_session(&app, &pat).await;
        let up = call_mcp_tool(
            &app,
            &pat,
            &sid,
            5,
            "upsert_entry",
            json!({
                "collection": "articles",
                "slug": "rbac-held-draft",
                "status": "published",
                "data": { "title": "RBAC Test Draft" }
            }),
        )
        .await;
        let review_id = up["editorial_review_id"].as_i64().unwrap();

        // Git endpoints -> 403
        app.get("/cp/git")
            .acting_as(&unpriv)
            .header("accept", "application/json")
            .await
            .assert_forbidden();
        app.get("/cp/git/diff?path=content/collections/articles/welcome.md")
            .acting_as(&unpriv)
            .header("accept", "application/json")
            .await
            .assert_forbidden();
        app.post("/cp/git/commit")
            .acting_as(&unpriv)
            .header("accept", "application/json")
            .json(json!({ "paths": ["content/collections/articles/welcome.md"], "message": "nope" }))
            .await
            .assert_forbidden();

        // AI Inbox & Review actions -> 403
        app.get("/cp/ai-inbox")
            .acting_as(&unpriv)
            .header("accept", "application/json")
            .await
            .assert_forbidden();
        app.post(format!("/cp/ai/reviews/{review_id}/approve"))
            .acting_as(&unpriv)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();
        app.post(format!("/cp/ai/reviews/{review_id}/reject"))
            .acting_as(&unpriv)
            .header("accept", "application/json")
            .json(json!({ "reason": "nope" }))
            .await
            .assert_forbidden();

        // MCP Token manager endpoints -> 403
        app.get("/cp/settings/tokens")
            .acting_as(&unpriv)
            .header("accept", "application/json")
            .await
            .assert_forbidden();
        app.post("/cp/settings/tokens")
            .acting_as(&unpriv)
            .header("accept", "application/json")
            .json(json!({ "name": "evil", "scopes": ["mcp:read"] }))
            .await
            .assert_forbidden();
        app.delete(format!("/cp/settings/tokens/{tok_id}"))
            .acting_as(&unpriv)
            .header("accept", "application/json")
            .await
            .assert_forbidden();
        app.put("/cp/settings/tokens/policy")
            .acting_as(&unpriv)
            .header("accept", "application/json")
            .json(json!({ "draftOnlyPolicy": false }))
            .await
            .assert_forbidden();

        // Viewer with `ai.view` ONLY can read `/cp/ai-inbox` but MUST still get 403 on approve/reject & tokens!
        let viewer_role = create!(Role {
            handle: "ai_viewer",
            title: "AI Viewer",
            permissions: json!(["ai.view", "git.view"]),
        })
        .await?;
        let viewer = create!(User {
            name: "Viewer Only",
            email: "viewer@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&viewer, &viewer_role).await?;

        app.get("/cp/ai-inbox")
            .acting_as(&viewer)
            .header("accept", "application/json")
            .await
            .assert_ok();
        app.get("/cp/git")
            .acting_as(&viewer)
            .header("accept", "application/json")
            .await
            .assert_ok();
        app.post("/cp/git/commit")
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({ "paths": ["content/collections/articles/welcome.md"], "message": "nope" }))
            .await
            .assert_forbidden();
        // Non-enumeration oracle fix: viewer lacking `entries.view:articles` receives `404`
        // (not `403` with collection handle) on review approval/rejection.
        app.post(format!("/cp/ai/reviews/{review_id}/approve"))
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_not_found();
        app.post(format!("/cp/ai/reviews/{review_id}/reject"))
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_not_found();
        app.get("/cp/settings/tokens")
            .acting_as(&viewer)
            .header("accept", "application/json")
            .await
            .assert_forbidden();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn stdio_draft_only_upsert_records_editorial_review_and_audit_log_for_ai_inbox()
-> laravel::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let dir = build_workspace(false);
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;
        let state = laravel::resolve::<app::state::AppState>().await?;
        let server = app::console::build_mcp_server_from_state(&state, false, true)
            .await
            .expect("build draft-only stdio MCP server");

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let serve_handle = tokio::spawn(async move {
            server
                .serve_transport(server_io)
                .await
                .expect("serve stdio transport");
        });

        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut reader = BufReader::new(client_read);

        let send_and_read = async |writer: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
                                   rdr: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
                                   msg: Value| -> Value {
            writer
                .write_all(format!("{msg}\n").as_bytes())
                .await
                .unwrap();
            writer.flush().await.unwrap();
            let mut line = String::new();
            rdr.read_line(&mut line).await.unwrap();
            serde_json::from_str(line.trim()).expect("valid JSON-RPC response")
        };

        let init_resp = send_and_read(
            &mut client_write,
            &mut reader,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": { "name": "local-stdio-agent", "version": "1.0.0" }
                }
            }),
        )
        .await;
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "stoke");

        client_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();
        client_write.flush().await.unwrap();

        let upsert_resp = send_and_read(
            &mut client_write,
            &mut reader,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "upsert_entry",
                    "arguments": {
                        "collection": "articles",
                        "slug": "local-stdio-draft",
                        "status": "published",
                        "data": {
                            "title": "Local Stdio Draft Article",
                            "summary": "Authored over local stdio with --draft-only."
                        },
                        "body_markdown": "Body authored over stdio."
                    }
                }
            }),
        )
        .await;

        drop(client_write);
        drop(reader);
        serve_handle.await.unwrap();

        let text = upsert_resp["result"]["content"][0]["text"]
            .as_str()
            .expect("tool text result");
        let tool_payload: Value = serde_json::from_str(text).expect("tool JSON payload");
        assert_eq!(tool_payload["status"], "in_review");
        assert_eq!(tool_payload["policy_downgraded_to_draft"], true);
        let review_id = tool_payload["editorial_review_id"]
            .as_i64()
            .expect("stdio draft-only upsert must persist an editorial_reviews row");

        // Verify /cp/ai-inbox shows both the pending review and the local stdio activity row.
        let inbox_resp = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        inbox_resp.assert_ok();
        let inbox: Value = inbox_resp.json();
        let reviews = inbox["reviews"].as_array().expect("reviews array");
        assert!(
            reviews.iter().any(|r| {
                r["id"].as_i64() == Some(review_id)
                    && r["status"].as_str() == Some("in_review")
                    && r["entrySlug"].as_str() == Some("local-stdio-draft")
            }),
            "expected stdio review in /cp/ai-inbox, got: {reviews:#?}"
        );
        let activity = inbox["activity"].as_array().expect("activity array");
        assert!(
            activity.iter().any(|a| {
                a["transport"].as_str() == Some("stdio")
                    && a["actorLabel"].as_str() == Some("stdio")
                    && a["toolName"].as_str() == Some("upsert_entry")
                    && a["statusKind"].as_str() == Some("held")
                    && a["linkedReviewId"].as_i64() == Some(review_id)
            }),
            "expected stdio audit activity in /cp/ai-inbox, got: {activity:#?}"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn ai_inbox_and_git_stay_bounded_without_n_plus_one_with_over_500_audit_rows()
-> laravel::Result<()> {
    use std::sync::{Arc, Mutex};
    use app::models::AuditLog;

    const SEED_ARTICLE_ID: &str = "01JW4WELCOME00000000000001";

    let dir = build_workspace(true);
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;

        // Mint 1 active PAT and seed a baseline revision so reviews reference real rows.
        let tok_res = app
            .post("/cp/settings/tokens")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "name": "scale-agent",
                "scopes": ["mcp:read", "mcp:write"],
                "draftOnly": true
            }))
            .await;
        tok_res.assert_created();
        let token_id = tok_res.json()["record"]["id"].as_i64().unwrap();

        let state = laravel::resolve::<app::state::AppState>().await?;
        let base_entry = state
            .content_store
            .load()
            .entries_by_id
            .get(SEED_ARTICLE_ID)
            .cloned()
            .expect("seed entry");
        let base_yaml = state
            .content_store
            .serialize_entry_snapshot(&base_entry)
            .expect("serialize snapshot");
        let base_rev = create!(app::models::Revision {
            entry_id: SEED_ARTICLE_ID,
            collection: "articles",
            site: "default",
            content_hash: base_entry.content_hash.clone(),
            yaml_snapshot: base_yaml,
            author_id: Some(admin.id),
            message: Some("Baseline".to_owned()),
        })
        .await?;

        // Seed 520 MCP audit rows + 20 non-MCP rows, 40 decided reviews, and 5 pending reviews
        // inside a single transaction for fast test execution.
        db::transaction(async move |_tx| {
            let actor_ref = format!("mcp_token:{token_id}");
            for i in 0..520 {
                let target = "content/collections/articles/welcome.md".to_owned();
                let summary = format!("MCP call #{i}");
                let outcome = if i < 5 { "error" } else { "ok" };
                create!(AuditLog {
                    actor_type: "mcp_agent",
                    actor_id: Some(actor_ref.clone()),
                    transport: Some("streamable_http".to_owned()),
                    action: "mcp.tool.upsert_entry",
                    target_path: Some(target),
                    diff_summary: Some(summary),
                    before_hash: None,
                    after_hash: None,
                    outcome: outcome,
                    duration_ms: Some(12),
                })
                .await?;
            }
            for i in 0..20 {
                create!(AuditLog {
                    actor_type: "human",
                    actor_id: Some(admin.id.to_string()),
                    transport: Some("cp".to_owned()),
                    action: "cp.entries.update",
                    target_path: Some("content/collections/articles/welcome.md".to_owned()),
                    diff_summary: Some(format!("Human edit #{i}")),
                    before_hash: None,
                    after_hash: None,
                    outcome: "ok",
                    duration_ms: None,
                })
                .await?;
            }
            for i in 0..40 {
                create!(EditorialReview {
                    entry_id: SEED_ARTICLE_ID,
                    collection: "articles",
                    site: "default",
                    status: "approved",
                    author_id: Some(admin.id),
                    reviewer_id: Some(admin.id),
                    notes: Some(format!("Decided review #{i}")),
                    base_revision_id: Some(base_rev.id),
                })
                .await?;
            }
            for i in 0..5 {
                create!(EditorialReview {
                    entry_id: SEED_ARTICLE_ID,
                    collection: "articles",
                    site: "default",
                    status: "in_review",
                    author_id: Some(admin.id),
                    reviewer_id: None,
                    notes: Some(format!("Pending review #{i} (actor: {actor_ref})")),
                    base_revision_id: Some(base_rev.id),
                })
                .await?;
            }
            Ok::<_, laravel::Error>(())
        })
        .await?;

        // Record every SQL statement executed during `GET /cp/ai-inbox`.
        let executed_sql: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sql_log = Arc::clone(&executed_sql);
        db::listen(move |info| {
            sql_log.lock().unwrap().push(info.sql.clone());
        });

        let inbox_resp = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        inbox_resp.assert_ok();
        let inbox: Value = inbox_resp.json();

        assert_eq!(inbox["activity"].as_array().unwrap().len(), 150);
        assert_eq!(inbox["summary"]["totalCalls"], 520);
        assert_eq!(inbox["summary"]["totalCallsToday"], 520);
        assert_eq!(inbox["summary"]["failedCount"], 5);
        assert_eq!(inbox["summary"]["passedCount"], 515);
        assert_eq!(inbox["summary"]["heldCount"], 5);
        // 5 pending + capped 25 decided = 30 reviews total.
        assert_eq!(inbox["reviews"].as_array().unwrap().len(), 30);
        assert_eq!(inbox["activity"][0]["actorLabel"], "scale-agent");

        let inbox_queries = executed_sql.lock().unwrap().clone();
        let audit_selects: Vec<&String> = inbox_queries
            .iter()
            .filter(|q| q.contains("audit_logs") && !q.to_ascii_uppercase().contains("COUNT("))
            .collect();
        assert!(
            !audit_selects.is_empty()
                && audit_selects
                    .iter()
                    .all(|q| q.to_ascii_uppercase().contains("LIMIT")),
            "audit_logs queries on /cp/ai-inbox MUST be LIMIT-bounded: {audit_selects:#?}"
        );
        let revision_selects: Vec<&String> = inbox_queries
            .iter()
            .filter(|q| q.contains("revisions"))
            .collect();
        assert!(
            revision_selects.len() <= 1,
            "revisions must be batch-loaded in at most 1 query (no N+1): {revision_selects:#?}"
        );

        // Also verify `GET /cp/git` bounds its `audit_logs` query with LIMIT even with 520 rows.
        executed_sql.lock().unwrap().clear();
        let git_resp = app
            .get("/cp/git")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        git_resp.assert_ok();
        let git_queries = executed_sql.lock().unwrap().clone();
        let git_audit_selects: Vec<&String> = git_queries
            .iter()
            .filter(|q| q.contains("audit_logs"))
            .collect();
        assert!(
            git_audit_selects
                .iter()
                .all(|q| q.to_ascii_uppercase().contains("LIMIT")),
            "audit_logs queries on /cp/git MUST be LIMIT-bounded: {git_audit_selects:#?}"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn unassigned_mcp_draft_review_enforces_review_rbac_and_prevalidates_before_claim()
-> laravel::Result<()> {
    let dir = build_workspace(true);
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;

        // Publisher with ONLY collection-level publish rights (no `reviews.approve`,
        // `reviews.manage`, `ai.manage`, or `settings.manage`).
        let publish_only_role = create!(Role {
            handle: "articles_publish_only",
            title: "Articles Publisher Only",
            permissions: json!([
                "entries.view:articles",
                "entries.edit:articles",
                "entries.publish:articles"
            ]),
        })
        .await?;
        let publish_only = create!(User {
            name: "Publish Only User",
            email: "pubonly@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&publish_only, &publish_only_role).await?;

        // Authorized reviewer holding both `entries.publish:articles` and `reviews.approve`.
        let reviewer_role = create!(Role {
            handle: "ai_reviewer",
            title: "AI Reviewer",
            permissions: json!(["entries.publish:articles", "reviews.approve"]),
        })
        .await?;
        let ai_reviewer = create!(User {
            name: "Authorized Reviewer",
            email: "aireviewer@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&ai_reviewer, &reviewer_role).await?;

        // Mint PAT and create an unassigned MCP-authored draft review (`author_id = None`,
        // `reviewer_id = None`).
        let tok_res = app
            .post("/cp/settings/tokens")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "name": "rbac-regression-bot",
                "scopes": ["mcp:read", "mcp:write", "mcp:publish"]
            }))
            .await;
        tok_res.assert_created();
        let pat = tok_res.json()["token"].as_str().unwrap().to_owned();
        let sid = initialize_mcp_session(&app, &pat).await;

        let up = call_mcp_tool(
            &app,
            &pat,
            &sid,
            101,
            "upsert_entry",
            json!({
                "collection": "articles",
                "slug": "unassigned-mcp-draft",
                "status": "published",
                "data": {
                    "title": "Unassigned MCP Draft",
                    "summary": "Must require review/AI permission to approve."
                }
            }),
        )
        .await;
        let review_id = up["editorial_review_id"].as_i64().unwrap();
        let entry_id = up["id"].as_str().unwrap().to_owned();
        let source_path = up["source_path"].as_str().unwrap().to_owned();

        let seeded = EditorialReview::find_or_fail(review_id).await?;
        assert!(seeded.workflow_run_id.is_none());
        assert!(seeded.reviewer_id.is_none());

        // 1. User with ONLY `entries.publish:articles` MUST get 403 on BOTH
        //    `POST /cp/ai/reviews/{id}/approve` AND `POST /cp/reviews/{id}/decide` (plus `/reject`).
        app.post(format!("/cp/ai/reviews/{review_id}/approve"))
            .acting_as(&publish_only)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();

        app.post(format!("/cp/ai/reviews/{review_id}/reject"))
            .acting_as(&publish_only)
            .header("accept", "application/json")
            .json(json!({ "reason": "nope" }))
            .await
            .assert_forbidden();

        app.post(format!("/cp/reviews/{review_id}/decide"))
            .acting_as(&publish_only)
            .header("accept", "application/json")
            .json(json!({ "decision": "approved" }))
            .await
            .assert_forbidden();

        let editor_json: Value = app
            .get(format!("/cp/collections/articles/entries/{entry_id}"))
            .acting_as(&publish_only)
            .header("accept", "application/json")
            .await
            .json();
        assert_eq!(editor_json["activeReview"]["canDecide"], false);
        assert_eq!(EditorialReview::find_or_fail(review_id).await?.status, "in_review");

        // 2. Pre-validation before claiming: corrupt required `title` on disk -> `approve` returns
        //    422 WITHOUT flipping `editorial_reviews.status` to `approved`.
        write_file(
            dir.path(),
            &source_path,
            &format!(
                r#"---
id: {entry_id}
blueprint: collections/articles/article
slug: unassigned-mcp-draft
status: in_review
title: ""
summary: Broken required title.
---
"#
            ),
        );
        let state = laravel::resolve::<app::state::AppState>().await?;
        state.content_store.reload_full().await?;

        app.post(format!("/cp/ai/reviews/{review_id}/approve"))
            .acting_as(&ai_reviewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_unprocessable();
        assert_eq!(
            EditorialReview::find_or_fail(review_id).await?.status,
            "in_review",
            "failed pre-validation must not commit editorial_reviews as approved"
        );

        // 3. Restore valid title -> authorized reviewer succeeds cleanly via `/cp/reviews/{id}/decide`.
        write_file(
            dir.path(),
            &source_path,
            &format!(
                r#"---
id: {entry_id}
blueprint: collections/articles/article
slug: unassigned-mcp-draft
status: in_review
title: Unassigned MCP Draft Fixed
summary: Ready to ship.
---
"#
            ),
        );
        state.content_store.reload_full().await?;

        let ok_decide = app
            .post(format!("/cp/reviews/{review_id}/decide"))
            .acting_as(&ai_reviewer)
            .header("accept", "application/json")
            .json(json!({ "decision": "approved" }))
            .await;
        ok_decide.assert_ok();
        assert_eq!(ok_decide.json()["entryStatus"], "published");
        assert_eq!(EditorialReview::find_or_fail(review_id).await?.status, "approved");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave6_settings_ai_roundtrip_is_secret_free_and_enforces_rbac() -> laravel::Result<()> {
    let dir = build_workspace(true);
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;
        let editor_role = create!(Role {
            handle: "editor",
            title: "Editor",
            permissions: json!(["entries.view", "entries.edit"]),
        })
        .await?;
        let editor = create!(User {
            name: "No Settings",
            email: "nosettings@fieldnotes.dev",
            password: "password-123456",
        })
        .await?;
        assign_role(&editor, &editor_role).await?;

        // Unauthorized editor receives 403 on GET & PUT /cp/settings/ai.
        app.get("/cp/settings/ai")
            .acting_as(&editor)
            .header("accept", "application/json")
            .await
            .assert_forbidden();

        app.put("/cp/settings/ai")
            .acting_as(&editor)
            .header("accept", "application/json")
            .json(json!({ "enabled": true }))
            .await
            .assert_forbidden();

        // Admin receives sanitized secret-free Settings/Ai payload.
        let get_resp = app
            .get("/cp/settings/ai")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        get_resp.assert_ok();
        let body: Value = get_resp.json();
        let raw_json = serde_json::to_string(&body).unwrap();
        assert!(!raw_json.contains("api_key"));
        assert!(!raw_json.contains("apiKey"));
        assert!(!raw_json.contains("OPENAI_API_KEY"));
        assert!(!raw_json.contains("ANTHROPIC_API_KEY"));
        assert_eq!(body["aiSettings"]["enabled"], false);
        assert!(body["aiSettings"]["providers"].as_array().is_some_and(|a| !a.is_empty()));

        // Invalid modelTier fails closed with 422.
        app.put("/cp/settings/ai")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "modelTier": "invalid_tier" }))
            .await
            .assert_unprocessable();

        // Valid update writes config/stoke.yaml and reloads live without restart.
        let put_resp = app
            .put("/cp/settings/ai")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "enabled": true,
                "draftOnlyPolicy": false,
                "modelTier": "smartest",
                "embeddingsEnabled": true,
            }))
            .await;
        put_resp.assert_ok();
        let put_body: Value = put_resp.json();
        assert_eq!(put_body["ok"], true);
        assert_eq!(put_body["ai"]["enabled"], true);
        assert_eq!(put_body["ai"]["draftOnlyPolicy"], false);
        assert_eq!(put_body["ai"]["modelTier"], "smartest");
        assert_eq!(put_body["ai"]["embeddingsEnabled"], true);

        let after_resp = app
            .get("/cp/settings/ai")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        after_resp.assert_ok();
        let after_body: Value = after_resp.json();
        assert_eq!(after_body["aiSettings"]["enabled"], true);
        assert_eq!(after_body["aiSettings"]["draftOnlyPolicy"], false);
        assert_eq!(after_body["aiSettings"]["modelTier"], "smartest");
        assert_eq!(after_body["semanticSearch"]["enabled"], true);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave6_ai_proposals_alt_text_and_seo_respect_rbac_and_defer_disk_writes()
-> laravel::Result<()> {
    let dir = build_workspace(true);
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;
        let viewer_role = create!(Role {
            handle: "viewer",
            title: "Viewer",
            permissions: json!(["ai.view", "entries.view"]),
        })
        .await?;
        let viewer = create!(User {
            name: "Viewer Only",
            email: "viewer@fieldnotes.dev",
            password: "password-123456",
        })
        .await?;
        assign_role(&viewer, &viewer_role).await?;

        // Upload a tiny PNG image directly into MediaService with no alt text.
        let state = laravel::resolve::<app::state::AppState>().await?;
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([27, 27, 31, 255]));
        let mut png_bytes = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png_bytes, image::ImageFormat::Png)
            .expect("encode png");
        let uploaded = state
            .media_service
            .upload("stories/photo.png", png_bytes.into_inner(), Some("image/png"))
            .await
            .expect("upload png");
        assert!(
            state
                .media_service
                .get_meta(&uploaded.path)
                .await
                .unwrap()
                .and_then(|m| m.alt)
                .is_none()
        );

        // Bulk alt-text endpoint enforces RBAC (viewer gets 403) and returns 503 when AI disabled.
        app.post("/cp/api/ai/assets/alt-text/bulk")
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({ "folder": "stories", "scope": "missing" }))
            .await
            .assert_forbidden();

        let disabled_resp = app
            .post("/cp/api/ai/assets/alt-text/bulk")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "folder": "stories", "scope": "missing" }))
            .await;
        disabled_resp.assert_status(503);

        // Seed pending alt-text and SEO proposals in operational SQL table `ai_proposals`.
        let alt_proposal = create!(app::models::AiProposal {
            kind: "alt_text",
            status: "pending",
            target_key: uploaded.path.clone(),
            collection: None::<String>,
            site: Some("default".to_owned()),
            payload_json: json!({
                "alt": "Initial AI alt text",
                "model": "gpt-4o-mini",
                "totalTokens": 320
            })
            .to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;

        let seo_proposal = create!(app::models::AiProposal {
            kind: "seo_metadata",
            status: "pending",
            target_key: "01JW4EXISTDRAFT00000000001".to_owned(),
            collection: Some("articles".to_owned()),
            site: Some("default".to_owned()),
            payload_json: json!({
                "seoTitle": "AI Proposed SEO Title",
                "seoDescription": "AI proposed SEO description for search.",
                "model": "gpt-4o-mini",
                "totalTokens": 450
            })
            .to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;

        // Inbox JSON exposes both staged proposals while disk files remain untouched.
        let inbox_resp = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        inbox_resp.assert_ok();
        let inbox_json: Value = inbox_resp.json();
        assert_eq!(inbox_json["summary"]["altTextProposalsCount"], 1);
        assert_eq!(inbox_json["summary"]["seoProposalsCount"], 1);
        assert_eq!(inbox_json["altTextProposals"][0]["id"], alt_proposal.id);
        assert_eq!(inbox_json["seoProposals"][0]["id"], seo_proposal.id);

        // Unauthorized viewer (no assets.view) gets 404 (non-enumeration) on alt-text approve
        // and does NOT receive altTextProposals in GET /cp/ai-inbox.
        let viewer_inbox = app
            .get("/cp/ai-inbox")
            .acting_as(&viewer)
            .header("accept", "application/json")
            .await;
        viewer_inbox.assert_ok();
        let viewer_inbox_json: Value = viewer_inbox.json();
        assert_eq!(viewer_inbox_json["altTextProposals"].as_array().unwrap().len(), 0);

        app.post(format!("/cp/ai/proposals/{}/approve", alt_proposal.id))
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({ "alt": "nope" }))
            .await
            .assert_status(404);

        app.post("/cp/ai/proposals/approve-all")
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({ "kind": "alt_text" }))
            .await
            .assert_forbidden();

        // User with `assets.view` (no `assets.edit`) gets 403 Forbidden (not 404).
        let asset_viewer_role = create!(Role {
            handle: "asset_viewer",
            title: "Asset Viewer",
            permissions: json!(["ai.view", "assets.view"]),
        })
        .await?;
        let asset_viewer = create!(User {
            name: "Asset Viewer",
            email: "assetviewer@fieldnotes.dev",
            password: "password-123456",
        })
        .await?;
        assign_role(&asset_viewer, &asset_viewer_role).await?;
        app.post(format!("/cp/ai/proposals/{}/approve", alt_proposal.id))
            .acting_as(&asset_viewer)
            .header("accept", "application/json")
            .json(json!({ "alt": "nope" }))
            .await
            .assert_forbidden();

        // P0 #1 RBAC regression: `entries.edit:articles` without `entries.publish` CANNOT
        // approve an SEO proposal targeting a Published entry, and an outsider without
        // `entries.view:articles` gets 404 and sees zero seoProposals.
        let editor_no_pub_role = create!(Role {
            handle: "editor_no_pub",
            title: "Editor No Publish",
            permissions: json!(["ai.view", "entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        let editor_no_pub = create!(User {
            name: "Draft Editor",
            email: "drafteditor@fieldnotes.dev",
            password: "password-123456",
        })
        .await?;
        assign_role(&editor_no_pub, &editor_no_pub_role).await?;

        let pub_entry = state
            .content_store
            .upsert_entry(stoke_core::store::UpsertEntryInput {
                id: Some("01JW4LIVEENTRY000000000002".to_owned()),
                collection: "articles".to_owned(),
                blueprint: Some("article".to_owned()),
                site: Some("default".to_owned()),
                origin_id: None,
                slug: "live-published-article".to_owned(),
                status: stoke_core::schema::EntryStatus::Published,
                published_at: Some(chrono::Utc::now()),
                updated_at: None,
                updated_by: Some("Admin".to_owned()),
                data: indexmap::indexmap! {
                    "title".to_owned() => stoke_core::schema::FieldValue::String("Live Article".to_owned()),
                },
                body_markdown: Some("Live body.".to_owned()),
                expected_etag: None,
                coercion_options: stoke_core::schema::CoercionOptions::default(),
            })
            .await
            .expect("create published entry");

        let live_seo_proposal = create!(app::models::AiProposal {
            kind: "seo_metadata",
            status: "pending",
            target_key: pub_entry.id.clone(),
            collection: Some("articles".to_owned()),
            site: Some("default".to_owned()),
            payload_json: json!({
                "seoTitle": "Mutated Live Title",
                "seoDescription": "Mutated live description."
            })
            .to_string(),
            requested_by_user_id: Some(editor_no_pub.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;

        // Outsider (asset_viewer has zero entries.view) gets 404 (non-enumeration) and 0 seoProposals.
        let outsider_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&asset_viewer)
            .header("accept", "application/json")
            .await
            .json();
        assert_eq!(outsider_inbox["seoProposals"].as_array().unwrap().len(), 0);
        app.post(format!("/cp/ai/proposals/{}/approve", live_seo_proposal.id))
            .acting_as(&asset_viewer)
            .header("accept", "application/json")
            .json(json!({ "seoTitle": "Nope" }))
            .await
            .assert_status(404);

        // Draft-only editor gets 403 Forbidden on published entry SEO approval (P0 #1)!
        app.post(format!("/cp/ai/proposals/{}/approve", live_seo_proposal.id))
            .acting_as(&editor_no_pub)
            .header("accept", "application/json")
            .json(json!({ "seoTitle": "Bypass Attempt" }))
            .await
            .assert_forbidden();

        // Empty-both SEO override is rejected with 422 before claiming the row.
        app.post(format!("/cp/ai/proposals/{}/approve", seo_proposal.id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "seoTitle": "   ", "seoDescription": "" }))
            .await
            .assert_unprocessable();

        // Concurrent double-approve on `alt_proposal` yields strictly 1×200 + 1×409.
        let (r1, r2) = tokio::join!(
            app.post(format!("/cp/ai/proposals/{}/approve", alt_proposal.id))
                .acting_as(&admin)
                .header("accept", "application/json")
                .json(json!({ "alt": "Edited accessible alt text" })),
            app.post(format!("/cp/ai/proposals/{}/approve", alt_proposal.id))
                .acting_as(&admin)
                .header("accept", "application/json")
                .json(json!({ "alt": "Edited accessible alt text" }))
        );
        let mut codes = [r1.status(), r2.status()];
        codes.sort();
        assert_eq!(codes, [200, 409]);

        let meta = state
            .media_service
            .get_meta(&uploaded.path)
            .await
            .expect("read meta")
            .expect("sidecar created");
        assert_eq!(meta.alt.as_deref(), Some("Edited accessible alt text"));

        // Batch `approve-all` honors `overrides` and rejects unsupported kinds with 422.
        app.post("/cp/ai/proposals/approve-all")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "kind": "seo_metadata" }))
            .await
            .assert_unprocessable();

        let bulk_alt_prop = create!(app::models::AiProposal {
            kind: "alt_text",
            status: "pending",
            target_key: uploaded.path.clone(),
            collection: None::<String>,
            site: Some("default".to_owned()),
            payload_json: json!({ "alt": "Unedited AI alt" }).to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;
        let approve_all_resp = app
            .post("/cp/ai/proposals/approve-all")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "kind": "alt_text",
                "overrides": {
                    bulk_alt_prop.id.to_string(): "Human override from Approve all"
                }
            }))
            .await;
        approve_all_resp.assert_ok();
        let approve_all_body: Value = approve_all_resp.json();
        assert_eq!(approve_all_body["approvedCount"], 1);
        assert_eq!(approve_all_body["failedCount"], 0);
        let meta_after_bulk = state
            .media_service
            .get_meta(&uploaded.path)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            meta_after_bulk.alt.as_deref(),
            Some("Human override from Approve all")
        );

        // `GET /cp/assets/file/{*path}` supports byte-range `206 Partial Content` (Safari audio seek).
        let range_resp = app
            .get(format!("/cp/assets/file/{}", uploaded.path))
            .acting_as(&admin)
            .header("range", "bytes=0-3")
            .await;
        range_resp.assert_status(206);
        assert_eq!(range_resp.header("accept-ranges"), Some("bytes"));
        assert!(
            range_resp
                .header("content-range")
                .is_some_and(|v| v.starts_with("bytes 0-3/"))
        );

        // `PUT /cp/assets/meta` rejects combined transcript + segments exceeding 40 KiB so
        // `.meta/*.yaml` can never be written past the 64 KiB read cap.
        let oversized_transcript = "x".repeat(30 * 1024);
        let oversized_segments: Vec<Value> = (0..120)
            .map(|i| {
                json!({
                    "speaker": "Speaker 1",
                    "startSeconds": i as f64,
                    "endSeconds": (i + 1) as f64,
                    "text": "A long transcript segment that pushes combined JSON over 40 KiB.".repeat(3),
                })
            })
            .collect();
        app.put("/cp/assets/meta")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "path": uploaded.path,
                "transcript": oversized_transcript,
                "transcriptSegments": oversized_segments,
            }))
            .await
            .assert_unprocessable();

        // `POST /cp/settings/reindex` rejects malformed JSON (400 Bad Request) instead of
        // silently falling back to an FTS5 reindex.
        app.post("/cp/settings/reindex")
            .acting_as(&admin)
            .header("accept", "application/json")
            .header("content-type", "application/json")
            .body("{invalid-json")
            .await
            .assert_status(400);

        // Admin approves SEO proposal with edited meta fields -> frontmatter updated, body preserved.
        let approve_seo = app
            .post(format!("/cp/ai/proposals/{}/approve", seo_proposal.id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "seoTitle": "Final Human-Reviewed SEO Title",
                "seoDescription": "Final meta description."
            }))
            .await;
        approve_seo.assert_ok();
        let graph = state.content_store.load();
        let updated_entry = graph
            .entries_by_id
            .get("01JW4EXISTDRAFT00000000001")
            .expect("entry loaded");
        assert_eq!(
            updated_entry.data.get("seo_title"),
            Some(&stoke_core::schema::FieldValue::String(
                "Final Human-Reviewed SEO Title".to_owned()
            ))
        );
        assert_eq!(
            updated_entry.data.get("seo_description"),
            Some(&stoke_core::schema::FieldValue::String(
                "Final meta description.".to_owned()
            ))
        );
        assert!(
            updated_entry
                .body_markdown
                .as_deref()
                .unwrap_or_default()
                .contains("Original draft body paragraph.")
        );

        // Rejecting a pending proposal marks it rejected cleanly without mutating disk.
        let reject_proposal = create!(app::models::AiProposal {
            kind: "alt_text",
            status: "pending",
            target_key: uploaded.path.clone(),
            collection: None::<String>,
            site: Some("default".to_owned()),
            payload_json: json!({ "alt": "Should never be written" }).to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;
        let reject_resp = app
            .post(format!("/cp/ai/proposals/{}/reject", reject_proposal.id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        reject_resp.assert_ok();
        let after_reject = app::models::AiProposal::find_or_fail(reject_proposal.id).await?;
        assert_eq!(after_reject.status, "rejected");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn ai_inbox_enforces_cross_collection_rbac_activity_scoping_actor_names_and_passed_window()
-> laravel::Result<()> {
    use app::models::AuditLog;

    let dir = build_workspace(true);
    // Add a restricted `secrets` collection alongside `articles`.
    write_file(
        dir.path(),
        "blueprints/collections/secrets/secret.yaml",
        r#"
handle: secret
title: Secret
sections:
  main:
    display: Content
    fields:
      - handle: title
        display: Title
        type: text
        required: true
"#,
    );
    write_file(
        dir.path(),
        "content/collections/secrets/collection.yaml",
        r#"
title: Secrets
route: /secrets/{slug}
template: articles/show.html
default_blueprint: collections/secrets/secret
"#,
    );
    write_file(
        dir.path(),
        "content/collections/secrets/executive-memo.md",
        r#"---
id: 01JW4SECRETENTRY0000000001
blueprint: collections/secrets/secret
slug: executive-memo
status: in_review
title: Confidential Acquisition Memo
---

Top-secret acquisition terms that must never leak.
"#,
    );

    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;
        let scoped_role = create!(Role {
            handle: "articles_ai_viewer",
            title: "Articles AI Viewer",
            permissions: json!(["ai.view", "entries.view:articles"]),
        })
        .await?;
        let scoped_user = create!(User {
            name: "Articles Editor",
            email: "articles-editor@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&scoped_user, &scoped_role).await?;

        let no_inbox_role = create!(Role {
            handle: "plain_reader",
            title: "Plain Reader",
            permissions: json!(["entries.view:articles"]),
        })
        .await?;
        let no_inbox_user = create!(User {
            name: "Plain Reader",
            email: "plain-reader@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&no_inbox_user, &no_inbox_role).await?;

        // Seed 1 pending + 1 decided review in `articles`, and 1 pending + 1 decided in `secrets`.
        let art_review = create!(EditorialReview {
            entry_id: "01JW4EXISTDRAFT00000000001",
            collection: "articles",
            site: "default",
            status: "in_review",
            author_id: Some(admin.id),
            notes: Some("Article draft review".to_owned()),
        })
        .await?;
        let _art_decided = create!(EditorialReview {
            entry_id: "01JW4WELCOME00000000000001",
            collection: "articles",
            site: "default",
            status: "approved",
            author_id: Some(admin.id),
            reviewer_id: Some(admin.id),
            notes: Some("Approved article review".to_owned()),
        })
        .await?;
        let secret_review = create!(EditorialReview {
            entry_id: "01JW4SECRETENTRY0000000001",
            collection: "secrets",
            site: "default",
            status: "in_review",
            author_id: Some(admin.id),
            notes: Some("Secret executive review notes".to_owned()),
            feedback: Some("Confidential feedback".to_owned()),
        })
        .await?;
        let _secret_decided = create!(EditorialReview {
            entry_id: "01JW4SECRETENTRY0000000001",
            collection: "secrets",
            site: "default",
            status: "rejected",
            author_id: Some(admin.id),
            reviewer_id: Some(admin.id),
            notes: Some("Secret rejected note".to_owned()),
        })
        .await?;

        // Seed mixed activity rows: allowed collection, restricted collection, own task,
        // other user's task, asset action, and a settings update for `lastSaved.actor`.
        create!(AuditLog {
            actor_type: "mcp_agent",
            actor_id: Some("local_stdio".to_owned()),
            transport: Some("stdio".to_owned()),
            action: "mcp.tool.upsert_entry",
            target_path: Some("content/collections/articles/existing-draft.md".to_owned()),
            diff_summary: Some("Updated articles draft".to_owned()),
            outcome: "ok",
            duration_ms: Some(15),
        })
        .await?;
        create!(AuditLog {
            actor_type: "mcp_agent",
            actor_id: Some("local_stdio".to_owned()),
            transport: Some("stdio".to_owned()),
            action: "mcp.tool.upsert_entry",
            target_path: Some("content/collections/secrets/executive-memo.md".to_owned()),
            diff_summary: Some("Updated Confidential Acquisition Memo".to_owned()),
            outcome: "ok",
            duration_ms: Some(15),
        })
        .await?;
        create!(AuditLog {
            actor_type: "ai_sdk",
            actor_id: Some(format!("user:{}", scoped_user.id)),
            transport: Some("laravel_ai".to_owned()),
            action: "ai.task.awaiting_approval",
            target_path: Some("ai_task:01OWNER0000000000000000001".to_owned()),
            diff_summary: Some(json!({ "task_id": "01OWNER0000000000000000001" }).to_string()),
            outcome: "awaiting_approval",
            duration_ms: None,
        })
        .await?;
        create!(AuditLog {
            actor_type: "ai_sdk",
            actor_id: Some(format!("user:{}", admin.id)),
            transport: Some("laravel_ai".to_owned()),
            action: "ai.task.awaiting_approval",
            target_path: Some("ai_task:01OTHER0000000000000000002".to_owned()),
            diff_summary: Some(
                json!({ "task_id": "01OTHER0000000000000000002", "secret": "admin-only-task" })
                    .to_string(),
            ),
            outcome: "awaiting_approval",
            duration_ms: None,
        })
        .await?;
        create!(AuditLog {
            actor_type: "human",
            actor_id: Some(admin.id.to_string()),
            transport: Some("cp".to_owned()),
            action: "cp.ai.assets.alt_text_bulk",
            target_path: Some("stories".to_owned()),
            diff_summary: Some(json!({ "folder": "stories", "staged": 2 }).to_string()),
            outcome: "ok",
            duration_ms: None,
        })
        .await?;
        create!(AuditLog {
            actor_type: "human",
            actor_id: Some(admin.id.to_string()),
            transport: Some("cp".to_owned()),
            action: "cp.settings.ai.update",
            target_path: Some("config/stoke.yaml".to_owned()),
            diff_summary: Some("Updated AI settings".to_owned()),
            outcome: "ok",
            duration_ms: None,
        })
        .await?;

        // 1. Scoped viewer sees ONLY `articles` reviews & allowed activity, with resolved User.name!
        let scoped_resp = app
            .get("/cp/ai-inbox")
            .acting_as(&scoped_user)
            .header("accept", "application/json")
            .await;
        scoped_resp.assert_ok();
        let scoped_text = scoped_resp.text();
        assert!(!scoped_text.contains("Confidential Acquisition Memo"));
        assert!(!scoped_text.contains("Top-secret acquisition terms"));
        assert!(!scoped_text.contains("Secret executive review notes"));
        assert!(!scoped_text.contains("admin-only-task"));
        assert!(!scoped_text.contains("01OTHER0000000000000000002"));
        assert!(!scoped_text.contains("cp.ai.assets.alt_text_bulk"));

        let scoped_json: Value = serde_json::from_str(&scoped_text).unwrap();
        let scoped_reviews = scoped_json["reviews"].as_array().unwrap();
        assert_eq!(scoped_reviews.len(), 2);
        assert!(scoped_reviews.iter().all(|r| r["collection"] == "articles"));
        assert_eq!(scoped_json["summary"]["heldCount"], 1);

        let scoped_activity = scoped_json["activity"].as_array().unwrap();
        assert_eq!(scoped_activity.len(), 2);
        assert_eq!(scoped_json["summary"]["totalCalls"], 2);
        assert_eq!(scoped_json["summary"]["mcpCount"], 1);
        assert_eq!(scoped_json["summary"]["builtinAiCount"], 1);
        assert_eq!(scoped_json["summary"]["passedCount"], 1);
        assert_eq!(scoped_json["summary"]["failedCount"], 0);
        let own_task_row = scoped_activity
            .iter()
            .find(|r| r["targetPath"] == "ai_task:01OWNER0000000000000000001")
            .expect("viewer sees own ai_task row");
        assert_eq!(own_task_row["actorLabel"], "Articles Editor");

        // 2. Non-enumeration oracle eliminated on review approve/reject:
        //    restricted collection -> 404 (no collection leak), viewable collection -> 403.
        let secret_approve = app
            .post(format!("/cp/ai/reviews/{}/approve", secret_review.id))
            .acting_as(&scoped_user)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        secret_approve.assert_not_found();
        assert!(!secret_approve.text().contains("secrets"));

        let secret_reject = app
            .post(format!("/cp/ai/reviews/{}/reject", secret_review.id))
            .acting_as(&scoped_user)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        secret_reject.assert_not_found();
        assert!(!secret_reject.text().contains("secrets"));

        app.post(format!("/cp/ai/reviews/{}/approve", art_review.id))
            .acting_as(&scoped_user)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();

        // 3. `GET /cp/settings/ai` resolves numeric `actor_id` to `User.name` ("Samira Malik").
        let ai_settings_resp = app
            .get("/cp/settings/ai")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        ai_settings_resp.assert_ok();
        assert_eq!(ai_settings_resp.json()["lastSaved"]["actor"], "Samira Malik");

        // 4. Shared Inertia props gate `aiPendingCount` on `AI_INBOX_VIEW_PERMISSIONS`.
        let plain_page = app
            .get("/cp/collections/articles")
            .acting_as(&no_inbox_user)
            .await;
        plain_page.assert_ok();
        let plain_inertia = laravel::inertia::AssertablePage::from_body(&plain_page.text());
        assert_eq!(plain_inertia.page().props["aiPendingCount"], 0);

        let admin_page = app
            .get("/cp/collections/articles")
            .acting_as(&admin)
            .await;
        admin_page.assert_ok();
        let admin_inertia = laravel::inertia::AssertablePage::from_body(&admin_page.text());
        assert_eq!(admin_inertia.page().props["aiPendingCount"], 2);

        // 5. Window consistency for `summary.passedCount` when `awaiting_approval` rows sit
        //    outside the newest 150 activity rows.
        db::transaction(async move |_tx| {
            // Insert 15 awaiting_approval rows FIRST, then 160 ok rows + 3 error rows so the 15
            // awaiting_approval rows fall strictly outside the 150-row activity page.
            for i in 0..15 {
                create!(AuditLog {
                    actor_type: "ai_sdk",
                    actor_id: Some("StokeEditorialAgent".to_owned()),
                    transport: Some("laravel_ai".to_owned()),
                    action: "ai.tool.approval_requested",
                    target_path: Some(format!("ai:invocation:await-{i}")),
                    diff_summary: Some("{}".to_owned()),
                    outcome: "awaiting_approval",
                    duration_ms: None,
                })
                .await?;
            }
            for i in 0..160 {
                create!(AuditLog {
                    actor_type: "mcp_agent",
                    actor_id: Some("local_stdio".to_owned()),
                    transport: Some("stdio".to_owned()),
                    action: "mcp.tool.list_collections",
                    target_path: None::<String>,
                    diff_summary: Some(format!("ok-{i}")),
                    outcome: "ok",
                    duration_ms: Some(2),
                })
                .await?;
            }
            for i in 0..3 {
                create!(AuditLog {
                    actor_type: "mcp_agent",
                    actor_id: Some("local_stdio".to_owned()),
                    transport: Some("stdio".to_owned()),
                    action: "mcp.tool.upsert_entry",
                    target_path: None::<String>,
                    diff_summary: Some(format!("err-{i}")),
                    outcome: "error",
                    duration_ms: Some(2),
                })
                .await?;
            }
            Ok::<_, laravel::Error>(())
        })
        .await?;

        let admin_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await
            .json();
        // Prior 5 AI/MCP logs (3 ok + 2 awaiting_approval) + 15 awaiting_approval + 160 ok + 3 err
        // = 183 total, 3 failed, 17 awaiting_approval, 163 passed!
        assert_eq!(admin_inbox["summary"]["totalCalls"], 183);
        assert_eq!(admin_inbox["summary"]["failedCount"], 3);
        assert_eq!(admin_inbox["summary"]["passedCount"], 163);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn seo_proposal_updates_nested_seo_group_and_approve_all_batches_single_git_commit()
-> laravel::Result<()> {
    let dir = build_workspace(true);
    // Enable `git.auto_commit: true` and add a `guides` collection with a nested `seo` group.
    write_file(
        dir.path(),
        "config/stoke.yaml",
        r#"
brand:
  name: Fieldnotes Journal
  cp_prefix: /cp
mcp:
  enabled: true
  http_path: /mcp
  allowed_origins:
    - http://localhost:8000
  draft_only_policy: true
  rate_limit_rpm: 120
git:
  enabled: true
  branch: main
  auto_commit: true
storage:
  asset_root: content/assets
sites:
  - handle: default
    name: Fieldnotes Journal
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
"#,
    );
    write_file(
        dir.path(),
        "blueprints/collections/guides/guide.yaml",
        r#"
handle: guide
title: Guide
sections:
  main:
    display: Content
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: seo
        display: SEO
        type: group
        config:
          fields:
            - handle: title
              display: Meta Title
              type: text
            - handle: description
              display: Meta Description
              type: textarea
"#,
    );
    write_file(
        dir.path(),
        "content/collections/guides/collection.yaml",
        r#"
title: Guides
route: /guides/{slug}
template: articles/show.html
default_blueprint: collections/guides/guide
"#,
    );
    write_file(
        dir.path(),
        "content/collections/guides/getting-started.md",
        r#"---
id: 01JW4GUIDENESTED0000000001
blueprint: collections/guides/guide
slug: getting-started
status: draft
title: Getting Started Guide
seo:
  title: Legacy Nested SEO Title
  description: Legacy nested SEO description.
---

Guide body text.
"#,
    );
    init_git_repo(dir.path());
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;
        let state = laravel::resolve::<app::state::AppState>().await?;

        // 1. Nested `seo` group proposal reads `beforeTitle`/`beforeDescription` and updates
        //    `next_data["seo"]` cleanly without writing duplicate top-level keys.
        let nested_seo_prop = create!(app::models::AiProposal {
            kind: "seo_metadata",
            status: "pending",
            target_key: "01JW4GUIDENESTED0000000001".to_owned(),
            collection: Some("guides".to_owned()),
            site: Some("default".to_owned()),
            payload_json: json!({
                "seoTitle": "Refreshed Nested SEO Title",
                "seoDescription": "Refreshed nested SEO description for search."
            })
            .to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;

        let inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await
            .json();
        let shown = inbox["seoProposals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"].as_i64() == Some(nested_seo_prop.id))
            .expect("nested seo proposal visible");
        assert_eq!(shown["beforeTitle"], "Legacy Nested SEO Title");
        assert_eq!(shown["beforeDescription"], "Legacy nested SEO description.");

        app.post(format!("/cp/ai/proposals/{}/approve", nested_seo_prop.id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_ok();

        let graph = state.content_store.load();
        let guide = graph
            .entries_by_id
            .get("01JW4GUIDENESTED0000000001")
            .expect("guide entry");
        assert!(guide.data.get("seo_title").is_none());
        assert!(guide.data.get("seo_description").is_none());
        let seo_map = match guide.data.get("seo") {
            Some(stoke_core::schema::FieldValue::Map(m)) => m,
            other => panic!("expected nested seo FieldValue::Map, got {other:?}"),
        };
        assert_eq!(
            seo_map.get("title"),
            Some(&stoke_core::schema::FieldValue::String(
                "Refreshed Nested SEO Title".to_owned()
            ))
        );
        assert_eq!(
            seo_map.get("description"),
            Some(&stoke_core::schema::FieldValue::String(
                "Refreshed nested SEO description for search.".to_owned()
            ))
        );

        // 2. Batch `approve-all` stages 2 alt-text proposals and creates strictly 1 Git commit!
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([27, 27, 31, 255]));
        let mut png_bytes = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png_bytes, image::ImageFormat::Png).unwrap();
        let bytes = png_bytes.into_inner();
        let a1 = state
            .media_service
            .upload("stories/one.png", bytes.clone(), Some("image/png"))
            .await
            .unwrap();
        let a2 = state
            .media_service
            .upload("stories/two.png", bytes, Some("image/png"))
            .await
            .unwrap();

        let git_commit_count = || -> usize {
            let out = Command::new("git")
                .args(["rev-list", "--count", "HEAD"])
                .current_dir(dir.path())
                .output()
                .expect("git rev-list");
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse()
                .expect("commit count")
        };
        let commits_before = git_commit_count();

        for (path, alt) in [(&a1.path, "First approved alt"), (&a2.path, "Second approved alt")] {
            create!(app::models::AiProposal {
                kind: "alt_text",
                status: "pending",
                target_key: path.clone(),
                collection: None::<String>,
                site: Some("default".to_owned()),
                payload_json: json!({ "alt": alt }).to_string(),
                requested_by_user_id: Some(admin.id),
                decided_by_user_id: None::<i64>,
                decided_at: None::<laravel::time::Timestamp>,
            })
            .await?;
        }

        let batch_resp = app
            .post("/cp/ai/proposals/approve-all")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "kind": "alt_text" }))
            .await;
        batch_resp.assert_ok();
        assert_eq!(batch_resp.json()["approvedCount"], 2);
        assert_eq!(
            git_commit_count(),
            commits_before + 1,
            "approve-all must batch all approved sidecars into a single git auto-commit"
        );
        let head_files = String::from_utf8_lossy(
            &Command::new("git")
                .args(["show", "--name-only", "--format=", "HEAD"])
                .current_dir(dir.path())
                .output()
                .expect("git show")
                .stdout,
        )
        .into_owned();
        assert!(head_files.contains("content/assets/stories/.meta/one.png.yaml"), "{head_files}");
        assert!(head_files.contains("content/assets/stories/.meta/two.png.yaml"), "{head_files}");

        // 3. `assets::index` exposes `missingRasterAltCount` & `filters.recursive`, and
        //    `assets::destroy` normalizes paths before cleaning up pending `ai_proposals`.
        let mut png_bytes2 = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png_bytes2, image::ImageFormat::Png).unwrap();
        let b2 = png_bytes2.into_inner();
        let _root_missing = state
            .media_service
            .upload("gallery/cover.png", b2.clone(), Some("image/png"))
            .await
            .unwrap();
        let _nested_missing = state
            .media_service
            .upload("gallery/sub/detail.png", b2, Some("image/png"))
            .await
            .unwrap();
        let _svg_missing = state
            .media_service
            .upload_with_allowed_mimes(
                "gallery/badge.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10"/></svg>"#.to_vec(),
                Some("image/svg+xml"),
                &["image/svg+xml".to_owned()],
            )
            .await
            .unwrap();

        let non_rec: Value = app
            .get("/cp/assets?folder=gallery&recursive=false")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await
            .json();
        assert_eq!(non_rec["filters"]["recursive"], false);
        assert_eq!(non_rec["summary"]["missingAltCount"], 2);
        assert_eq!(non_rec["summary"]["missingRasterAltCount"], 1);

        let rec: Value = app
            .get("/cp/assets?folder=gallery&recursive=true")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await
            .json();
        assert_eq!(rec["filters"]["recursive"], true);
        assert_eq!(rec["summary"]["missingAltCount"], 3);
        assert_eq!(rec["summary"]["missingRasterAltCount"], 2);

        let cover_prop = create!(app::models::AiProposal {
            kind: "alt_text",
            status: "pending",
            target_key: "gallery/cover.png".to_owned(),
            collection: None::<String>,
            site: Some("default".to_owned()),
            payload_json: json!({ "alt": "Cover alt" }).to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;

        let del_resp = app
            .delete("/cp/assets")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "path": "./gallery//cover.png" }))
            .await;
        del_resp.assert_ok();
        assert_eq!(del_resp.json()["deleted"], "gallery/cover.png");
        assert_eq!(
            app::models::AiProposal::find_or_fail(cover_prop.id)
                .await?
                .status,
            "rejected"
        );

        // 4. `POST /cp/settings/reindex` (`semantic: true`) checks capability before rate limit
        //    and never leaks raw error strings.
        let disabled_reindex = app
            .post("/cp/settings/reindex")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "semantic": true }))
            .await;
        disabled_reindex.assert_status(503);
        assert_eq!(disabled_reindex.json()["error"], "ai_not_configured");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave1_workflows_non_crowding_semantic_reindex_budget_and_ai_action_guards()
-> laravel::Result<()> {
    use app::ai::agents::StokeEditorialAgent;
    use app::compat::ai::record_daily_token_usage;
    use app::workflows::AiEditorialTaskWorkflow;
    use laravel::ai::{self, Agent as _, ClassificationReply, Reply};

    let dir = build_workspace(true);
    // Enable AI + embeddings + budget in config for this test workspace.
    let app = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("WORKFLOW_STORE", "database"),
            ("APP_URL", "http://localhost:8000"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-w1-test"),
            ("REVERB_APP_KEY", "stoke-w1-key"),
            ("REVERB_APP_SECRET", "stoke-w1-secret"),
            ("REVERB_HOST", "127.0.0.1"),
            ("REVERB_PORT", "8080"),
            ("REVERB_SCHEME", "http"),
            ("STOKE_AI_ENABLED", "true"),
            ("STOKE_AI_PROVIDER", "openai"),
            ("AI_CLASSIFICATION_PROVIDER", "gemini"),
            ("OPENAI_API_KEY", "sk-test-fake-w1-key"),
            ("GEMINI_API_KEY", "test-fake-gemini-key"),
            ("STOKE_AI_AUDIO_NARRATION_ENABLED", "true"),
            ("STOKE_AI_EMBEDDINGS_ENABLED", "true"),
            ("STOKE_AI_EMBEDDINGS_DIMENSIONS", "4"),
            ("STOKE_AI_DAILY_TOKEN_BUDGET", "100000"),
            ("STOKE_AI_RATE_LIMIT_RPM", "120"),
        ])
        .refresh_database()
        .create();

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create_super_admin().await?;

        // 1. Active `Waiting` task MUST NOT be crowded out by 10 newer completed runs (or other
        //    users' runs), and `wf.subtitle` must not duplicate `createdRelative`.
        let owner_role = create!(Role {
            handle: "task_owner",
            title: "Task Owner",
            permissions: json!(["ai.view", "entries.view:articles", "entries.delete:articles"]),
        })
        .await?;
        let owner = create!(User {
            name: "Task Owner",
            email: "task-owner-w1@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&owner, &owner_role).await?;

        let paused_task_id = "01JW1PAUSEDACTIVE000000001".to_owned();
        let pause_fake = StokeEditorialAgent::fake()
            .script([Reply::call(
                "delete_entry",
                json!({ "id": "01JW4EXISTDRAFT00000000001", "force": true }),
            )])
            .prevent_stray_prompts();
        let paused_run = app
            .workflow(AiEditorialTaskWorkflow {
                task_id: paused_task_id.clone(),
                user_id: owner.id,
                active_site: "default".to_owned(),
                prompt: "Pause for approval".to_owned(),
            })
            .await;
        paused_run.assert_waiting_for(app::workflows::ai_editorial_task_token(&paused_task_id));
        drop(pause_fake);

        // Create 10 newer completed runs (mix of owner + admin) that previously crowded out the
        // older Waiting run under `limit(10)`.
        for i in 0..10 {
            let done_fake = StokeEditorialAgent::fake()
                .script([Reply::text(format!("Done #{i}"))])
                .prevent_stray_prompts();
            let uid = if i % 2 == 0 { admin.id } else { owner.id };
            let wf = app
                .workflow(AiEditorialTaskWorkflow {
                    task_id: format!("01JW1DONE00000000000000{i:02}"),
                    user_id: uid,
                    active_site: "default".to_owned(),
                    prompt: format!("Quick check {i}"),
                })
                .await;
            wf.assert_completed();
            drop(done_fake);
        }

        let owner_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&owner)
            .header("accept", "application/json")
            .await
            .json();
        let workflows = owner_inbox["workflows"].as_array().unwrap();
        let paused_wf = workflows
            .iter()
            .find(|w| w["taskId"].as_str() == Some(paused_task_id.as_str()))
            .expect("active Waiting workflow must not be crowded out by 10 newer completed runs");
        assert_eq!(paused_wf["status"], "waiting");
        assert_eq!(paused_wf["awaitingApproval"], true);
        let subtitle = paused_wf["subtitle"].as_str().unwrap();
        assert_eq!(subtitle, "1 tool call awaiting approval");
        assert!(
            !subtitle.contains("·"),
            "workflow subtitle must not duplicate createdRelative: {subtitle}"
        );

        // 2. Turn 1 `POST /cp/api/ai/chat` sets `X-Accel-Buffering: no` and persists the
        //    pre-created conversation with derived title cleanly.
        let chat_fake = StokeEditorialAgent::fake()
            .script([Reply::text("First turn locked cleanly.")])
            .prevent_stray_prompts();
        let chat_resp = app
            .post("/cp/api/ai/chat")
            .acting_as(&admin)
            .json(json!({ "message": "Summarize Fieldnotes architecture" }))
            .await;
        chat_resp.assert_ok();
        assert_eq!(chat_resp.header("x-accel-buffering"), Some("no"));
        drop(chat_fake);

        let convs: Value = app
            .get("/cp/api/ai/conversations")
            .acting_as(&admin)
            .await
            .json();
        let conv_list = convs["conversations"].as_array().unwrap();
        assert_eq!(conv_list.len(), 1);
        assert_eq!(conv_list[0]["title"], "Summarize Fieldnotes architecture");

        // 3. `entry_classify` allows `entries.edit:articles` (without explicit `entries.view`),
        //    and `entry_narrate` requires `assets.edit` to overwrite an existing narration file.
        let edit_upload_role = create!(Role {
            handle: "edit_and_upload_only",
            title: "Edit and Upload Only",
            permissions: json!(["entries.edit:articles", "assets.upload"]),
        })
        .await?;
        let edit_uploader = create!(User {
            name: "Edit Uploader",
            email: "edit-uploader@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&edit_uploader, &edit_upload_role).await?;

        let _cls_fake = ai::fake_classification().reply(
            ClassificationReply::new()
                .boolean("has_placeholders", 0.04)
                .boolean("matches_tone", 0.94)
                .score("clarity", 2.7, [0.02, 0.08, 0.18, 0.72])
                .score("seo_readiness", 2.4, [0.05, 0.10, 0.30, 0.55]),
        );
        let classify_resp = app
            .post("/cp/api/ai/entries/articles/01JW4EXISTDRAFT00000000001/classify")
            .acting_as(&edit_uploader)
            .header("accept", "application/json")
            .json(json!({ "includeReadiness": true, "includeTaxonomies": false }))
            .await;
        classify_resp.assert_ok();

        let state = laravel::resolve::<app::state::AppState>().await?;
        let mp3 = [
            b'I', b'D', b'3', 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFB, 0x90, 0x00,
            0x00, 0x00,
        ];
        state
            .media_service
            .upload_with_allowed_mimes(
                "audio/narrations/articles/existing-draft.mp3",
                mp3.to_vec(),
                Some("audio/mpeg"),
                &["audio/mpeg".to_owned()],
            )
            .await
            .expect("seed existing narration");

        let narrate_overwrite = app
            .post("/cp/api/ai/entries/articles/01JW4EXISTDRAFT00000000001/narrate")
            .acting_as(&edit_uploader)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        narrate_overwrite.assert_forbidden();
        assert_eq!(narrate_overwrite.json()["permission"], "assets.edit");

        // 4. `asset_alt_text_bulk` dispatches durable `AiBulkAltTextWorkflow` (`202 Accepted`),
        //    isolates missing-asset failure cleanly with 0 staged proposals, and does NOT broadcast
        //    `ai.alt_text.staged` (`awaiting_approval`) when all targets fail.
        let fail_bulk = app
            .post("/cp/api/ai/assets/alt-text/bulk")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "paths": ["nonexistent/missing.png"], "scope": "selected" }))
            .await;
        fail_bulk.assert_status(202);
        let fail_bulk_json: Value = fail_bulk.json();
        assert_eq!(fail_bulk_json["ok"], true);
        assert_eq!(fail_bulk_json["totalCount"], 1);
        assert_eq!(fail_bulk_json["status"], "queued");
        let bulk_run_id = fail_bulk_json["workflowRunId"]
            .as_str()
            .expect("workflowRunId")
            .parse::<laravel::workflow::RunId>()
            .expect("valid run id");
        let bulk_info = app::compat::workflow::WorkflowController::find(bulk_run_id)
            .await?
            .expect("bulk alt-text run recorded");
        assert_eq!(
            bulk_info.attributes().get("succeeded_items").map(String::as_str),
            Some("0")
        );
        assert_eq!(
            bulk_info.attributes().get("failed_items").map(String::as_str),
            Some("1")
        );
        assert!(
            app::models::AiProposal::query()
                .filter(app::models::AiProposal::kind.eq("alt_text"))
                .filter(app::models::AiProposal::target_key.eq("nonexistent/missing.png"))
                .first()
                .await?
                .is_none(),
            "failed missing asset must not create an ai_proposals row"
        );
        assert!(
            !_broadcasts
                .broadcast_named("mcp.action")
                .iter()
                .any(|ev| ev.payload["action"] == "ai.alt_text.staged"),
            "failed bulk alt-text run with 0 staged proposals must not broadcast ai.alt_text.staged"
        );

        // 5. `POST /cp/settings/reindex` (`semantic: true`):
        //    (a) Provider/backend failure returns 500 with static client-safe message (no raw error leak).
        let _emb_fail = ai::fake_embeddings().reply_with(|req| {
            req.inputs
                .iter()
                .map(|_| ai::Embedding::new(vec![1.0_f32]))
                .collect()
        });
        let fail_reindex = app
            .post("/cp/settings/reindex")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "semantic": true }))
            .await;
        fail_reindex.assert_status(500);
        assert_eq!(fail_reindex.json()["error"], "semantic_reindex_failed");
        assert_eq!(
            fail_reindex.json()["message"],
            "Failed to rebuild semantic embeddings."
        );
        assert!(!fail_reindex.text().contains("dimension mismatch"));
        drop(_emb_fail);

        //    (b) Exhausted daily budget returns 429 `ai_budget_exhausted` before rate limit/lock.
        record_daily_token_usage(100_000).await?;
        let budget_reindex = app
            .post("/cp/settings/reindex")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "semantic": true }))
            .await;
        budget_reindex.assert_status(429);
        assert_eq!(budget_reindex.json()["error"], "ai_budget_exhausted");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave2_rbac_isolation_scoped_ai_pending_count_and_discard_cleanup() -> laravel::Result<()> {
    use app::models::{AiProposal, AuditLog};

    let dir = build_workspace(true);
    let root = dir.path();

    // Add a second restricted collection (`pages`) to verify collection-scoped isolation.
    write_file(
        root,
        "blueprints/collections/pages/page.yaml",
        r#"
handle: page
title: Page
sections:
  main:
    display: Content
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: seo_title
        display: SEO Title
        type: text
      - handle: seo_description
        display: SEO Description
        type: textarea
"#,
    );
    write_file(
        root,
        "content/collections/pages/collection.yaml",
        r#"
title: Pages
route: /{slug}
template: articles/show.html
default_blueprint: collections/pages/page
"#,
    );
    write_file(
        root,
        "content/collections/pages/secret-page.md",
        r#"---
id: 01JW2SECRETPAGE00000000001
blueprint: collections/pages/page
slug: secret-page
status: in_review
title: Secret Roadmap Page
---

Confidential roadmap content.
"#,
    );

    let app = app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("WORKFLOW_STORE", "database"),
            ("APP_URL", "http://localhost:8000"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-w2-inbox"),
            ("REVERB_APP_KEY", "stoke-w2-key"),
            ("REVERB_APP_SECRET", "stoke-w2-secret"),
            ("REVERB_HOST", "127.0.0.1"),
            ("REVERB_PORT", "8080"),
            ("REVERB_SCHEME", "http"),
        ])
        .refresh_database()
        .create();

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create_super_admin().await?;
        let state = laravel::resolve::<app::state::AppState>().await?;

        // Upload a raster asset for an alt_text proposal.
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([20, 40, 60, 255]));
        let mut png_buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png_buf, image::ImageFormat::Png).unwrap();
        let uploaded = state
            .media_service
            .upload("heroes/cover.png", png_buf.into_inner(), Some("image/png"))
            .await
            .unwrap();

        // Seed 2 pending reviews (articles + pages), 2 pending SEO proposals (articles + pages),
        // and 1 pending alt-text proposal (total = 5).
        let articles_review = create!(EditorialReview {
            entry_id: "01JW4EXISTDRAFT00000000001",
            collection: "articles",
            site: "default",
            status: "in_review",
            notes: Some("AI draft for articles".to_owned()),
        })
        .await?;
        let _pages_review = create!(EditorialReview {
            entry_id: "01JW2SECRETPAGE00000000001",
            collection: "pages",
            site: "default",
            status: "in_review",
            notes: Some("AI draft for secret page".to_owned()),
        })
        .await?;
        let articles_seo = create!(AiProposal {
            kind: "seo_metadata",
            status: "pending",
            target_key: "01JW4EXISTDRAFT00000000001",
            collection: Some("articles".to_owned()),
            site: Some("default".to_owned()),
            payload_json: json!({
                "seoTitle": "Articles SEO Title",
                "seoDescription": "Articles SEO description."
            })
            .to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;
        let _pages_seo = create!(AiProposal {
            kind: "seo_metadata",
            status: "pending",
            target_key: "01JW2SECRETPAGE00000000001",
            collection: Some("pages".to_owned()),
            site: Some("default".to_owned()),
            payload_json: json!({
                "seoTitle": "Secret Page SEO",
                "seoDescription": "Confidential description."
            })
            .to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;
        let _alt_prop = create!(AiProposal {
            kind: "alt_text",
            status: "pending",
            target_key: uploaded.path.clone(),
            collection: None::<String>,
            site: Some("default".to_owned()),
            payload_json: json!({ "alt": "Mountain horizon at dusk" }).to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;

        // Seed scoped activity logs to verify path normalization (`.yaml`/`.yml`, navigations,
        // taxonomies, collection trees).
        for target in [
            "content/trees/navigations/default/main.yaml",
            "content/navigations/footer.yml",
            "content/taxonomies/tags.yaml",
            "content/trees/collections/pages.yaml",
        ] {
            create!(AuditLog {
                actor_type: "mcp_agent",
                actor_id: Some("mcp_token:1".to_owned()),
                transport: Some("http".to_owned()),
                action: "mcp.tool.write",
                target_path: Some(target.to_owned()),
                diff_summary: Some(format!("Updated {target}")),
                before_hash: None::<String>,
                after_hash: None::<String>,
                outcome: "ok",
                duration_ms: Some(5),
            })
            .await?;
        }

        // 1. User with `ai.view` + `blueprints.manage` + `collections.manage` (NO `entries.*`,
        //    NO `assets.*`, NO `reviews.manage`) MUST NOT see entry diffs, reviews, or proposals.
        let schema_role = create!(Role {
            handle: "schema_only_w2",
            title: "Schema Admin",
            permissions: json!(["ai.view", "blueprints.manage", "collections.manage"]),
        })
        .await?;
        let schema_user = create!(User {
            name: "Schema Admin",
            email: "schema-w2@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&schema_user, &schema_role).await?;

        let schema_inbox_resp = app
            .get("/cp/ai-inbox")
            .acting_as(&schema_user)
            .header("accept", "application/json")
            .await;
        schema_inbox_resp.assert_ok();
        let schema_inbox: Value = schema_inbox_resp.json();
        assert_eq!(
            schema_inbox["reviews"].as_array().unwrap().len(),
            0,
            "blueprints.manage/collections.manage must not expose entry reviews/diffs"
        );
        assert_eq!(
            schema_inbox["seoProposals"].as_array().unwrap().len(),
            0,
            "blueprints.manage/collections.manage must not expose SEO proposals"
        );
        assert_eq!(
            schema_inbox["altTextProposals"].as_array().unwrap().len(),
            0
        );
        assert_eq!(schema_inbox["summary"]["heldCount"], 0);
        assert_eq!(schema_inbox["summary"]["seoProposalsCount"], 0);
        assert_eq!(schema_inbox["summary"]["altTextProposalsCount"], 0);

        // Direct approve attempts return uniform 404 for schema-only user.
        app.post(format!("/cp/ai/proposals/{}/approve", articles_seo.id))
            .acting_as(&schema_user)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_not_found();
        app.post(format!("/cp/ai/reviews/{}/approve", articles_review.id))
            .acting_as(&schema_user)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_not_found();

        // Inertia `props.aiPendingCount` is strictly 0 for schema-only user!
        let schema_page = app.get("/cp/ai-inbox").acting_as(&schema_user).await;
        schema_page.assert_ok();
        let schema_inertia = laravel::inertia::AssertablePage::from_body(&schema_page.text());
        assert_eq!(schema_inertia.page().props["aiPendingCount"], 0);

        // 2. Scoped `props.aiPendingCount` across roles:
        //    - Super admin sees all 5 (2 reviews + 2 SEO + 1 alt text).
        let admin_page = app.get("/cp/ai-inbox").acting_as(&admin).await;
        admin_page.assert_ok();
        let admin_inertia = laravel::inertia::AssertablePage::from_body(&admin_page.text());
        assert_eq!(admin_inertia.page().props["aiPendingCount"], 5);

        //    - Articles-only viewer + `ai.view` sees exactly 2 (1 articles review + 1 articles SEO).
        let articles_only_role = create!(Role {
            handle: "articles_ai_viewer_w2",
            title: "Articles AI Viewer",
            permissions: json!(["ai.view", "entries.view:articles"]),
        })
        .await?;
        let articles_user = create!(User {
            name: "Articles Viewer",
            email: "articles-w2@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&articles_user, &articles_only_role).await?;
        let articles_page = app.get("/cp/ai-inbox").acting_as(&articles_user).await;
        articles_page.assert_ok();
        let articles_inertia = laravel::inertia::AssertablePage::from_body(&articles_page.text());
        assert_eq!(articles_inertia.page().props["aiPendingCount"], 2);

        //    - Assets-only viewer + `ai.view` sees exactly 1 (the 1 alt-text proposal).
        let assets_only_role = create!(Role {
            handle: "assets_ai_viewer_w2",
            title: "Assets AI Viewer",
            permissions: json!(["ai.view", "assets.view"]),
        })
        .await?;
        let assets_user = create!(User {
            name: "Assets Viewer",
            email: "assets-w2@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&assets_user, &assets_only_role).await?;
        let assets_page = app.get("/cp/ai-inbox").acting_as(&assets_user).await;
        assets_page.assert_ok();
        let assets_inertia = laravel::inertia::AssertablePage::from_body(&assets_page.text());
        assert_eq!(assets_inertia.page().props["aiPendingCount"], 1);

        //    - `reviews.manage` + `ai.view` (no entries.* or assets.*) sees 2 (the 2 reviews only).
        let reviews_only_role = create!(Role {
            handle: "reviews_only_w2",
            title: "Reviews Manager",
            permissions: json!(["ai.view", "reviews.manage"]),
        })
        .await?;
        let reviews_user = create!(User {
            name: "Reviews Manager",
            email: "reviews-w2@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&reviews_user, &reviews_only_role).await?;
        let reviews_page = app.get("/cp/ai-inbox").acting_as(&reviews_user).await;
        reviews_page.assert_ok();
        let reviews_inertia = laravel::inertia::AssertablePage::from_body(&reviews_page.text());
        assert_eq!(reviews_inertia.page().props["aiPendingCount"], 2);

        // 3. Activity log path scoping aligns with `filter_diagnostics_for_session`.
        let scoped_act_role = create!(Role {
            handle: "scoped_activity_w2",
            title: "Scoped Activity",
            permissions: json!([
                "ai.view",
                "navigations.view:main",
                "taxonomies.view:tags",
                "entries.view:articles"
            ]),
        })
        .await?;
        let scoped_act_user = create!(User {
            name: "Scoped Activity User",
            email: "scoped-act-w2@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&scoped_act_user, &scoped_act_role).await?;
        let scoped_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&scoped_act_user)
            .header("accept", "application/json")
            .await
            .json();
        let visible_targets: Vec<&str> = scoped_inbox["activity"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["targetPath"].as_str())
            .collect();
        assert!(
            visible_targets.contains(&"content/trees/navigations/default/main.yaml"),
            "expected main nav log visible: {visible_targets:?}"
        );
        assert!(
            visible_targets.contains(&"content/taxonomies/tags.yaml"),
            "expected tags.yaml taxonomy log visible: {visible_targets:?}"
        );
        assert!(
            !visible_targets.contains(&"content/navigations/footer.yml"),
            "restricted footer nav log must be hidden: {visible_targets:?}"
        );
        assert!(
            !visible_targets.contains(&"content/trees/collections/pages.yaml"),
            "restricted pages tree log must be hidden: {visible_targets:?}"
        );

        // 4. `reject_review` discard branch cleans up sibling open reviews AND pending SEO proposals.
        let discard_id = "01JW2DISCARDDRAFT000000001";
        write_file(
            root,
            "content/collections/articles/discard-me.md",
            &format!(
                r#"---
id: {discard_id}
blueprint: collections/articles/article
slug: discard-me
status: in_review
title: Discard Me Draft
---

Brand new draft to discard.
"#
            ),
        );
        state.content_store.reload_full().await.unwrap();

        let primary_rev = create!(EditorialReview {
            entry_id: discard_id,
            collection: "articles",
            site: "default",
            status: "in_review",
            notes: Some("Primary AI draft review".to_owned()),
        })
        .await?;
        let sibling_rev = create!(EditorialReview {
            entry_id: discard_id,
            collection: "articles",
            site: "default",
            status: "in_review",
            notes: Some("Sibling open review".to_owned()),
        })
        .await?;
        let discard_seo = create!(AiProposal {
            kind: "seo_metadata",
            status: "pending",
            target_key: discard_id,
            collection: Some("articles".to_owned()),
            site: Some("default".to_owned()),
            payload_json: json!({ "seoTitle": "Discard SEO" }).to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;

        let reject_resp = app
            .post(format!("/cp/ai/reviews/{}/reject", primary_rev.id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "reason": "Not needed" }))
            .await;
        reject_resp.assert_ok();
        assert_eq!(reject_resp.json()["action"], "discarded");

        let refreshed_sibling = EditorialReview::find_or_fail(sibling_rev.id).await?;
        assert_ne!(
            refreshed_sibling.status, "in_review",
            "sibling open review must be cancelled when draft is discarded"
        );
        let refreshed_discard_seo = AiProposal::find_or_fail(discard_seo.id).await?;
        assert_eq!(
            refreshed_discard_seo.status, "rejected",
            "pending seo_metadata proposal must be rejected when draft is discarded"
        );

        // 5. `entries::bulk` delete also rejects pending `seo_metadata` proposals.
        let bulk_id = "01JW2BULKDELENTRY000000001";
        write_file(
            root,
            "content/collections/articles/bulk-delete-me.md",
            &format!(
                r#"---
id: {bulk_id}
blueprint: collections/articles/article
slug: bulk-delete-me
status: draft
title: Bulk Delete Target
---

To be bulk deleted.
"#
            ),
        );
        state.content_store.reload_full().await.unwrap();
        let bulk_seo = create!(AiProposal {
            kind: "seo_metadata",
            status: "pending",
            target_key: bulk_id,
            collection: Some("articles".to_owned()),
            site: Some("default".to_owned()),
            payload_json: json!({ "seoTitle": "Bulk Delete SEO" }).to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;

        let bulk_del = app
            .post("/cp/collections/articles/bulk")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "action": "delete",
                "ids": [bulk_id],
                "force": true
            }))
            .await;
        bulk_del.assert_ok();
        let refreshed_bulk_seo = AiProposal::find_or_fail(bulk_seo.id).await?;
        assert_eq!(
            refreshed_bulk_seo.status, "rejected",
            "bulk deleting an entry must reject its pending seo_metadata proposals"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave3_reject_keeps_base_etag_entry_settings_pending_count_media_errors_and_cp_prefix()
-> laravel::Result<()> {
    use app::models::{AiProposal, AuditLog};

    let dir = build_workspace(true);
    let root = dir.path();

    // Seed a pre-existing Git-tracked entry in `in_review` status with NO SQL `revisions` rows.
    let git_entry_id = "01JW3GITBASEETAG0000000001";
    let git_entry_rel = "content/collections/articles/git-tracked-draft.md";
    write_file(
        root,
        git_entry_rel,
        &format!(
            r#"---
id: {git_entry_id}
blueprint: collections/articles/article
slug: git-tracked-draft
status: in_review
title: Git-Tracked Editorial Entry
summary: Pre-existing entry with no SQL revision history yet.
---

Pre-existing body that must never be deleted on reject.
"#
        ),
    );

    let app = app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("WORKFLOW_STORE", "database"),
            ("APP_URL", "http://localhost:8000"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-w3-inbox"),
            ("REVERB_APP_KEY", "stoke-w3-key"),
            ("REVERB_APP_SECRET", "stoke-w3-secret"),
            ("REVERB_HOST", "127.0.0.1"),
            ("REVERB_PORT", "8080"),
            ("REVERB_SCHEME", "http"),
        ])
        .refresh_database()
        .create();

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create_super_admin().await?;
        let state = laravel::resolve::<app::state::AppState>().await?;

        let existing = state
            .content_store
            .load()
            .entry(git_entry_id)
            .expect("git-tracked entry loaded")
            .clone();
        let entry_disk_path = root.join(git_entry_rel);
        let original_bytes = fs::read_to_string(&entry_disk_path)?;

        // 1. Review with `base_etag: Some(...)` and `base_revision_id: None` MUST report
        //    `isNewEntry == false` and NEVER delete the file from disk when rejected!
        let base_etag_review = create!(EditorialReview {
            entry_id: git_entry_id,
            collection: "articles",
            site: "default",
            status: "in_review",
            notes: Some("Submitted without SQL revision snapshot".to_owned()),
            base_etag: Some(existing.content_hash.clone()),
            base_revision_id: None::<i64>,
        })
        .await?;

        // Seed a second open review, one SEO proposal, and one alt_text proposal to test
        // `settings.manage` pending-count scoping before rejecting anything.
        let _other_review = create!(EditorialReview {
            entry_id: "01JW4EXISTDRAFT00000000001",
            collection: "articles",
            site: "default",
            status: "in_review",
            notes: Some("Second open review".to_owned()),
        })
        .await?;
        let _seo_prop = create!(AiProposal {
            kind: "seo_metadata",
            status: "pending",
            target_key: "01JW4EXISTDRAFT00000000001",
            collection: Some("articles".to_owned()),
            site: Some("default".to_owned()),
            payload_json: json!({
                "seoTitle": "SEO Title",
                "seoDescription": "SEO Description"
            })
            .to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;

        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([40, 60, 80, 255]));
        let mut png_buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png_buf, image::ImageFormat::Png).unwrap();
        let png_bytes = png_buf.into_inner();
        let uploaded_good = state
            .media_service
            .upload("heroes/w3-cover.png", png_bytes.clone(), Some("image/png"))
            .await
            .unwrap();
        let uploaded_io_err = state
            .media_service
            .upload("heroes/w3-io-err.png", png_bytes.clone(), Some("image/png"))
            .await
            .unwrap();
        let uploaded_bad_yaml = state
            .media_service
            .upload("heroes/w3-bad-yaml.png", png_bytes, Some("image/png"))
            .await
            .unwrap();

        let _alt_prop = create!(AiProposal {
            kind: "alt_text",
            status: "pending",
            target_key: uploaded_good.path.clone(),
            collection: None::<String>,
            site: Some("default".to_owned()),
            payload_json: json!({ "alt": "Alpine valley at sunrise" }).to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;

        // 2. `settings.manage` + `ai.view` (NO `assets.*`, NOT super_admin) MUST NOT count
        //    `alt_text` proposals in `props.aiPendingCount` (2 reviews + 1 SEO = 3, NOT 4).
        let settings_role = create!(Role {
            handle: "settings_only_w3",
            title: "Settings Manager",
            permissions: json!(["ai.view", "settings.manage"]),
        })
        .await?;
        let settings_user = create!(User {
            name: "Settings Manager",
            email: "settings-w3@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&settings_user, &settings_role).await?;

        let settings_page = app.get("/cp/ai-inbox").acting_as(&settings_user).await;
        settings_page.assert_ok();
        let settings_inertia = laravel::inertia::AssertablePage::from_body(&settings_page.text());
        assert_eq!(
            settings_inertia.page().props["aiPendingCount"], 3,
            "settings.manage without assets.* must exclude alt_text proposals from aiPendingCount"
        );

        let settings_json: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&settings_user)
            .header("accept", "application/json")
            .await
            .json();
        assert_eq!(settings_json["altTextProposals"].as_array().unwrap().len(), 0);

        // Verify `isNewEntry == false` on the `base_etag: Some, base_revision_id: None` review.
        let review_dto = settings_json["reviews"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == base_etag_review.id)
            .expect("base_etag review in inbox");
        assert_eq!(
            review_dto["isNewEntry"], false,
            "review with base_etag set and base_revision_id None must not be flagged isNewEntry"
        );

        // Rejecting the review marks it rejected, keeps the entry intact on disk, and logs an
        // audit note explaining no revertable baseline revision snapshot existed.
        let reject_resp = app
            .post(format!("/cp/ai/reviews/{}/reject", base_etag_review.id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "reason": "Needs manual edits" }))
            .await;
        reject_resp.assert_ok();
        let reject_json: Value = reject_resp.json();
        assert_eq!(reject_json["status"], "rejected");
        assert_eq!(reject_json["action"], "rejected");

        assert!(
            entry_disk_path.exists(),
            "rejecting a review with base_etag: Some and base_revision_id: None MUST NEVER delete the entry file from disk"
        );
        assert_eq!(
            fs::read_to_string(&entry_disk_path)?,
            original_bytes,
            "entry file contents must remain completely intact on disk"
        );
        assert!(
            state.content_store.load().entry(git_entry_id).is_some(),
            "entry must remain loaded in ContentStore"
        );

        let audit_row = AuditLog::query()
            .filter(AuditLog::action.eq("cp.ai_inbox.review_rejected"))
            .filter(AuditLog::target_path.eq(git_entry_rel))
            .order_by(AuditLog::id.desc())
            .first()
            .await?
            .expect("rejection audit row recorded");
        assert!(
            audit_row
                .diff_summary
                .as_deref()
                .is_some_and(|s| s.contains("no revertable baseline revision snapshot")),
            "audit note must record that no revertable baseline revision snapshot existed: {:?}",
            audit_row.diff_summary
        );

        // 3. `apply_validated_alt_text` sanitizes `MediaError`:
        //    - Sidecar parse error -> 422
        let bad_yaml_sidecar = root.join("storage/app/public/assets/heroes/.meta/w3-bad-yaml.png.yaml");
        fs::write(&bad_yaml_sidecar, "alt: [unclosed\n\t::::")?;
        let bad_yaml_prop = create!(AiProposal {
            kind: "alt_text",
            status: "pending",
            target_key: uploaded_bad_yaml.path.clone(),
            collection: None::<String>,
            site: Some("default".to_owned()),
            payload_json: json!({ "alt": "Valid alt text" }).to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;
        let bad_yaml_resp = app
            .post(format!("/cp/ai/proposals/{}/approve", bad_yaml_prop.id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        bad_yaml_resp.assert_unprocessable();
        assert_eq!(bad_yaml_resp.json()["error"], "meta_update_failed");

        //    - Filesystem I/O error (sidecar path replaced with directory -> EISDIR) -> generic
        //      500 `meta_update_failed` with ZERO raw workspace path leaked and proposal rolled back.
        let io_err_sidecar = root.join("storage/app/public/assets/heroes/.meta/w3-io-err.png.yaml");
        let _ = fs::remove_file(&io_err_sidecar);
        fs::create_dir_all(&io_err_sidecar)?;
        let io_err_prop = create!(AiProposal {
            kind: "alt_text",
            status: "pending",
            target_key: uploaded_io_err.path.clone(),
            collection: None::<String>,
            site: Some("default".to_owned()),
            payload_json: json!({ "alt": "Valid alt text" }).to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;
        let io_err_resp = app
            .post(format!("/cp/ai/proposals/{}/approve", io_err_prop.id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        io_err_resp.assert_status(500);
        let io_err_text = io_err_resp.text();
        let io_err_json: Value = serde_json::from_str(&io_err_text).unwrap();
        assert_eq!(io_err_json["error"], "meta_update_failed");
        assert_eq!(io_err_json["message"], "Failed to update asset metadata.");
        assert!(
            !io_err_text.contains(&root.display().to_string()),
            "500 error must never leak raw filesystem paths: {io_err_text}"
        );
        assert_eq!(
            AiProposal::find_or_fail(io_err_prop.id).await?.status,
            "pending",
            "failed media update must roll back claimed proposal to pending"
        );

        Ok::<(), laravel::Error>(())
    })
    .await?;

    // 4. Companion settings test: transient `STOKE_CP_PREFIX` env override must NOT be baked
    //    into `config/stoke.yaml` when saving via `PUT /custom-admin/settings` or `/settings/ai`!
    let dir_prefix = build_workspace(true);
    let prefix_root = dir_prefix.path();
    let app_prefix = app::app::configure_with_root(prefix_root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("WORKFLOW_STORE", "database"),
            ("APP_URL", "http://localhost:8000"),
            ("STOKE_CP_PREFIX", "/custom-admin"),
        ])
        .refresh_database()
        .create();

    app_prefix
        .scope(async || {
            let admin = create_super_admin().await?;

            app_prefix
                .put("/custom-admin/settings")
                .acting_as(&admin)
                .header("accept", "application/json")
                .json(json!({
                    "brandName": "Fieldnotes Updated",
                    "accentHex": "#1B1B1F"
                }))
                .await
                .assert_ok();

            let disk_after_settings = fs::read_to_string(prefix_root.join("config/stoke.yaml"))?;
            assert!(
                !disk_after_settings.contains("/custom-admin"),
                "PUT /settings must not bake transient STOKE_CP_PREFIX into config/stoke.yaml:\n{disk_after_settings}"
            );

            app_prefix
                .put("/custom-admin/settings/ai")
                .acting_as(&admin)
                .header("accept", "application/json")
                .json(json!({
                    "enabled": true,
                    "draftOnlyPolicy": true
                }))
                .await
                .assert_ok();

            let disk_after_ai = fs::read_to_string(prefix_root.join("config/stoke.yaml"))?;
            assert!(
                !disk_after_ai.contains("/custom-admin"),
                "PUT /settings/ai must not bake transient STOKE_CP_PREFIX into config/stoke.yaml:\n{disk_after_ai}"
            );

            Ok(())
        })
        .await
}

#[laravel::test]
async fn mcp_update_asset_meta_stages_in_ai_inbox_enforces_etag_and_applies_full_patch()
-> laravel::Result<()> {
    let dir = build_workspace(true);
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;
        let broadcasts = broadcast::fake();

        let state = laravel::resolve::<app::state::AppState>().await?;
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([20, 40, 80, 255]));
        let mut png_bytes = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png_bytes, image::ImageFormat::Png)
            .expect("encode png");
        let uploaded = state
            .media_service
            .upload(
                "heroes/editorial.png",
                png_bytes.into_inner(),
                Some("image/png"),
            )
            .await
            .expect("upload png");
        let seeded_meta = state
            .media_service
            .update_meta(
                &uploaded.path,
                stoke_media::AssetMetaUpdate::new()
                    .with_caption(Some("Temporary caption to clear")),
            )
            .await
            .expect("seed caption");
        let seeded_etag = stoke_media::asset_meta_etag(&seeded_meta).expect("seeded etag");

        // Mint an MCP PAT with full scopes (site-wide draft_only_policy=true still stages writes).
        let create_resp = app
            .post("/cp/settings/tokens")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "name": "media-bot",
                "scopes": ["mcp:read", "mcp:write", "mcp:publish"],
                "draftOnly": false,
                "expiresInDays": 30,
                "rateLimitRpm": 120
            }))
            .await;
        create_resp.assert_created();
        let plaintext = create_resp.json()["token"]
            .as_str()
            .expect("pat")
            .to_owned();

        let session_id = initialize_mcp_session(&app, &plaintext).await;

        // 1. First MCP update_asset_meta stages proposal #1 without touching `.meta/*.yaml`.
        let staged1 = call_mcp_tool(
            &app,
            &plaintext,
            &session_id,
            2,
            "update_asset_meta",
            json!({
                "path": "heroes/editorial.png",
                "alt": "First staged alt",
                "expected_etag": seeded_etag
            }),
        )
        .await;
        assert_eq!(staged1["staged"], true);
        assert_eq!(staged1["policy_downgraded_to_draft"], true);
        assert_eq!(staged1["status"], "pending");
        let proposal1_id = staged1["proposal_id"].as_i64().expect("proposal1 id");

        // 2. Second MCP update_asset_meta for same asset supersedes proposal #1 and stages #2
        //    with alt, credit, focal_point, and clear_caption.
        let staged2 = call_mcp_tool(
            &app,
            &plaintext,
            &session_id,
            3,
            "update_asset_meta",
            json!({
                "path": "heroes/editorial.png",
                "alt": "Editorial studio hero",
                "credit": "Photo by Samira",
                "focal_point": [0.25, 0.75],
                "clear_caption": true,
                "expected_etag": seeded_etag,
                "commit_message": "Stage accessible alt and credit"
            }),
        )
        .await;
        assert_eq!(staged2["staged"], true);
        assert_eq!(staged2["policy_downgraded_to_draft"], true);
        let proposal2_id = staged2["proposal_id"].as_i64().expect("proposal2 id");
        assert_ne!(proposal1_id, proposal2_id);

        assert_eq!(
            app::models::AiProposal::find_or_fail(proposal1_id)
                .await?
                .status,
            "rejected",
            "newer MCP staging must supersede previous pending proposal"
        );

        // Disk sidecar must still be untouched prior to CP approval.
        let before_approve = state
            .media_service
            .get_meta(&uploaded.path)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before_approve.alt, None);
        assert_eq!(
            before_approve.caption.as_deref(),
            Some("Temporary caption to clear")
        );

        // Exactly one `McpActionLogged` broadcast per staged `update_asset_meta` call (no duplicates),
        // with `outcome: "awaiting_approval"`.
        let staged_broadcasts: Vec<_> = broadcasts
            .broadcast_named("mcp.action.logged")
            .into_iter()
            .filter(|ev| ev.payload["action"] == "mcp.tool.update_asset_meta")
            .collect();
        assert_eq!(
            staged_broadcasts.len(),
            2,
            "each staged update_asset_meta call must broadcast exactly once: {staged_broadcasts:?}"
        );
        assert!(
            staged_broadcasts
                .iter()
                .all(|ev| ev.payload["outcome"] == "awaiting_approval"),
            "staged update_asset_meta broadcasts must carry awaiting_approval outcome"
        );

        // 3. Staged proposal appears in GET /cp/ai-inbox with `hasProposedAlt: true` and
        //    activity row marked `held` / `Awaiting approval`.
        let inbox = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        inbox.assert_ok();
        let inbox_json: Value = inbox.json();
        assert_eq!(inbox_json["summary"]["altTextProposalsCount"], 1);
        assert_eq!(inbox_json["altTextProposals"][0]["id"], proposal2_id);
        assert_eq!(inbox_json["altTextProposals"][0]["hasProposedAlt"], true);
        assert_eq!(
            inbox_json["altTextProposals"][0]["proposedAlt"],
            "Editorial studio hero"
        );
        let staged_activity = inbox_json["activity"]
            .as_array()
            .expect("activity array")
            .iter()
            .find(|row| row["rawAction"] == "mcp.tool.update_asset_meta")
            .expect("update_asset_meta activity row");
        assert_eq!(staged_activity["outcome"], "awaiting_approval");
        assert_eq!(staged_activity["statusKind"], "held");
        assert_eq!(staged_activity["statusLabel"], "Awaiting approval");

        // 4. Approve via POST /cp/ai/proposals/{id}/approve applies alt, credit, focal_point, and clears caption.
        let approve_resp = app
            .post(format!("/cp/ai/proposals/{proposal2_id}/approve"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        approve_resp.assert_ok();

        let after_approve = state
            .media_service
            .get_meta(&uploaded.path)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after_approve.alt.as_deref(), Some("Editorial studio hero"));
        assert_eq!(after_approve.credit.as_deref(), Some("Photo by Samira"));
        assert_eq!(after_approve.focal_point, [0.25, 0.75]);
        assert_eq!(after_approve.caption, None);

        // 5. Credit/focalPoint-only staged proposal appears in AI Inbox and fails with 409 Conflict
        //    if sidecar ETag drifts before approval!
        let current_etag = stoke_media::asset_meta_etag(&after_approve).expect("current etag");
        let staged3 = call_mcp_tool(
            &app,
            &plaintext,
            &session_id,
            4,
            "update_asset_meta",
            json!({
                "path": "heroes/editorial.png",
                "credit": "Photo by Archive",
                "focal_point": [0.5, 0.25],
                "expected_etag": current_etag
            }),
        )
        .await;
        let proposal3_id = staged3["proposal_id"].as_i64().expect("proposal3 id");

        let inbox_credit_only = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        inbox_credit_only.assert_ok();
        let credit_only_json: Value = inbox_credit_only.json();
        assert_eq!(
            credit_only_json["altTextProposals"][0]["id"],
            proposal3_id
        );
        assert_eq!(
            credit_only_json["altTextProposals"][0]["hasProposedAlt"],
            false
        );

        // Simulate concurrent disk sidecar drift before human approves proposal #3.
        state
            .media_service
            .update_meta(
                &uploaded.path,
                stoke_media::AssetMetaUpdate::new().with_caption(Some("Concurrent human edit")),
            )
            .await
            .expect("concurrent sidecar edit");

        let conflict_resp = app
            .post(format!("/cp/ai/proposals/{proposal3_id}/approve"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(conflict_resp.status().as_u16(), 409);
        assert_eq!(conflict_resp.json()["error"], "etag_mismatch");
        assert_eq!(
            app::models::AiProposal::find_or_fail(proposal3_id)
                .await?
                .status,
            "pending",
            "409 conflict must leave proposal pending"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave1_security_and_correctness_regressions_activity_rbac_and_safe_proposal_approvals()
-> laravel::Result<()> {
    use app::models::{AiProposal, AuditLog};

    let dir = build_workspace(true);
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;
        let state = laravel::resolve::<app::state::AppState>().await?;

        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([90, 120, 150, 255]));
        let mut png_buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png_buf, image::ImageFormat::Png)
            .expect("encode png");
        let png_bytes = png_buf.into_inner();

        let alt_only_asset = state
            .media_service
            .upload("heroes/alt-only.png", png_bytes.clone(), Some("image/png"))
            .await
            .expect("upload alt-only");
        let credit_only_asset = state
            .media_service
            .upload("heroes/credit-only.png", png_bytes.clone(), Some("image/png"))
            .await
            .expect("upload credit-only");
        let clear_alt_asset = state
            .media_service
            .upload("heroes/clear-alt.png", png_bytes, Some("image/png"))
            .await
            .expect("upload clear-alt");

        state
            .media_service
            .update_meta(
                &credit_only_asset.path,
                stoke_media::AssetMetaUpdate::new().with_alt(Some("Keep existing alt")),
            )
            .await
            .expect("seed existing alt on credit-only asset");
        state
            .media_service
            .update_meta(
                &clear_alt_asset.path,
                stoke_media::AssetMetaUpdate::new().with_alt(Some("Old alt to remove")),
            )
            .await
            .expect("seed alt to clear");

        // 1. RBAC Regression: user with `ai.view` + `entries.view:articles` (NO `assets.view`)
        //    MUST NOT see an `mcp.tool.update_asset_meta` activity row even if its `diff_summary`
        //    contains forged JSON `{"collection":"articles"}` or its `target_path` resembles a
        //    collection path!
        let _forged_mcp_asset_log = create!(AuditLog {
            actor_type: "mcp_agent",
            actor_id: Some("mcp_token:99".to_owned()),
            transport: Some("streamable_http".to_owned()),
            action: "mcp.tool.update_asset_meta",
            target_path: Some("content/collections/articles/fake-asset.png".to_owned()),
            diff_summary: Some(json!({ "collection": "articles" }).to_string()),
            outcome: "ok",
        })
        .await?;
        let _forged_mcp_entry_log = create!(AuditLog {
            actor_type: "mcp_agent",
            actor_id: Some("mcp_token:99".to_owned()),
            transport: Some("streamable_http".to_owned()),
            action: "mcp.tool.get_entry",
            target_path: Some("content/collections/pages/secret.md".to_owned()),
            diff_summary: Some(json!({ "collection": "articles" }).to_string()),
            outcome: "ok",
        })
        .await?;

        let articles_only_role = create!(Role {
            handle: "articles_no_assets_w1",
            title: "Articles Only",
            permissions: json!(["ai.view", "entries.view:articles"]),
        })
        .await?;
        let articles_only_user = create!(User {
            name: "Articles Only Viewer",
            email: "articles-only-w1@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&articles_only_user, &articles_only_role).await?;

        let scoped_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&articles_only_user)
            .header("accept", "application/json")
            .await
            .json();
        let scoped_actions: Vec<&str> = scoped_inbox["activity"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["rawAction"].as_str())
            .collect();
        assert!(
            !scoped_actions.contains(&"mcp.tool.update_asset_meta"),
            "user without assets.view must never see forged mcp.tool.update_asset_meta row: {scoped_actions:?}"
        );
        assert!(
            !scoped_actions.contains(&"mcp.tool.get_entry"),
            "forged MCP diff_summary JSON must never grant collection visibility: {scoped_actions:?}"
        );

        // User WITH `assets.view` DOES see `mcp.tool.update_asset_meta`.
        let assets_viewer_role = create!(Role {
            handle: "assets_viewer_w1",
            title: "Assets Viewer",
            permissions: json!(["ai.view", "assets.view"]),
        })
        .await?;
        let assets_viewer_user = create!(User {
            name: "Assets Viewer",
            email: "assets-viewer-w1@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&assets_viewer_user, &assets_viewer_role).await?;
        let assets_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&assets_viewer_user)
            .header("accept", "application/json")
            .await
            .json();
        assert!(
            assets_inbox["activity"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["rawAction"] == "mcp.tool.update_asset_meta"),
            "user with assets.view should see mcp.tool.update_asset_meta"
        );

        // 2. Safe Bulk vs Single-Item Asset Proposals:
        //    Seed one alt-only proposal, one MCP credit+focalPoint proposal, and one MCP clearAlt proposal.
        let p_alt_only = create!(AiProposal {
            kind: "alt_text",
            status: "pending",
            target_key: alt_only_asset.path.clone(),
            collection: None::<String>,
            site: None::<String>,
            payload_json: json!({
                "alt": "Safe bulk alt text"
            })
            .to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;
        let p_credit_only = create!(AiProposal {
            kind: "alt_text",
            status: "pending",
            target_key: credit_only_asset.path.clone(),
            collection: None::<String>,
            site: None::<String>,
            payload_json: json!({
                "source": "mcp",
                "credit": "Photo by Nadia",
                "focalPoint": [0.3, 0.7]
            })
            .to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;
        let p_clear_alt = create!(AiProposal {
            kind: "alt_text",
            status: "pending",
            target_key: clear_alt_asset.path.clone(),
            collection: None::<String>,
            site: None::<String>,
            payload_json: json!({
                "source": "mcp",
                "clearAlt": true
            })
            .to_string(),
            requested_by_user_id: Some(admin.id),
            decided_by_user_id: None::<i64>,
            decided_at: None::<laravel::time::Timestamp>,
        })
        .await?;

        // Verify DTO fields exposed by GET /cp/ai-inbox.
        let admin_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await
            .json();
        let alt_list = admin_inbox["altTextProposals"].as_array().unwrap();
        let dto_credit = alt_list
            .iter()
            .find(|p| p["id"] == p_credit_only.id)
            .expect("credit-only proposal in inbox");
        assert_eq!(dto_credit["source"], "mcp");
        assert_eq!(dto_credit["proposedCredit"], "Photo by Nadia");
        assert_eq!(dto_credit["hasNonAltPatch"], true);
        let dto_clear = alt_list
            .iter()
            .find(|p| p["id"] == p_clear_alt.id)
            .expect("clear-alt proposal in inbox");
        assert_eq!(dto_clear["clearAlt"], true);
        assert_eq!(dto_clear["hasNonAltPatch"], true);

        // `approve-all` approves ONLY the alt-only proposal and skips both non-alt MCP proposals!
        let bulk_resp = app
            .post("/cp/ai/proposals/approve-all")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "kind": "alt_text" }))
            .await;
        bulk_resp.assert_ok();
        let bulk_json: Value = bulk_resp.json();
        assert_eq!(bulk_json["approvedCount"], 1);
        assert_eq!(bulk_json["failedCount"], 0);
        assert_eq!(bulk_json["skippedCount"], 2);
        assert_eq!(bulk_json["remainingCount"], 2);

        assert_eq!(AiProposal::find_or_fail(p_alt_only.id).await?.status, "approved");
        assert_eq!(AiProposal::find_or_fail(p_credit_only.id).await?.status, "pending");
        assert_eq!(AiProposal::find_or_fail(p_clear_alt.id).await?.status, "pending");

        // Single-item approve succeeds for `credit`-only proposal even when `alt: ""` is passed
        // (leaving existing alt untouched while applying credit + focal point).
        let approve_credit = app
            .post(format!("/cp/ai/proposals/{}/approve", p_credit_only.id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "alt": "" }))
            .await;
        approve_credit.assert_ok();
        let credit_meta = state
            .media_service
            .get_meta(&credit_only_asset.path)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(credit_meta.alt.as_deref(), Some("Keep existing alt"));
        assert_eq!(credit_meta.credit.as_deref(), Some("Photo by Nadia"));
        assert_eq!(credit_meta.focal_point, [0.3, 0.7]);

        // Single-item approve succeeds for `clear_alt: true` proposal with empty `alt: ""`
        // (clearing the existing alt text cleanly).
        let approve_clear = app
            .post(format!("/cp/ai/proposals/{}/approve", p_clear_alt.id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "alt": "" }))
            .await;
        approve_clear.assert_ok();
        let cleared_meta = state
            .media_service
            .get_meta(&clear_alt_asset.path)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleared_meta.alt, None);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn mcp_tokens_client_snippets_use_slugified_brand_key_and_preserve_stdio_key()
-> laravel::Result<()> {
    let dir = build_workspace(true);
    let app = build_app(dir.path());

    app.scope(async || {
        let admin = create_super_admin().await?;

        // 1. `GET /cp/settings/tokens` emits `stoke-fieldnotes-journal` for remote HTTP clients
        //    while preserving `"stoke"` for project-local `stdio`.
        let list_resp = app
            .get("/cp/settings/tokens")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        list_resp.assert_ok();
        let list_json: Value = list_resp.json();
        let claude: Value = serde_json::from_str(
            list_json["snippets"]["claudeCode"]
                .as_str()
                .expect("claudeCode snippet"),
        )
        .expect("valid claudeCode JSON");
        let cursor: Value = serde_json::from_str(
            list_json["snippets"]["cursor"]
                .as_str()
                .expect("cursor snippet"),
        )
        .expect("valid cursor JSON");
        let stdio: Value = serde_json::from_str(
            list_json["snippets"]["stdio"]
                .as_str()
                .expect("stdio snippet"),
        )
        .expect("valid stdio JSON");

        assert!(claude["mcpServers"]["stoke-fieldnotes-journal"].is_object());
        assert!(claude["mcpServers"].get("stoke").is_none());
        assert!(cursor["mcpServers"]["stoke-fieldnotes-journal"].is_object());
        assert!(cursor["mcpServers"].get("stoke").is_none());
        assert!(stdio["mcpServers"]["stoke"].is_object());

        // 2. `POST /cp/settings/tokens` reveal snippets match the exact same multi-project key.
        let create_resp = app
            .post("/cp/settings/tokens")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "name": "multi-project-bot",
                "scopes": ["mcp:read"],
                "draftOnly": true
            }))
            .await;
        create_resp.assert_created();
        let create_json: Value = create_resp.json();
        let revealed_claude: Value = serde_json::from_str(
            create_json["snippets"]["claudeCode"]
                .as_str()
                .expect("revealed claudeCode snippet"),
        )
        .expect("valid revealed claudeCode JSON");
        let revealed_stdio: Value = serde_json::from_str(
            create_json["snippets"]["stdio"]
                .as_str()
                .expect("revealed stdio snippet"),
        )
        .expect("valid revealed stdio JSON");
        assert!(revealed_claude["mcpServers"]["stoke-fieldnotes-journal"].is_object());
        assert!(revealed_stdio["mcpServers"]["stoke"].is_object());

        Ok(())
    })
    .await
}
