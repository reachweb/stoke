//! Integration tests for Wave 3 (`T9.5`) — Control Panel Git Push, Fetch, Conflict Recovery,
//! Sync Retry, Remote Connection Test, Settings API, Shared Git Summary, RBAC Matrix, and CSRF.

use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;

use app::events::GitSyncUpdated;
use app::models::{AuditLog, GitSyncRun, Role, User};
use app::services::git_automation::{GitAutomationOverrides, GitAutomationService};
use laravel::Application;
use laravel::broadcast;
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use stoke_git::GitAuthSecrets;
use tempfile::TempDir;

const TEST_SECRET_TOKEN: &str = "github_pat_cpWave3SuperSecretTokenNeverLeak99887766";

fn git_cmd(root: &Path, args: &[&str]) -> String {
    let output = StdCommand::new("git")
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "user.name=Init Bot", "-c", "user.email=init@stoke.test"])
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn write_file(root: &Path, rel: &str, body: &str) {
    let abs = root.join(rel);
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&abs, body).unwrap();
}

fn build_git_workspace(auto_push: bool) -> (TempDir, TempDir) {
    let bare = TempDir::new().expect("bare remote temp dir");
    git_cmd(bare.path(), &["init", "--bare", "-b", "main"]);

    let work = TempDir::new().expect("workspace temp dir");
    let root = work.path();
    git_cmd(root, &["init", "-b", "main"]);

    write_file(
        root,
        "config/stoke.yaml",
        &format!(
            r#"
brand:
  name: Fieldnotes Journal
  cp_prefix: /cp
sites:
  - handle: default
    name: Fieldnotes Journal
    locale: en
    url_prefix: /
    url: "${{APP_URL:-http://127.0.0.1:8000}}"
    default: true
git:
  enabled: true
  branch: main
  remote: origin
  auto_commit: false
  auto_push: {auto_push}
  queue:
    enabled: true
    dispatch_delay_seconds: 60
  conflict_strategy: rebase_or_fail
  auth:
    method: pat
"#
        ),
    );
    write_file(
        root,
        "blueprints/collections/articles/article.yaml",
        "handle: article\nnamespace: collections/articles\ntitle: Article\nsections:\n  main:\n    display: Content\n    placement: main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n",
    );
    write_file(
        root,
        "content/collections/articles/collection.yaml",
        "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show.html\ndefault_blueprint: collections/articles/article\n",
    );
    write_file(
        root,
        "content/collections/articles/hello.md",
        "---\nid: 01JCPGIT000000000000000001\nblueprint: collections/articles/article\ntitle: Hello\nslug: hello\nstatus: published\n---\nLine 1.\n",
    );

    git_cmd(root, &["add", "."]);
    git_cmd(root, &["commit", "-m", "chore: initial site"]);
    let bare_url = bare.path().to_string_lossy().into_owned();
    git_cmd(root, &["remote", "add", "origin", &bare_url]);
    git_cmd(root, &["push", "-u", "origin", "main"]);

    (bare, work)
}

fn build_cp_git_app(root: &Path, queue_connection: &str, token: Option<&str>) -> Application {
    let automation = GitAutomationService::new();
    let mut secrets = GitAuthSecrets::default();
    if let Some(tok) = token {
        secrets = secrets.with_token(tok);
    }
    automation.set_overrides(GitAutomationOverrides {
        allow_local_remotes_for_tests: true,
        github_client_override: None,
        secrets_override: Some(secrets),
    });

    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1naXQtYXV0b21hdGlvbi1rZXktMzI=",
            ),
            ("APP_URL", "http://localhost:8000"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("QUEUE_CONNECTION", queue_connection),
            ("CACHE_STORE", "database"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-w3-test"),
            ("REVERB_APP_KEY", "stoke-w3-key"),
            ("REVERB_APP_SECRET", "stoke-w3-secret"),
            ("REVERB_HOST", "127.0.0.1"),
            ("REVERB_PORT", "8080"),
            ("REVERB_SCHEME", "http"),
        ])
        .with_services(move |services| {
            services.instance(automation);
        })
        .refresh_database()
        .create()
}

async fn create_user_with_permissions(
    name: &str,
    email: &str,
    role_handle: &str,
    permissions: &[&str],
) -> laravel::Result<User> {
    let user = create!(User {
        name: name.to_owned(),
        email: email.to_owned(),
        password: "super-secret-password-123",
        is_super_admin: false,
    })
    .await?;
    let role = create!(Role {
        handle: role_handle.to_owned(),
        title: role_handle.to_owned(),
        permissions: json!(permissions),
    })
    .await?;
    let uid = user.id;
    let rid = role.id;
    db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
        .insert()
        .await?;
    Ok(user)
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

#[laravel::test]
async fn cp_git_rbac_matrix_enforces_view_commit_push_and_manage_boundaries() -> laravel::Result<()>
{
    let (_bare, work) = build_git_workspace(false);
    let app = build_cp_git_app(work.path(), "sync", Some(TEST_SECRET_TOKEN));

    let (no_git, viewer, committer, pusher, manager) = app
        .scope(async || {
            let no_git = create_user_with_permissions(
                "No Git",
                "nogit@fieldnotes.dev",
                "reader",
                &["entries.view"],
            )
            .await?;
            let viewer = create_user_with_permissions(
                "Git Viewer",
                "viewer@fieldnotes.dev",
                "git-viewer",
                &["git.view"],
            )
            .await?;
            let committer = create_user_with_permissions(
                "Git Committer",
                "committer@fieldnotes.dev",
                "git-committer",
                &["git.commit"],
            )
            .await?;
            let pusher = create_user_with_permissions(
                "Git Pusher",
                "pusher@fieldnotes.dev",
                "git-pusher",
                &["git.push"],
            )
            .await?;
            let manager = create_user_with_permissions(
                "Git Manager",
                "manager@fieldnotes.dev",
                "git-manager",
                &["git.manage"],
            )
            .await?;
            Ok::<_, laravel::Error>((no_git, viewer, committer, pusher, manager))
        })
        .await?;

    // Modify a tracked file so commit endpoints have a real change.
    write_file(
        work.path(),
        "content/collections/articles/hello.md",
        "---\nid: 01JCPGIT000000000000000001\nblueprint: collections/articles/article\ntitle: Hello Updated\nslug: hello\nstatus: published\n---\nLine 1 updated.\n",
    );

    // 1. User without any Git permissions receives 403 across every Git & Git-settings route.
    for (method, path) in [
        ("GET", "/cp/git"),
        ("GET", "/cp/git/diff?path=content/collections/articles/hello.md"),
        ("POST", "/cp/git/commit"),
        ("POST", "/cp/git/push"),
        ("POST", "/cp/git/fetch"),
        ("POST", "/cp/git/conflict/push-branch"),
        ("POST", "/cp/git/sync/01JFAKE0000000000000000001/retry"),
        ("POST", "/cp/git/test-connection"),
        ("GET", "/cp/settings/git"),
        ("PUT", "/cp/settings/git"),
    ] {
        let resp = match method {
            "GET" => app
                .get(path)
                .acting_as(&no_git)
                .header("Accept", "application/json")
                .await,
            "PUT" => app
                .put(path)
                .acting_as(&no_git)
                .header("Accept", "application/json")
                .json(json!({ "autoPush": true }))
                .await,
            _ => app
                .post(path)
                .acting_as(&no_git)
                .header("Accept", "application/json")
                .json(json!({}))
                .await,
        };
        assert_eq!(
            resp.status(),
            403,
            "no_git user MUST receive 403 on {method} {path}, got {}",
            resp.status()
        );
    }

    // 2. `git.view` can inspect `/cp/git` (`canCommit=false`, `canPush=false`, `canManageGit=false`)
    //    but cannot commit, push, fetch, recover, test connection, or manage settings.
    let viewer_index = app
        .get("/cp/git")
        .acting_as(&viewer)
        .header("Accept", "application/json")
        .await;
    viewer_index.assert_ok();
    let viewer_body = viewer_index.text();
    assert!(
        !viewer_body.contains(TEST_SECRET_TOKEN),
        "GET /cp/git must never leak Git token secret"
    );
    let viewer_json: Value = viewer_index.json();
    assert_eq!(viewer_json["canCommit"], false);
    assert_eq!(viewer_json["canPush"], false);
    assert_eq!(viewer_json["canManageGit"], false);
    assert_eq!(viewer_json["pushConfig"]["secrets"]["tokenConfigured"], true);

    for path in [
        "/cp/git/commit",
        "/cp/git/push",
        "/cp/git/fetch",
        "/cp/git/conflict/push-branch",
        "/cp/git/test-connection",
    ] {
        let resp = app
            .post(path)
            .acting_as(&viewer)
            .header("Accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(resp.status(), 403, "git.view must get 403 on POST {path}");
    }
    let viewer_settings = app
        .get("/cp/settings/git")
        .acting_as(&viewer)
        .header("Accept", "application/json")
        .await;
    assert_eq!(viewer_settings.status(), 403);

    // 3. `git.commit` (WITHOUT `git.push`) MUST be denied when requesting `push: true` on
    //    `POST /cp/git/commit`, BEFORE staging/committing the file, AND denied on `/cp/git/push`.
    let head_before = git_cmd(work.path(), &["rev-parse", "HEAD"]);
    let commit_and_push_denied = app
        .post("/cp/git/commit")
        .acting_as(&committer)
        .header("Accept", "application/json")
        .json(json!({
            "paths": ["content/collections/articles/hello.md"],
            "message": "content: attempt commit+push without git.push",
            "push": true,
        }))
        .await;
    assert_eq!(
        commit_and_push_denied.status(),
        403,
        "git.commit without git.push MUST receive 403 for push=true"
    );
    assert_eq!(
        git_cmd(work.path(), &["rev-parse", "HEAD"]),
        head_before,
        "failed push=true RBAC check must not commit anything locally"
    );

    // Same user committing WITHOUT `push: true` succeeds locally.
    let commit_local_ok = app
        .post("/cp/git/commit")
        .acting_as(&committer)
        .header("Accept", "application/json")
        .json(json!({
            "paths": ["content/collections/articles/hello.md"],
            "message": "content: local commit by committer",
        }))
        .await;
    commit_local_ok.assert_ok();
    assert_ne!(git_cmd(work.path(), &["rev-parse", "HEAD"]), head_before);

    // Committer still cannot push, fetch, test connection, or manage Git settings.
    for path in ["/cp/git/push", "/cp/git/fetch", "/cp/git/test-connection"] {
        let resp = app
            .post(path)
            .acting_as(&committer)
            .header("Accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(resp.status(), 403, "git.commit must get 403 on POST {path}");
    }
    assert_eq!(
        app.put("/cp/settings/git")
            .acting_as(&committer)
            .header("Accept", "application/json")
            .json(json!({ "autoPush": true }))
            .await
            .status(),
        403
    );

    // 4. `git.push` (WITHOUT `git.commit` or `git.manage`):
    //    - CAN view `/cp/git` (`canCommit=false`, `canPush=true`, `canManageGit=false`)
    //    - CANNOT commit or pass `mode: "commit_and_push"` to `/cp/git/push`
    //    - CAN push (`push_only`) and fetch
    //    - CANNOT test connection or edit `/cp/settings/git`
    let pusher_index = app
        .get("/cp/git")
        .acting_as(&pusher)
        .header("Accept", "application/json")
        .await;
    pusher_index.assert_ok();
    let pusher_json: Value = pusher_index.json();
    assert_eq!(pusher_json["canCommit"], false);
    assert_eq!(pusher_json["canPush"], true);
    assert_eq!(pusher_json["canManageGit"], false);

    assert_eq!(
        app.post("/cp/git/commit")
            .acting_as(&pusher)
            .header("Accept", "application/json")
            .json(json!({ "paths": ["content/collections/articles/hello.md"], "message": "nope" }))
            .await
            .status(),
        403
    );
    for commit_smuggling_mode in ["commit_and_push", "pull_request"] {
        assert_eq!(
            app.post("/cp/git/push")
                .acting_as(&pusher)
                .header("Accept", "application/json")
                .json(json!({ "mode": commit_smuggling_mode }))
                .await
                .status(),
            403,
            "git.push without git.commit must not smuggle {commit_smuggling_mode}"
        );
    }

    let pusher_push_ok = app
        .post("/cp/git/push")
        .acting_as(&pusher)
        .header("Accept", "application/json")
        .json(json!({}))
        .await;
    pusher_push_ok.assert_ok();
    let push_json: Value = pusher_push_ok.json();
    assert_eq!(push_json["ok"], true);
    assert_eq!(push_json["status"], "pushed");

    let pusher_fetch_ok = app
        .post("/cp/git/fetch")
        .acting_as(&pusher)
        .header("Accept", "application/json")
        .await;
    pusher_fetch_ok.assert_ok();

    assert_eq!(
        app.post("/cp/git/test-connection")
            .acting_as(&pusher)
            .header("Accept", "application/json")
            .await
            .status(),
        403
    );
    assert_eq!(
        app.put("/cp/settings/git")
            .acting_as(&pusher)
            .header("Accept", "application/json")
            .json(json!({ "autoPush": true }))
            .await
            .status(),
        403
    );

    // 5. `git.manage` CAN view/edit `/cp/settings/git` and run `POST /cp/git/test-connection`.
    let manager_settings = app
        .get("/cp/settings/git")
        .acting_as(&manager)
        .header("Accept", "application/json")
        .await;
    manager_settings.assert_ok();

    let manager_test_conn = app
        .post("/cp/git/test-connection")
        .acting_as(&manager)
        .header("Accept", "application/json")
        .await;
    manager_test_conn.assert_ok();
    let test_conn_raw = manager_test_conn.text();
    assert!(
        !test_conn_raw.contains(TEST_SECRET_TOKEN),
        "POST /cp/git/test-connection must never expose secrets"
    );
    let test_conn_json: Value = manager_test_conn.json();
    assert_eq!(test_conn_json["ok"], true);
    assert_eq!(test_conn_json["result"]["remote"], "origin");
    assert_eq!(test_conn_json["result"]["branchExistsOnRemote"], true);

    Ok(())
}

#[laravel::test]
async fn cp_git_commit_and_push_queued_fetch_live_props_and_shared_summary() -> laravel::Result<()>
{
    let (bare, work) = build_git_workspace(false);
    let app = build_cp_git_app(work.path(), "database", Some(TEST_SECRET_TOKEN));

    let (admin, no_git_user) = app
        .scope(async || {
            let admin = create_super_admin().await?;
            let no_git = create_user_with_permissions(
                "Editor Only",
                "editor@fieldnotes.dev",
                "entries-reader",
                &["entries.view"],
            )
            .await?;
            Ok::<_, laravel::Error>((admin, no_git))
        })
        .await?;

    // Verify Inertia `GET /cp/git` emits live props, strict no-store headers, and zero secrets.
    let inertia_page = app.get("/cp/git").acting_as(&admin).await;
    inertia_page.assert_ok();
    assert_eq!(
        inertia_page.header("cache-control"),
        Some("private, no-store, max-age=0")
    );
    let inertia_raw = inertia_page.text();
    assert!(
        !inertia_raw.contains(TEST_SECRET_TOKEN),
        "Inertia GET /cp/git must never contain Git secrets"
    );
    let page = inertia_page.assert_inertia();
    let page_data = page.page();
    assert_eq!(page_data.component, "Git/Index");
    assert_eq!(page_data.props["canPush"], true);
    assert_eq!(page_data.props["canManageGit"], true);
    assert_eq!(page_data.props["pushUrl"], "/cp/git/push");
    assert_eq!(page_data.props["fetchUrl"], "/cp/git/fetch");
    assert_eq!(page_data.props["gitSettingsUrl"], "/cp/settings/git");
    assert_eq!(
        page_data.props["pushConfig"]["secrets"]["tokenConfigured"],
        true
    );

    // Edit content file and invoke `POST /cp/git/commit` with `push: true` under database queue.
    write_file(
        work.path(),
        "content/collections/articles/queued-post.md",
        "---\nid: 01JCPGIT000000000000000002\nblueprint: collections/articles/article\ntitle: Queued Push\nslug: queued-post\nstatus: published\n---\nQueued body.\n",
    );

    let broadcasts = app
        .scope(async || Ok::<_, laravel::Error>(broadcast::fake()))
        .await?;

    let commit_push_resp = app
        .post("/cp/git/commit")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({
            "paths": ["content/collections/articles/queued-post.md"],
            "message": "content(articles): add queued-post",
            "push": true,
        }))
        .await;
    commit_push_resp.assert_ok();
    let commit_push_json: Value = commit_push_resp.json();
    assert_eq!(commit_push_json["ok"], true);
    assert_eq!(commit_push_json["pushed"], true);
    assert_eq!(commit_push_json["push"]["queued"], true);
    assert_eq!(commit_push_json["push"]["status"], "queued");
    let run_id = commit_push_json["push"]["runId"]
        .as_str()
        .expect("runId")
        .to_owned();

    // While queued, SharedGitSummary on `/cp/` shows `syncing: true` for authorized Git users
    // and hides sync metadata from users without `git.view`.
    let admin_dash = app.get("/cp/").acting_as(&admin).await;
    admin_dash.assert_ok();
    let admin_dash_page = admin_dash.assert_inertia();
    assert_eq!(admin_dash_page.page().props["nav"]["git"]["syncing"], true);
    assert_eq!(
        admin_dash_page.page().props["nav"]["git"]["syncedLabel"],
        "syncing…"
    );

    let restricted_dash = app.get("/cp/").acting_as(&no_git_user).await;
    restricted_dash.assert_ok();
    let restricted_dash_page = restricted_dash.assert_inertia();
    assert_eq!(
        restricted_dash_page.page().props["nav"]["git"]["syncing"],
        false,
        "users without git.view must not receive Git sync run metadata in shared nav"
    );

    // Run real database queue worker to execute the queued push.
    app.command("queue:work --queue=git --max-jobs=1 --stop-when-empty")
        .await
        .assert_successful();

    let local_head = git_cmd(work.path(), &["rev-parse", "HEAD"]);
    let bare_head = git_cmd(bare.path(), &["rev-parse", "refs/heads/main"]);
    assert_eq!(local_head.trim(), bare_head.trim());

    // Verify `git_sync_runs` row, `GitSyncUpdated` broadcast, and secret-free `audit_logs`.
    app.scope(async || {
        let run = GitSyncRun::query()
            .filter(GitSyncRun::run_id.eq(&run_id))
            .first()
            .await?
            .expect("sync run row");
        assert_eq!(run.status, "pushed");
        assert_eq!(run.commits_pushed, 1);

        let logs = AuditLog::query().get().await?;
        assert!(logs.iter().any(|l| l.action == "cp.git.commit"));
        assert!(logs.iter().any(|l| l.action == "cp.git.push"));
        for log in &logs {
            let dump = format!("{log:?}");
            assert!(
                !dump.contains(TEST_SECRET_TOKEN),
                "audit_logs must never contain Git secrets"
            );
        }
        Ok::<_, laravel::Error>(())
    })
    .await?;

    broadcasts.assert_broadcasted_where::<GitSyncUpdated>(|b| {
        !b.queued
            && b.channels == ["private-cp.git"]
            && b.payload["status"] == "pushed"
            && b.payload["commitsPushed"] == 1
    });

    // Advance the bare remote from an independent developer clone, then call `POST /cp/git/fetch`.
    let dev_clone = TempDir::new().expect("dev clone");
    git_cmd(
        dev_clone.path(),
        &[
            "clone",
            bare.path().to_str().expect("bare path"),
            dev_clone.path().to_str().expect("clone path"),
        ],
    );
    write_file(
        dev_clone.path(),
        "content/collections/articles/remote-only.md",
        "---\nid: 01JCPGIT000000000000000003\nblueprint: collections/articles/article\ntitle: Remote Edit\nslug: remote-only\nstatus: published\n---\nFrom developer.\n",
    );
    git_cmd(dev_clone.path(), &["add", "."]);
    git_cmd(dev_clone.path(), &["commit", "-m", "feat: dev commit"]);
    git_cmd(dev_clone.path(), &["push", "origin", "main"]);

    let fetch_resp = app
        .post("/cp/git/fetch")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .await;
    fetch_resp.assert_ok();
    let fetch_json: Value = fetch_resp.json();
    assert_eq!(fetch_json["ok"], true);
    assert_eq!(fetch_json["fetch"]["behind"], 1);
    assert_eq!(fetch_json["summary"]["behind"], 1);

    Ok(())
}

#[laravel::test]
async fn cp_git_conflict_recovery_branch_push_and_sync_retry() -> laravel::Result<()> {
    let (bare, work) = build_git_workspace(false);
    let app = build_cp_git_app(work.path(), "sync", Some(TEST_SECRET_TOKEN));

    let admin = app.scope(create_super_admin).await?;

    // Create a conflicting commit on the remote from a separate clone on the exact same line.
    let dev_clone = TempDir::new().expect("dev clone");
    git_cmd(
        dev_clone.path(),
        &[
            "clone",
            bare.path().to_str().expect("bare path"),
            dev_clone.path().to_str().expect("clone path"),
        ],
    );
    write_file(
        dev_clone.path(),
        "content/collections/articles/hello.md",
        "---\nid: 01JCPGIT000000000000000001\nblueprint: collections/articles/article\ntitle: Developer Version\nslug: hello\nstatus: published\n---\nDeveloper line.\n",
    );
    git_cmd(dev_clone.path(), &["add", "."]);
    git_cmd(dev_clone.path(), &["commit", "-m", "dev: conflicting edit"]);
    git_cmd(dev_clone.path(), &["push", "origin", "main"]);

    // Make a conflicting local commit on the same line via CP commit.
    write_file(
        work.path(),
        "content/collections/articles/hello.md",
        "---\nid: 01JCPGIT000000000000000001\nblueprint: collections/articles/article\ntitle: CMS Editor Version\nslug: hello\nstatus: published\n---\nCMS editor line.\n",
    );
    app.post("/cp/git/commit")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({
            "paths": ["content/collections/articles/hello.md"],
            "message": "content: cms conflicting edit",
        }))
        .await
        .assert_ok();

    // Push fails cleanly with 409 Conflict (`rebase_conflict`), aborts rebase with zero conflict
    // markers on disk, and leaks zero secrets.
    let conflict_resp = app
        .post("/cp/git/push")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({}))
        .await;
    assert_eq!(conflict_resp.status(), 409);
    let conflict_raw = conflict_resp.text();
    assert!(!conflict_raw.contains(TEST_SECRET_TOKEN));
    let conflict_json: Value = conflict_resp.json();
    assert_eq!(conflict_json["ok"], false);
    assert_eq!(conflict_json["error"], "rebase_conflict");
    assert!(
        conflict_json["conflictedFiles"]
            .as_array()
            .is_some_and(|arr| arr
                .iter()
                .any(|v| v.as_str() == Some("content/collections/articles/hello.md"))),
        "expected conflicted file in response: {conflict_json}"
    );

    let disk_content = fs::read_to_string(work.path().join("content/collections/articles/hello.md"))
        .expect("read hello.md");
    assert!(
        !disk_content.contains("<<<<<<<") && !disk_content.contains(">>>>>>>"),
        "rebase --abort must leave zero conflict markers on disk"
    );

    // `GET /cp/git` surfaces `activeConflict`, and SharedGitSummary flags `hasConflict: true`.
    let git_index = app
        .get("/cp/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .await;
    git_index.assert_ok();
    let git_json: Value = git_index.json();
    assert_eq!(git_json["activeConflict"]["kind"], "rebase_conflict");
    let conflict_run_id = git_json["activeConflict"]["runId"]
        .as_str()
        .expect("conflict runId")
        .to_owned();

    let dash = app.get("/cp/").acting_as(&admin).await;
    dash.assert_ok();
    let dash_page = dash.assert_inertia();
    assert_eq!(dash_page.page().props["nav"]["git"]["hasConflict"], true);
    assert_eq!(
        dash_page.page().props["nav"]["git"]["syncedLabel"],
        "conflict"
    );

    // `POST /cp/git/sync/{run_id}/retry` returns 404 for unknown run IDs.
    let missing_retry = app
        .post("/cp/git/sync/01JDOESNOTEXIST00000000000/retry")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .await;
    assert_eq!(missing_retry.status(), 404);

    // Retrying the conflicted run attempts the push again (still 409 conflict while unresolved).
    let retry_resp = app
        .post(format!("/cp/git/sync/{conflict_run_id}/retry"))
        .acting_as(&admin)
        .header("Accept", "application/json")
        .await;
    assert_eq!(retry_resp.status(), 409);

    // One-click recovery: `POST /cp/git/conflict/push-branch` pushes HEAD to a fresh
    // `stoke/conflict-*` branch on the remote and clears `activeConflict`!
    let recovery_resp = app
        .post("/cp/git/conflict/push-branch")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({
            "runId": conflict_run_id,
            "reason": "CMS editor conflict recovery",
        }))
        .await;
    recovery_resp.assert_ok();
    let recovery_json: Value = recovery_resp.json();
    assert_eq!(recovery_json["ok"], true);
    let recovery_branch = recovery_json["branch"]
        .as_str()
        .expect("recovery branch name");
    assert!(
        recovery_branch.starts_with("stoke/conflict-"),
        "expected stoke/conflict-* branch, got {recovery_branch}"
    );
    let recovery_run_id = recovery_json["runId"].as_str().expect("recovery runId");

    // Confirm the recovery branch exists on the bare remote.
    let remote_ref = git_cmd(
        bare.path(),
        &["rev-parse", &format!("refs/heads/{recovery_branch}")],
    );
    assert!(!remote_ref.trim().is_empty());

    // Confirm `activeConflict` is now cleared, and retrying a succeeded run returns 409.
    let after_recovery = app
        .get("/cp/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .await;
    after_recovery.assert_ok();
    let after_json: Value = after_recovery.json();
    assert!(
        after_json["activeConflict"].is_null(),
        "successful recovery branch push should clear activeConflict"
    );

    let retry_succeeded = app
        .post(format!("/cp/git/sync/{recovery_run_id}/retry"))
        .acting_as(&admin)
        .header("Accept", "application/json")
        .await;
    assert_eq!(retry_succeeded.status(), 409);
    assert_eq!(retry_succeeded.json()["error"], "run_not_retryable");

    Ok(())
}

#[laravel::test]
async fn cp_settings_git_updates_yaml_rejects_secrets_and_ssrf_and_supports_precognition()
-> laravel::Result<()> {
    let (_bare, work) = build_git_workspace(false);
    let app = build_cp_git_app(work.path(), "sync", Some(TEST_SECRET_TOKEN));

    let admin = app.scope(create_super_admin).await?;

    // 1. `GET /cp/settings/git` and `GET /cp/settings` expose secret presence without raw tokens.
    let settings_git = app
        .get("/cp/settings/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .await;
    settings_git.assert_ok();
    let settings_git_raw = settings_git.text();
    assert!(!settings_git_raw.contains(TEST_SECRET_TOKEN));
    let settings_git_json: Value = settings_git.json();
    assert_eq!(settings_git_json["gitSettings"]["remote"], "origin");
    assert_eq!(settings_git_json["gitSettings"]["authMethod"], "pat");
    assert_eq!(
        settings_git_json["gitSettings"]["secrets"]["tokenConfigured"],
        true
    );
    assert_eq!(settings_git_json["gitSettings"]["authReady"], true);

    let main_settings = app
        .get("/cp/settings")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .await;
    main_settings.assert_ok();
    assert!(!main_settings.text().contains(TEST_SECRET_TOKEN));
    let main_settings_json: Value = main_settings.json();
    assert_eq!(main_settings_json["gitSettingsUrl"], "/cp/settings/git");
    assert_eq!(main_settings_json["git"]["secrets"]["tokenConfigured"], true);

    // 2. Reject secret, server-path, and API-base-URL fields (fail-closed `deny_unknown_fields`) — never written.
    for secret_payload in [
        json!({ "token": "github_pat_neverPersistToYaml123456" }),
        json!({ "githubAppPrivateKey": "-----BEGIN PRIVATE KEY-----" }),
        json!({ "sshPrivateKey": "-----BEGIN OPENSSH PRIVATE KEY-----" }),
        json!({ "sshKnownHostsPath": "/etc/passwd" }),
        json!({ "sshKnownHostsPath": "/dev/null" }),
        json!({ "githubApiBaseUrl": "https://attacker.example/api/v3" }),
        json!({ "githubApiBaseUrl": "https://169.254.169.254/api" }),
        json!({ "githubApiBaseUrl": "https://127.0.0.1/api" }),
    ] {
        let rejected = app
            .put("/cp/settings/git")
            .acting_as(&admin)
            .header("Accept", "application/json")
            .json(secret_payload)
            .await;
        assert_eq!(
            rejected.status(),
            422,
            "secret/server-path/api-base fields must be rejected with 422 on PUT /cp/settings/git"
        );
    }

    // 3. Reject invalid semantic values.
    let same_pr_branch = app
        .put("/cp/settings/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({
            "pushMode": "pull_request",
            "branch": "main",
            "prBranch": "main",
        }))
        .await;
    assert_eq!(same_pr_branch.status(), 422);
    assert!(same_pr_branch.json()["errors"]["prBranch"].is_string());

    // 4. Precognition validates without mutating `config/stoke.yaml`.
    let precog_ok = app
        .put("/cp/settings/git")
        .acting_as(&admin)
        .header("Precognition", "true")
        .header("Precognition-Validate-Only", "dispatchDelaySeconds")
        .json(json!({ "dispatchDelaySeconds": 180 }))
        .await;
    assert_eq!(precog_ok.status(), 204);
    assert_eq!(
        precog_ok.header("precognition-success"),
        Some("true")
    );
    let yaml_after_precog =
        fs::read_to_string(work.path().join("config/stoke.yaml")).expect("read yaml");
    assert!(
        !yaml_after_precog.contains("180"),
        "precognitive validation must not mutate config/stoke.yaml"
    );

    // 5. Valid `PUT /cp/settings/git` persists atomically, reloads live config, and preserves
    //    `${APP_URL:-http://127.0.0.1:8000}` placeholder verbatim.
    let save_resp = app
        .put("/cp/settings/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({
            "autoPush": true,
            "dispatchDelaySeconds": 120,
            "pushMode": "pull_request",
            "prBranch": "stoke/editorial",
            "prBranchPrefix": "stoke/",
            "prDraft": true,
            "conflictStrategy": "rebase_then_pr",
            "commitCiSkip": true,
            "botName": "Fieldnotes Bot",
            "botEmail": "bot@fieldnotes.dev",
        }))
        .await;
    save_resp.assert_ok();
    let save_json: Value = save_resp.json();
    assert_eq!(save_json["ok"], true);
    assert_eq!(save_json["gitSettings"]["autoPush"], true);
    assert_eq!(save_json["gitSettings"]["dispatchDelaySeconds"], 120);
    assert_eq!(save_json["gitSettings"]["pushMode"], "pull_request");
    assert_eq!(save_json["gitSettings"]["prBranch"], "stoke/editorial");
    assert_eq!(save_json["gitSettings"]["prDraft"], true);
    assert_eq!(
        save_json["gitSettings"]["conflictStrategy"],
        "rebase_then_pr"
    );
    assert_eq!(save_json["gitSettings"]["commitCiSkip"], true);
    assert_eq!(save_json["gitSettings"]["botName"], "Fieldnotes Bot");
    assert_eq!(save_json["gitSettings"]["botEmail"], "bot@fieldnotes.dev");

    let saved_yaml = fs::read_to_string(work.path().join("config/stoke.yaml")).expect("read yaml");
    assert!(
        saved_yaml.contains("${APP_URL:-http://127.0.0.1:8000}"),
        "PUT /cp/settings/git must preserve env placeholders in config/stoke.yaml:\n{saved_yaml}"
    );
    assert!(!saved_yaml.contains("github_pat_neverPersistToYaml123456"));
    assert!(!saved_yaml.contains(TEST_SECRET_TOKEN));

    // 6. Explicit `null` / empty strings clear optional fields cleanly.
    let clear_resp = app
        .put("/cp/settings/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({
            "botName": null,
            "botEmail": "",
        }))
        .await;
    clear_resp.assert_ok();
    let clear_json: Value = clear_resp.json();
    assert!(clear_json["gitSettings"]["botName"].is_null());
    assert!(clear_json["gitSettings"]["botEmail"].is_null());

    Ok(())
}

#[laravel::test]
async fn cp_git_csrf_blocks_cross_site_mutations_and_allows_valid_csrf_token() -> laravel::Result<()>
{
    let (_bare, work) = build_git_workspace(false);
    let app = build_cp_git_app(work.path(), "sync", Some(TEST_SECRET_TOKEN));

    let _admin = app.scope(create_super_admin).await?;

    // Sign in via real session flow to obtain authenticated cookies + XSRF-TOKEN.
    let login_page = app.get("/cp/login").await;
    login_page.assert_ok();
    let login_csrf = login_page.cookie("XSRF-TOKEN").expect("login XSRF-TOKEN");

    let login_resp = app
        .post("/cp/login")
        .with_cookies_from(&login_page)
        .header("x-csrf-token", &login_csrf)
        .json(json!({
            "email": "samira@fieldnotes.dev",
            "password": "super-secret-password-123",
        }))
        .await;
    login_resp.assert_redirect();
    let session_csrf = login_resp
        .cookie("XSRF-TOKEN")
        .expect("authenticated XSRF-TOKEN");

    // Cross-site requests without CSRF token MUST fail with 403 + `X-CSRF-Error: token-mismatch`.
    for (method, path, body) in [
        ("POST", "/cp/git/push", json!({})),
        ("POST", "/cp/git/fetch", json!({})),
        ("POST", "/cp/git/conflict/push-branch", json!({})),
        (
            "POST",
            "/cp/git/sync/01JFAKE0000000000000000001/retry",
            json!({}),
        ),
        ("POST", "/cp/git/test-connection", json!({})),
        ("PUT", "/cp/settings/git", json!({ "autoPush": true })),
    ] {
        let resp = if method == "PUT" {
            app.put(path)
                .with_cookies_from(&login_resp)
                .header("sec-fetch-site", "cross-site")
                .header("accept", "application/json")
                .json(body)
                .await
        } else {
            app.post(path)
                .with_cookies_from(&login_resp)
                .header("sec-fetch-site", "cross-site")
                .header("accept", "application/json")
                .json(body)
                .await
        };
        assert_eq!(
            resp.status(),
            403,
            "cross-site {method} {path} without CSRF must return 403"
        );
        assert_eq!(resp.header("x-csrf-error"), Some("token-mismatch"));
    }

    // Valid CSRF token succeeds on both `POST /cp/git/test-connection` and `PUT /cp/settings/git`.
    let valid_test_conn = app
        .post("/cp/git/test-connection")
        .with_cookies_from(&login_resp)
        .header("accept", "application/json")
        .header("x-csrf-token", &session_csrf)
        .await;
    valid_test_conn.assert_ok();

    let valid_settings = app
        .put("/cp/settings/git")
        .with_cookies_from(&login_resp)
        .header("accept", "application/json")
        .header("x-csrf-token", &session_csrf)
        .json(json!({ "dispatchDelaySeconds": 90 }))
        .await;
    valid_settings.assert_ok();

    Ok(())
}

#[laravel::test]
async fn cp_settings_git_preserves_git_placeholders_env_overrides_and_validates_delay()
-> laravel::Result<()> {
    let (_bare, work) = build_git_workspace(false);

    // Put `${...}` placeholders directly under `git:` to verify saving an unrelated Git setting
    // (even when submitting a full 23-field payload) never clobbers placeholders or bakes env vars.
    write_file(
        work.path(),
        "config/stoke.yaml",
        r#"
brand:
  name: Fieldnotes
sites:
  - handle: default
    name: Fieldnotes
    locale: en
    url_prefix: /
    url: "${APP_URL:-http://127.0.0.1:8000}"
    default: true
git:
  enabled: true
  branch: "${STOKE_TEST_GIT_BRANCH:-main}"
  remote: origin
  auto_commit: false
  auto_push: false
  push_mode: direct
  pr_draft: false
  auth:
    method: pat
    github_app_id: "${STOKE_TEST_APP_ID:-123456}"
"#,
    );

    let automation = GitAutomationService::new();
    automation.set_overrides(GitAutomationOverrides {
        allow_local_remotes_for_tests: true,
        github_client_override: None,
        secrets_override: Some(GitAuthSecrets::default().with_token(TEST_SECRET_TOKEN)),
    });
    let app = app::app::configure_with_root(work.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:dGVzdC1zdG9rZS1naXQtYXV0b21hdGlvbi1rZXktMzI="),
            ("APP_URL", "http://localhost:8000"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("QUEUE_CONNECTION", "sync"),
            ("CACHE_STORE", "database"),
            ("BROADCAST_CONNECTION", "discard"),
            ("STOKE_GIT_PR_DRAFT", "true"),
        ])
        .with_services(move |services| {
            services.instance(automation);
        })
        .refresh_database()
        .create();

    let admin = app.scope(create_super_admin).await?;

    // 1. Submit a full payload with untouched resolved values + 1 changed flag (`commitCiSkip`).
    let save_resp = app
        .put("/cp/settings/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({
            "enabled": true,
            "branch": "main",
            "remote": "origin",
            "autoCommit": false,
            "autoPush": false,
            "prDraft": true,
            "commitCiSkip": true,
            "authMethod": "pat",
            "githubAppId": "123456",
        }))
        .await;
    save_resp.assert_ok();

    let yaml = fs::read_to_string(work.path().join("config/stoke.yaml")).expect("read yaml");
    assert!(
        yaml.contains("${STOKE_TEST_GIT_BRANCH:-main}"),
        "git.branch placeholder was clobbered:\n{yaml}"
    );
    assert!(
        yaml.contains("${STOKE_TEST_APP_ID:-123456}"),
        "git.auth.github_app_id placeholder was clobbered:\n{yaml}"
    );
    assert!(
        yaml.contains("pr_draft: false"),
        "STOKE_GIT_PR_DRAFT env override was baked into config/stoke.yaml:\n{yaml}"
    );
    assert!(
        yaml.contains("commit_ci_skip: true"),
        "changed field must still be persisted:\n{yaml}"
    );

    // 2. Explicitly attempting to flip `prDraft` to `false` while `STOKE_GIT_PR_DRAFT=true`
    //    reports `STOKE_GIT_PR_DRAFT` in `envOverrides`.
    let override_resp = app
        .put("/cp/settings/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({ "prDraft": false }))
        .await;
    override_resp.assert_ok();
    let override_json: Value = override_resp.json();
    let env_list: Vec<&str> = override_json["envOverrides"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        env_list.contains(&"STOKE_GIT_PR_DRAFT"),
        "expected STOKE_GIT_PR_DRAFT in envOverrides, got: {env_list:?}"
    );

    // 3. Negative `dispatchDelaySeconds` maps to a clean `dispatchDelaySeconds` field error (not `payload`).
    let bad_delay = app
        .put("/cp/settings/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({ "dispatchDelaySeconds": -1 }))
        .await;
    assert_eq!(bad_delay.status(), 422);
    let bad_json: Value = bad_delay.json();
    assert!(
        bad_json["errors"]["dispatchDelaySeconds"]
            .as_str()
            .is_some_and(|s| s.contains("0 and 3600")),
        "expected field error on dispatchDelaySeconds, got: {bad_json}"
    );

    Ok(())
}

#[laravel::test]
async fn cp_git_retry_never_downgrades_pull_request_to_direct_push_and_keeps_conflict_visible()
-> laravel::Result<()> {
    let (_bare, work) = build_git_workspace(false);
    let app = build_cp_git_app(work.path(), "sync", Some(TEST_SECRET_TOKEN));

    let (admin, pusher_only) = app
        .scope(async || {
            let admin = create_super_admin().await?;
            let pusher = create_user_with_permissions(
                "Git Pusher Only",
                "pusher-only@fieldnotes.dev",
                "git-pusher-only",
                &["git.view", "git.push"],
            )
            .await?;
            Ok::<_, laravel::Error>((admin, pusher))
        })
        .await?;

    let failed_pr_run_id = ulid::Ulid::generate().to_string();
    let conflict_run_id = ulid::Ulid::generate().to_string();
    app.scope(async || {
        let now = laravel::now().timestamp();
        create!(GitSyncRun {
            run_id: conflict_run_id.clone(),
            job_id: None,
            trigger: "manual".to_owned(),
            mode: "push_only".to_owned(),
            status: "conflict".to_owned(),
            remote: "origin".to_owned(),
            branch: "main".to_owned(),
            target_branch: None,
            commit_hash: None,
            commits_pushed: 0,
            pr_url: None,
            pr_number: None,
            conflicted_files: Some(r#"["content/collections/articles/hello.md"]"#.to_owned()),
            triggered_by_user_id: Some(admin.id),
            attempts: 1,
            duration_ms: Some(15),
            error_code: Some("rebase_conflict".to_owned()),
            error_message: Some("Merge conflict on hello.md".to_owned()),
            dispatched_at: now,
            completed_at: Some(now),
        })
        .await?;

        // Seed 12 newer `commit_only` runs after the conflict — `activeConflict` must remain visible.
        for _ in 0..12 {
            create!(GitSyncRun {
                run_id: ulid::Ulid::generate().to_string(),
                job_id: None,
                trigger: "auto_debounced".to_owned(),
                mode: "commit_only".to_owned(),
                status: "committed".to_owned(),
                remote: "origin".to_owned(),
                branch: "main".to_owned(),
                target_branch: None,
                commit_hash: None,
                commits_pushed: 0,
                pr_url: None,
                pr_number: None,
                conflicted_files: None,
                triggered_by_user_id: Some(admin.id),
                attempts: 1,
                duration_ms: Some(5),
                error_code: None,
                error_message: None,
                dispatched_at: now,
                completed_at: Some(now),
            })
            .await?;
        }

        // Seed a failed `pull_request` run while `config.git.push_mode == direct`.
        create!(GitSyncRun {
            run_id: failed_pr_run_id.clone(),
            job_id: None,
            trigger: "manual".to_owned(),
            mode: "pull_request".to_owned(),
            status: "failed".to_owned(),
            remote: "origin".to_owned(),
            branch: "stoke/conflict-01".to_owned(),
            target_branch: Some("main".to_owned()),
            commit_hash: None,
            commits_pushed: 0,
            pr_url: None,
            pr_number: None,
            conflicted_files: None,
            triggered_by_user_id: Some(admin.id),
            attempts: 1,
            duration_ms: Some(10),
            error_code: Some("network_error".to_owned()),
            error_message: Some("transient".to_owned()),
            dispatched_at: now,
            completed_at: Some(now),
        })
        .await?;
        Ok::<_, laravel::Error>(())
    })
    .await?;

    // 1. Retrying a failed `pull_request` run as a `git.push`-only user in `Direct` mode MUST fail
    //    closed with 403 instead of downgrading to a direct push to `main`.
    let retry_resp = app
        .post(format!("/cp/git/sync/{failed_pr_run_id}/retry"))
        .acting_as(&pusher_only)
        .header("Accept", "application/json")
        .await;
    assert_eq!(retry_resp.status(), 403);

    // 2. Delete the failed PR run so the older conflict is the latest push-capable run (behind 12
    //    `commit_only` runs), and confirm `GET /cp/git` still surfaces `activeConflict`.
    app.scope(async || {
        GitSyncRun::query()
            .filter(GitSyncRun::run_id.eq(&failed_pr_run_id))
            .delete()
            .await?;
        Ok::<_, laravel::Error>(())
    })
    .await?;

    let index_resp = app
        .get("/cp/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .await;
    index_resp.assert_ok();
    let index_json: Value = index_resp.json();
    assert_eq!(
        index_json["activeConflict"]["runId"],
        json!(conflict_run_id),
        "unresolved conflict must stay visible even after 12 commit_only runs"
    );

    Ok(())
}

// =============================================================================
// Wave 5 (T12.10) — CP GitHub API Transport Settings & Stateless `/cp/git` Mode
// =============================================================================

async fn spawn_mock_cp_github_server() -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let header_end;
                loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
                let mut cl = 0usize;
                for line in head.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        cl = v.trim().parse().unwrap_or(0);
                    }
                }
                while raw.len() < header_end + cl {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                }
                let first = head.lines().next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");

                let (status, body) = match (method, path) {
                    ("GET", "/repos/acme/fieldnotes") => (
                        "200 OK",
                        r#"{"full_name":"acme/fieldnotes","html_url":"https://github.com/acme/fieldnotes","default_branch":"main","private":true,"permissions":{"push":true,"pull":true,"admin":false}}"#,
                    ),
                    ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                        "200 OK",
                        r#"{"ref":"refs/heads/main","object":{"sha":"tip_sha_1"}}"#,
                    ),
                    ("GET", p) if p.starts_with("/repos/acme/fieldnotes/commits?") => (
                        "200 OK",
                        r#"[{"sha":"tip_sha_1","commit":{"message":"content(articles): publish launch","author":{"name":"Elena Vance","email":"elena@fieldnotes.dev","date":"2026-12-28T10:00:00Z"}}}]"#,
                    ),
                    ("GET", "/repos/acme/fieldnotes/git/commits/tip_sha_1") => (
                        "200 OK",
                        r#"{"sha":"tip_sha_1","tree":{"sha":"tree_sha_1"},"parents":[],"message":"init"}"#,
                    ),
                    ("GET", "/repos/acme/fieldnotes/git/trees/tree_sha_1?recursive=1") => (
                        "200 OK",
                        r#"{"sha":"tree_sha_1","truncated":false,"tree":[]}"#,
                    ),
                    ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                        ("201 Created", r#"{"sha":"blob_sha_2"}"#)
                    }
                    ("POST", "/repos/acme/fieldnotes/git/trees") => {
                        ("201 Created", r#"{"sha":"tree_sha_2"}"#)
                    }
                    ("POST", "/repos/acme/fieldnotes/git/commits") => {
                        ("201 Created", r#"{"sha":"commit_sha_2"}"#)
                    }
                    ("PATCH", "/repos/acme/fieldnotes/git/refs/heads/main") => (
                        "200 OK",
                        r#"{"ref":"refs/heads/main","object":{"sha":"commit_sha_2"}}"#,
                    ),
                    _ => ("404 Not Found", r#"{"message":"not found"}"#),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://127.0.0.1:{}", addr.port()), server)
}

#[laravel::test]
async fn cp_git_settings_and_index_support_github_api_transport_without_dot_git()
-> laravel::Result<()> {
    let (mock_url, server) = spawn_mock_cp_github_server().await;

    // Workspace with NO `.git` directory at all!
    let ws = TempDir::new().expect("gitless cp workspace");
    assert!(!ws.path().join(".git").exists());
    write_file(
        ws.path(),
        "config/stoke.yaml",
        r#"
brand:
  name: Fieldnotes Cloud
  cp_prefix: /cp
sites:
  - handle: default
    name: Fieldnotes Cloud
    locale: en
    url_prefix: /
    url: "http://localhost:8000"
    default: true
git:
  enabled: true
  transport: auto
  branch: main
  auto_commit: true
  auto_push: false
  auth:
    method: pat
"#,
    );
    write_file(
        ws.path(),
        "blueprints/collections/articles/article.yaml",
        "handle: article\nnamespace: collections/articles\ntitle: Article\nsections:\n  main:\n    display: Content\n    placement: main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n",
    );
    write_file(
        ws.path(),
        "content/collections/articles/collection.yaml",
        "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show.html\ndefault_blueprint: collections/articles/article\n",
    );

    let automation = GitAutomationService::new();
    automation.set_overrides(GitAutomationOverrides {
        allow_local_remotes_for_tests: false,
        github_client_override: Some(
            stoke_git::GitHubClient::for_loopback_test(&mock_url).expect("loopback client"),
        ),
        secrets_override: Some(GitAuthSecrets::default().with_token(TEST_SECRET_TOKEN)),
    });

    let app = app::app::configure_with_root(ws.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1naXQtYXV0b21hdGlvbi1rZXktMzI=",
            ),
            ("APP_URL", "http://localhost:8000"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("QUEUE_CONNECTION", "sync"),
            ("CACHE_STORE", "database"),
        ])
        .with_services(move |services| {
            services.instance(automation);
        })
        .refresh_database()
        .create();

    let admin = app.scope(async || create_super_admin().await).await?;

    // 1. Fail-closed validation: `github_api` without `repository` or with `ssh_deploy_key` returns 422.
    let bad_ssh = app
        .put("/cp/settings/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({
            "transport": "github_api",
            "repository": "acme/fieldnotes",
            "authMethod": "ssh_deploy_key",
        }))
        .await;
    assert_eq!(bad_ssh.status(), 422);

    let bad_repo = app
        .put("/cp/settings/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({
            "transport": "github_api",
            "repository": "https://evil.test/foo/bar",
        }))
        .await;
    assert_eq!(bad_repo.status(), 422);

    // 2. Save valid `transport: github_api` + `repository: acme/fieldnotes`.
    let save_resp = app
        .put("/cp/settings/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({
            "transport": "github_api",
            "repository": "acme/fieldnotes",
        }))
        .await;
    save_resp.assert_ok();
    let save_json: Value = save_resp.json();
    assert_eq!(save_json["gitSettings"]["transport"], "github_api");
    assert_eq!(save_json["gitSettings"]["resolvedTransport"], "github_api");
    assert_eq!(save_json["gitSettings"]["repository"], "acme/fieldnotes");
    assert_eq!(save_json["gitSettings"]["authReady"], true);

    // 3. `POST /cp/git/test-connection` succeeds via GitHub API with zero `.git` directory.
    let test_resp = app
        .post("/cp/git/test-connection")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .await;
    test_resp.assert_ok();
    let test_json: Value = test_resp.json();
    assert_eq!(test_json["ok"], true);
    assert_eq!(test_json["result"]["remote"], "acme/fieldnotes");

    // 4. Queue a durable flat-file edit -> `GET /cp/git` exposes it in `changes` + remote `commits`.
    app.scope(async || {
        let state = laravel::resolve::<app::state::AppState>().await?;
        write_file(
            ws.path(),
            "content/collections/articles/cloud-post.md",
            "---\nid: 01JCPAPI000000000000000001\nblueprint: article\ntitle: Cloud Post\nslug: cloud-post\nstatus: published\n---\nCloud body.\n",
        );
        state
            .auto_commit_if_enabled(
                &["content/collections/articles/cloud-post.md".to_owned()],
                "articles",
                "create",
                "cloud-post",
                &stoke_git::GitAuthor::new("Samira Malik", "samira@fieldnotes.dev"),
            )
            .await;
        Ok::<_, laravel::Error>(())
    })
    .await?;

    let index_resp = app
        .get("/cp/git")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .await;
    index_resp.assert_ok();
    let index_json: Value = index_resp.json();
    assert_eq!(index_json["summary"]["isRepo"], false);
    assert_eq!(index_json["summary"]["resolvedTransport"], "github_api");
    assert_eq!(index_json["summary"]["repository"], "acme/fieldnotes");
    assert!(
        index_json["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["path"] == "content/collections/articles/cloud-post.md")
    );
    assert_eq!(
        index_json["commits"][0]["summary"],
        "content(articles): publish launch"
    );

    // 5. `git.push` WITHOUT `git.commit` MUST be rejected with 403 on `/cp/git/push`,
    //    `/cp/git/conflict/push-branch`, AND `/cp/git/sync/{run_id}/retry` in `github_api` mode!
    let push_only_user = app
        .scope(|| {
            create_user_with_permissions(
                "Push Only",
                "pushonly@fieldnotes.dev",
                "git_push_only",
                &["git.view", "git.push"],
            )
        })
        .await?;
    let failed_run_id = "01JFAILEDAPIRUN00000000001";
    app.scope(async || {
        let now_ts = laravel::time::Timestamp::now();
        let _ = create!(app::models::GitSyncRun {
            run_id: failed_run_id.to_owned(),
            job_id: None,
            trigger: "manual".to_owned(),
            mode: "push_only".to_owned(),
            status: "failed".to_owned(),
            remote: "acme/fieldnotes".to_owned(),
            branch: "main".to_owned(),
            target_branch: None,
            commit_hash: None,
            commits_pushed: 0,
            pr_url: None,
            pr_number: None,
            conflicted_files: None,
            triggered_by_user_id: None,
            attempts: 1,
            duration_ms: Some(10),
            error_code: Some("network".to_owned()),
            error_message: Some("transient".to_owned()),
            dispatched_at: now_ts,
            completed_at: Some(now_ts),
        })
        .await?;
        Ok::<_, laravel::Error>(())
    })
    .await?;

    for (path, body) in [
        ("/cp/git/push", json!({ "mode": "push_only" })),
        ("/cp/git/conflict/push-branch", json!({})),
        (
            &format!("/cp/git/sync/{failed_run_id}/retry"),
            json!({}),
        ),
    ] {
        let denied = app
            .post(path)
            .acting_as(&push_only_user)
            .header("Accept", "application/json")
            .json(body)
            .await;
        assert_eq!(
            denied.status(),
            403,
            "git.push without git.commit must receive 403 on {path} in github_api mode"
        );
    }

    // 6. `POST /cp/git/push` syncs pending SQL mutations to GitHub API without `NotARepository`!
    let push_resp = app
        .post("/cp/git/push")
        .acting_as(&admin)
        .header("Accept", "application/json")
        .json(json!({ "mode": "push_only" }))
        .await;
    push_resp.assert_ok();
    let push_json: Value = push_resp.json();
    assert_eq!(push_json["ok"], true);
    assert_eq!(push_json["status"], "pushed");

    server.abort();
    Ok(())
}
