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
        app.post(format!("/cp/ai/reviews/{review_id}/approve"))
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();
        app.post(format!("/cp/ai/reviews/{review_id}/reject"))
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();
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
