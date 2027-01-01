//! Phase 6 Wave 1 — Comprehensive Adversarial Security & Hardening Suite (`T6.1`).
//!
//! Covers 100% of threat vectors (`TM-01` – `TM-27`) specified in
//! `docs/research/R6.1_threat_model_and_agent_benchmark_rubric.md`:
//! - Path traversal, symlink escapes, null bytes, Windows/Unix separator confusion
//! - XSS across Markdown, Aesop JSON, MiniJinja variables, SVG uploads, and JSON-LD
//! - MiniJinja recursion & VM fuel DoS limits
//! - SSRF blocklist (IPv4/IPv6/mapped/metadata/schemes/credentials/redirect hops)
//! - Streamable HTTP `/mcp` DNS rebinding (`Origin`/`Host`), PAT expiry/revocation, session hijack,
//!   scope escalation, and `draft_only_policy` downgrade
//! - CSRF (`403` + `X-CSRF-Error: token-mismatch`) on cross-site `/cp/*` & `/broadcasting/auth` mutations
//! - Global baseline security headers & per-request rotating CSP nonce alignment
//! - YAML 1.2 alias/anchor billion-laughs bombs & deep nesting caps
//! - Image decompression/pixel-count bombs before decode, MIME spoofing, and `/img/custom/*` HMAC
//! - Reverb channel cross-user & cross-session eavesdropping, CP RBAC, cross-collection IDOR,
//!   optimistic-lock ETag conflicts, draft isolation, and Git staging blocklist/pathspec injection

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use app::http::middleware::mcp_auth::generate_pat;
use app::http::middleware::security_headers::{
    DEFAULT_PERMISSIONS_POLICY, DEFAULT_REFERRER_POLICY,
};
use app::models::{EditorialReview, McpToken, Role, User};
use app::services::webhooks::{
    WebhookDispatcher, WebhookDispatcherConfig, WebhookEndpoint,
    validate_webhook_url_and_resolve,
};
use app::state::AppState;
use chrono::{Duration as ChronoDuration, Utc};
use laravel::Application;
use laravel::db;
use laravel::http::client::Attachment;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use stoke_core::codec::parse_frontmatter;
use stoke_core::config::{MediaFit, StokeConfig};
use stoke_core::fs::SafePath;
use stoke_core::models::model_yaml_options;
use stoke_core::schema::Blueprint;
use stoke_git::{GitAuthor, GitService};
use stoke_media::{
    OutputFormat, TransformParams, parse_sidecar_yaml, signed_custom_url,
};
use stoke_templates::{
    TemplateEngine, TemplateError, entry_template_candidates,
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const ARTICLE_PUB_ID: &str = "01JSECARTPUB00000000000001";
const ARTICLE_DRAFT_ID: &str = "01JSECARTDRF00000000000002";
const ARTICLE_REVIEW_ID: &str = "01JSECARTREV00000000000003";
const ARTICLE_FUTURE_ID: &str = "01JSECARTFUT00000000000004";
const PAGE_HOME_ID: &str = "01JSECPAGHOM00000000000001";
const TEST_MEDIA_SIGNING_KEY: &str = "stoke-security-suite-hmac-signing-key-32bytes!!";
const TEST_SOCKET_ID: &str = "51902.44182";

// ============================================================================
// Shared Fixture Builders & Deterministic Helpers
// ============================================================================

fn write_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(full, content).expect("write fixture file");
}

fn build_solid_png(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_png_chunk(&mut png, b"IHDR", &ihdr);

    let row_len = 1 + (width as usize) * 3;
    let mut row = Vec::with_capacity(row_len);
    row.push(0);
    for _ in 0..width {
        row.extend_from_slice(&rgb);
    }
    let mut raw = Vec::with_capacity(row_len * (height as usize));
    for _ in 0..height {
        raw.extend_from_slice(&row);
    }

    let mut zlib = Vec::new();
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65_535);
        let is_final = offset + chunk_len == raw.len();
        zlib.push(u8::from(is_final));
        let len_u16 = chunk_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    let adler = adler32(&raw);
    zlib.extend_from_slice(&adler.to_be_bytes());

    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

/// Crafts a minimal valid-header PNG claiming arbitrary huge `width x height` without allocating
/// pixel data (simulating a decompression / pixel-count bomb).
fn build_png_header_bomb(width: u32, height: u32) -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &[0x78, 0x01, 0x01, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x01]);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in bytes {
        a = (a + u32::from(byte)) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

fn build_security_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp security workspace");
    let root = dir.path();

    write_file(
        root,
        "config/stoke.yaml",
        r##"
brand:
  name: Fieldnotes Studio
  accent_hex: "#0F766E"
  cp_prefix: /cp
sites:
  - handle: default
    name: Fieldnotes Journal
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
storage:
  default_disk: public
  asset_root: storage/app/public/assets
  image_cache_dir: storage/cache/images
  html_cache_dir: storage/cache/html
  disks:
    public:
      driver: local
      root: storage/app/public/assets
      url: /assets
      visibility: public
media:
  max_width: 8192
  max_height: 8192
  max_upload_bytes: 5242880
  allowed_mime_types:
    - image/png
    - image/jpeg
    - image/webp
    - image/svg+xml
    - application/pdf
  presets:
    thumb:
      width: 320
      height: 320
      fit: cover
      quality: 80
      format: webp
cache:
  enabled: true
  ttl_seconds: 300
mcp:
  draft_only_policy: false
  http_path: /mcp
  allowed_origins:
    - http://localhost:8000
    - http://127.0.0.1:8000
"##,
    );

    write_file(
        root,
        ".env",
        "APP_KEY=base64:TOP_SECRET_NEVER_LEAK_ENV_VALUE\nDB_PASSWORD=super_secret_password\n",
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
    display: Content
    placement: main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: summary
        display: Summary
        type: textarea
      - handle: notes_md
        display: Notes
        type: markdown
      - handle: rich_body
        display: Rich Body
        type: aesop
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
    display: Content
    placement: main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
"#,
    );

    write_file(
        root,
        "content/collections/articles/collection.yaml",
        r#"
title: Articles
dated: true
route: /articles/{slug}
template: articles/show.html
default_blueprint: collections/articles/article
"#,
    );

    write_file(
        root,
        "content/collections/pages/collection.yaml",
        r#"
title: Pages
route: /{slug}
template: pages/show.html
default_blueprint: collections/pages/page
"#,
    );

    write_file(
        root,
        "content/collections/pages/home.md",
        format!(
            "---\nid: {PAGE_HOME_ID}\nblueprint: collections/pages/page\nslug: home\nuri: /\nstatus: published\npublished_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-18T10:00:00Z\ntitle: Fieldnotes Home\n---\nWelcome home.\n"
        )
        .as_str(),
    );

    write_file(
        root,
        "content/collections/articles/welcome.md",
        format!(
            "---\nid: {ARTICLE_PUB_ID}\nblueprint: collections/articles/article\nslug: welcome\nstatus: published\npublished_at: 2026-12-10T10:00:00Z\nupdated_at: 2026-12-18T10:00:00Z\ntitle: Welcome Published Article\nsummary: Publicly visible summary.\n---\nPublished body content.\n"
        )
        .as_str(),
    );

    write_file(
        root,
        "content/collections/articles/secret-draft.md",
        format!(
            "---\nid: {ARTICLE_DRAFT_ID}\nblueprint: collections/articles/article\nslug: secret-draft\nstatus: draft\nupdated_at: 2026-12-18T10:00:00Z\ntitle: SECRET_DRAFT_CANARY_TITLE\nsummary: CONFIDENTIAL_DRAFT_SUMMARY\n---\nCONFIDENTIAL_DRAFT_BODY.\n"
        )
        .as_str(),
    );

    write_file(
        root,
        "content/collections/articles/pending-review.md",
        format!(
            "---\nid: {ARTICLE_REVIEW_ID}\nblueprint: collections/articles/article\nslug: pending-review\nstatus: in_review\nupdated_at: 2026-12-18T10:00:00Z\ntitle: SECRET_REVIEW_CANARY_TITLE\nsummary: CONFIDENTIAL_REVIEW_SUMMARY\n---\nCONFIDENTIAL_REVIEW_BODY.\n"
        )
        .as_str(),
    );

    let future_ts = (Utc::now() + ChronoDuration::days(7)).to_rfc3339();
    write_file(
        root,
        "content/collections/articles/future-release.md",
        format!(
            "---\nid: {ARTICLE_FUTURE_ID}\nblueprint: collections/articles/article\nslug: future-release\nstatus: published\npublished_at: {future_ts}\nupdated_at: 2026-12-18T10:00:00Z\ntitle: SECRET_FUTURE_CANARY_TITLE\nsummary: CONFIDENTIAL_FUTURE_SUMMARY\n---\nCONFIDENTIAL_FUTURE_BODY.\n"
        )
        .as_str(),
    );

    write_file(
        root,
        "templates/articles/show.html",
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  {{ seo_head() }}
</head>
<body>
  <main>
    <h1>{{ title }}</h1>
    <div class="summary">{{ summary }}</div>
    <div class="notes">{{ notes_md.html | safe }}</div>
    <div class="notes-filter">{{ summary | markdown }}</div>
    <div class="rich">{{ rich_body.html | safe }}</div>
    <article class="body">{{ entry.body_html }}</article>
  </main>
</body>
</html>
"#,
    );

    write_file(
        root,
        "templates/pages/show.html",
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  {{ seo_head() }}
</head>
<body>
  <main>
    <h1>{{ title }}</h1>
    <div>{{ content }}</div>
  </main>
</body>
</html>
"#,
    );

    // Seed a valid PNG asset + sidecar under storage/app/public/assets/images/hero.png
    let hero_path = root.join("storage/app/public/assets/images/hero.png");
    fs::create_dir_all(hero_path.parent().unwrap()).unwrap();
    let png = build_solid_png(64, 48, [15, 118, 110]);
    fs::write(&hero_path, &png).unwrap();
    write_file(
        root,
        "storage/app/public/assets/images/.meta/hero.png.yaml",
        format!(
            "alt: Fieldnotes studio hero\nmime_type: image/png\nbytes: {}\nwidth: 64\nheight: 48\nfocal_point: [0.5, 0.5]\n",
            png.len()
        )
        .as_str(),
    );

    dir
}

fn security_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("APP_URL", "http://localhost:8000"),
            ("STOKE_MEDIA_SIGNING_KEY", TEST_MEDIA_SIGNING_KEY),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-sec-app"),
            ("REVERB_APP_KEY", "stoke-sec-public-key"),
            ("REVERB_APP_SECRET", "stoke-sec-super-secret"),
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

async fn insert_pat(
    name: &str,
    scopes: Value,
    draft_only: bool,
    revoked: bool,
    expired: bool,
) -> (String, McpToken) {
    let generated = generate_pat().expect("generate pat");
    let revoked_at = revoked.then(|| laravel::now().timestamp());
    let expires_at = if expired {
        Some(laravel::now().minus(1.hours()).timestamp())
    } else {
        Some(laravel::now().plus(24.hours()).timestamp())
    };
    let token = create!(McpToken {
        name: name.to_owned(),
        token_hash: generated.token_hash,
        token_prefix: generated.token_prefix,
        scopes: scopes,
        draft_only: draft_only,
        rate_limit_rpm: 120,
        revoked_at: revoked_at,
        expires_at: expires_at,
    })
    .await
    .expect("insert mcp_tokens row");
    (generated.plaintext, token)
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
                return serde_json::from_str(candidate).expect("valid SSE JSON payload");
            }
        }
    }
    panic!("expected JSON-RPC payload in MCP HTTP response, got:\n{body}");
}

async fn mcp_initialize(app: &Application, pat: &str) -> String {
    let init_resp = app
        .post("/mcp")
        .json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "security-suite", "version": "1.0.0" }
            }
        }))
        .header("host", "localhost:8000")
        .header("origin", "http://localhost:8000")
        .header("authorization", format!("Bearer {pat}"))
        .header("accept", "application/json, text/event-stream")
        .await;
    init_resp.assert_ok();
    let session_id = init_resp
        .header("mcp-session-id")
        .expect("initialize must return Mcp-Session-Id")
        .to_owned();

    let notif = app
        .post("/mcp")
        .json(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .header("host", "localhost:8000")
        .header("origin", "http://localhost:8000")
        .header("authorization", format!("Bearer {pat}"))
        .header("accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id)
        .await;
    assert!(
        notif.status() == 200 || notif.status() == 202,
        "expected 200/202 for notifications/initialized, got {}",
        notif.status()
    );
    session_id
}

async fn mcp_rpc(
    app: &Application,
    pat: &str,
    session_id: &str,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    let resp = app
        .post("/mcp")
        .json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .header("host", "localhost:8000")
        .header("origin", "http://localhost:8000")
        .header("authorization", format!("Bearer {pat}"))
        .header("accept", "application/json, text/event-stream")
        .header("mcp-session-id", session_id)
        .await;
    resp.assert_ok();
    parse_mcp_http_payload(&resp.text())
}

fn extract_csp_nonce(csp: &str) -> String {
    let marker = "'nonce-";
    let start = csp
        .find(marker)
        .unwrap_or_else(|| panic!("expected CSP to contain {marker}, got: {csp}"))
        + marker.len();
    let rest = &csp[start..];
    let end = rest
        .find('\'')
        .unwrap_or_else(|| panic!("unterminated nonce in CSP: {csp}"));
    rest[..end].to_owned()
}

// ============================================================================
// 1. Path Traversal, Symlink Escapes, Null Bytes & Separator Confusion
// ============================================================================

/// `TM-01`, `TM-02`: `SafePath` blocks relative traversal, separator confusion, null bytes,
/// Windows drive/ADS syntax, existing & dangling symlinks escaping root, and symlink loops.
#[test]
fn tm01_safe_path_blocks_traversal_separators_nulls_and_symlinks() {
    let root_dir = TempDir::new().unwrap();
    let outside_dir = TempDir::new().unwrap();
    let secret = outside_dir.path().join("secret.txt");
    fs::write(&secret, "TOP_SECRET").unwrap();

    for bad in [
        "",
        ".",
        "..",
        "../../.env",
        "content/../../.env",
        "/etc/passwd",
        "foo\0bar.md",
        r"content\collections\evil.md",
        r"C:\Windows\win.ini",
        "C:relative.md",
        "content/file.md:ntfs_stream",
    ] {
        assert!(
            SafePath::resolve(root_dir.path(), bad).is_err(),
            "SafePath MUST reject `{bad}`"
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        // Existing file symlink pointing outside workspace
        symlink(&secret, root_dir.path().join("escape_file.md")).unwrap();
        assert!(SafePath::resolve(root_dir.path(), "escape_file.md").is_err());

        // Directory symlink pointing outside workspace
        symlink(outside_dir.path(), root_dir.path().join("escape_dir")).unwrap();
        assert!(SafePath::resolve(root_dir.path(), "escape_dir/secret.txt").is_err());
        assert!(SafePath::resolve(root_dir.path(), "escape_dir/new_file.md").is_err());

        // Dangling symlink pointing outside workspace
        let missing_outside = outside_dir.path().join("does_not_exist_yet.md");
        symlink(&missing_outside, root_dir.path().join("dangling_escape.md")).unwrap();
        assert!(SafePath::resolve(root_dir.path(), "dangling_escape.md").is_err());

        // Circular symlink loop
        let loop_a = root_dir.path().join("loop_a");
        let loop_b = root_dir.path().join("loop_b");
        symlink(&loop_b, &loop_a).unwrap();
        symlink(&loop_a, &loop_b).unwrap();
        assert!(SafePath::resolve(root_dir.path(), "loop_a/target.md").is_err());
    }

    // Valid safe path inside workspace resolves cleanly
    let ok = SafePath::resolve(root_dir.path(), "content/collections/articles/safe.md").unwrap();
    assert!(ok.as_path().starts_with(fs::canonicalize(root_dir.path()).unwrap()));
}

/// `TM-03`: MCP tools (`scaffold_template`, `create_blueprint`, `upsert_entry`) and `stoke://`
/// resources reject path traversal, dotfiles, backslashes, and unsafe extensions.
#[laravel::test]
async fn tm03_mcp_tools_block_path_traversal_and_unsafe_template_paths() -> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        let (pat, _) = insert_pat(
            "full-agent",
            json!(["mcp:read", "mcp:schema", "mcp:write", "mcp:publish"]),
            false,
            false,
            false,
        )
        .await;
        let sid = mcp_initialize(&app, &pat).await;

        // 1. scaffold_template traversal, dotfile, backslash, disallowed extension
        for (idx, bad_path) in [
            "../../.env",
            "../config/stoke.yaml",
            ".env",
            ".hidden/evil.html",
            r"articles\evil.html",
            "shell.php",
            "bad\0name.html",
        ]
        .iter()
        .enumerate()
        {
            let res = mcp_rpc(
                &app,
                &pat,
                &sid,
                10 + idx as u64,
                "tools/call",
                json!({
                    "name": "scaffold_template",
                    "arguments": {
                        "template_path": bad_path,
                        "content": "<h1>pwn</h1>",
                        "overwrite": true
                    }
                }),
            )
            .await;
            let is_err = res.get("error").is_some() || res["result"]["isError"] == json!(true);
            assert!(
                is_err,
                "scaffold_template MUST reject unsafe path `{bad_path}`, got: {res}"
            );
        }

        // 2. create_blueprint traversal handles/namespaces
        let bad_bp = mcp_rpc(
            &app,
            &pat,
            &sid,
            30,
            "tools/call",
            json!({
                "name": "create_blueprint",
                "arguments": {
                    "handle": "../../evil",
                    "namespace": "collections/articles",
                    "title": "Evil",
                    "sections": { "main": { "display": "Main", "fields": [] } }
                }
            }),
        )
        .await;
        assert!(
            bad_bp.get("error").is_some() || bad_bp["result"]["isError"] == json!(true),
            "create_blueprint MUST reject traversal handle: {bad_bp}"
        );

        // 3. upsert_entry traversal slug & collection
        let bad_entry = mcp_rpc(
            &app,
            &pat,
            &sid,
            31,
            "tools/call",
            json!({
                "name": "upsert_entry",
                "arguments": {
                    "collection": "articles",
                    "slug": "../../.env",
                    "status": "draft",
                    "data": { "title": "Escape" }
                }
            }),
        )
        .await;
        assert!(
            bad_entry.get("error").is_some() || bad_entry["result"]["isError"] == json!(true),
            "upsert_entry MUST reject traversal slug: {bad_entry}"
        );

        // 4. stoke:// resource traversal URI
        let bad_res = mcp_rpc(
            &app,
            &pat,
            &sid,
            32,
            "resources/read",
            json!({ "uri": "stoke://schemas/../../.env" }),
        )
        .await;
        assert!(
            bad_res.get("error").is_some(),
            "resources/read MUST reject traversal URI: {bad_res}"
        );

        // Verify .env was never modified
        let env_contents = fs::read_to_string(dir.path().join(".env")).unwrap();
        assert!(env_contents.contains("TOP_SECRET_NEVER_LEAK_ENV_VALUE"));
        Ok(())
    })
    .await
}

/// `TM-04`: Control Panel asset endpoints reject traversal, percent-encoded traversal, null bytes,
/// `.meta` sidecar access, and path-escaping uploads/folders.
#[laravel::test]
async fn tm04_cp_assets_block_traversal_encoded_paths_nulls_and_meta_access() -> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        // 1. Folder creation traversal / dotfile / .meta / backslash
        for (parent, name) in [
            ("", ".."),
            ("../outside", "ok"),
            ("images/.meta", "ok"),
            ("", ".hidden"),
            (r"images\evil", "ok"),
        ] {
            let resp = app
                .post("/cp/assets/folders")
                .acting_as(&admin)
                .header("accept", "application/json")
                .json(json!({ "parent": parent, "name": name }))
                .await;
            assert!(
                matches!(resp.status().as_u16(), 400 | 422),
                "expected 400/422 for folder ({parent:?}, {name:?}), got {}",
                resp.status()
            );
        }

        // 2. Upload with traversal folder or replacePath targeting .env / .meta
        let png = build_solid_png(32, 32, [10, 20, 30]);
        let bad_folder_upload = app
            .post("/cp/assets/upload")
            .acting_as(&admin)
            .header("accept", "application/json")
            .attach("file", Attachment::from_data(png.clone(), "ok.png").mime("image/png"))
            .form([("folder", "../../outside")])
            .await;
        assert_eq!(bad_folder_upload.status(), 400);

        for bad_replace in ["../../.env", "images/.meta/hero.png.yaml", r"images\evil.png"] {
            let resp = app
                .post("/cp/assets/upload")
                .acting_as(&admin)
                .header("accept", "application/json")
                .attach("file", Attachment::from_data(png.clone(), "ok.png").mime("image/png"))
                .form([("replacePath", bad_replace)])
                .await;
            assert_eq!(
                resp.status(),
                400,
                "replacePath `{bad_replace}` must be rejected with 400"
            );
        }

        // 3. Raw asset download `/cp/assets/file/{*path}` traversal, encoded traversal, NUL, .meta
        for bad_url in [
            "/cp/assets/file/..%2f..%2f..%2f..%2f.env",
            "/cp/assets/file/%2e%2e/%2e%2e/%2e%2e/%2e%2e/.env",
            "/cp/assets/file/images/hero.png%00.txt",
            "/cp/assets/file/images/.meta/hero.png.yaml",
        ] {
            let resp = app.get(bad_url).acting_as(&admin).await;
            assert!(
                matches!(resp.status().as_u16(), 400 | 404),
                "expected 400/404 for `{bad_url}`, got {}",
                resp.status()
            );
            assert!(
                !resp.text().contains("TOP_SECRET_NEVER_LEAK_ENV_VALUE"),
                "response leaked .env secret on `{bad_url}`"
            );
        }

        Ok(())
    })
    .await
}

/// `TM-05`: Stateless `/img/{preset}/{*path}` rejects traversal, percent-encoded traversal,
/// null bytes, `.meta` sidecars, and symlinks escaping the asset root.
#[laravel::test]
async fn tm05_media_transform_blocks_traversal_encoded_paths_and_symlinks() -> laravel::Result<()> {
    let dir = build_security_workspace();
    let outside = TempDir::new().unwrap();
    let outside_png = outside.path().join("external.png");
    fs::write(&outside_png, build_solid_png(32, 32, [255, 0, 0])).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(
            &outside_png,
            dir.path().join("storage/app/public/assets/images/symlink-leak.png"),
        )
        .unwrap();
    }

    let app = security_app(dir.path());

    for bad_url in [
        "/img/thumb/..%2f..%2f..%2f..%2f.env",
        "/img/thumb/%2e%2e/%2e%2e/%2e%2e/%2e%2e/.env",
        "/img/thumb/images/hero.png%00.png",
        "/img/thumb/images%5chero.png",
        "/img/thumb/images/.meta/hero.png.yaml",
        "/img/..%2f/images/hero.png",
    ] {
        let resp = app.get(bad_url).await;
        assert!(
            matches!(resp.status().as_u16(), 400 | 403 | 404),
            "expected 400/403/404 for `{bad_url}`, got {}",
            resp.status()
        );
        assert!(!resp.text().contains("TOP_SECRET_NEVER_LEAK_ENV_VALUE"));
    }

    #[cfg(unix)]
    {
        let sym_resp = app.get("/img/thumb/images/symlink-leak.png").await;
        assert!(
            matches!(sym_resp.status().as_u16(), 400 | 404),
            "symlink outside asset root MUST be blocked, got {}",
            sym_resp.status()
        );
    }

    Ok(())
}

/// `TM-06`, `TM-07`: Entry template overrides reject traversal & dotfiles (`GAP-4` fix), and
/// `/cp/blueprints/{*key}` blocks path traversal & invalid segments.
#[laravel::test]
async fn tm06_template_override_and_cp_blueprints_block_traversal_and_dotfiles()
-> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    // 1. Entry template candidate resolution must drop traversal, backslash, colon, and dotfile paths.
    let state = app.scope(async || laravel::resolve::<AppState>().await).await?;
    let graph = state.content_store.load();
    let mut poisoned_entry = (*graph.entries_by_id.get(ARTICLE_PUB_ID).unwrap().clone()).clone();
    let collection = graph.collections.get("articles").unwrap();

    for bad_tpl in [
        "../../config/stoke.yaml",
        "../.env",
        ".env",
        ".hidden/show.html",
        r"articles\evil.html",
        "/etc/passwd",
        "C:evil.html",
    ] {
        poisoned_entry.data.insert(
            "template".to_owned(),
            stoke_core::schema::FieldValue::String(bad_tpl.to_owned()),
        );
        let candidates = entry_template_candidates(&poisoned_entry, Some(collection.as_ref()));
        assert!(
            !candidates.iter().any(|c| c == bad_tpl || c.contains("..") || c.starts_with('.')),
            "unsafe template override `{bad_tpl}` leaked into candidates: {candidates:?}"
        );
    }

    // 2. TemplateEngine::render_template directly blocks traversal and dotfile names.
    let engine = TemplateEngine::new(dir.path().join("templates")).expect("template engine");
    for bad_name in ["../config/stoke.yaml", ".env", "sub/.secret.html"] {
        assert!(
            engine.render_template(bad_name, json!({})).is_err(),
            "TemplateEngine must reject `{bad_name}`"
        );
    }

    // 3. Control Panel `/cp/blueprints/{*key}` blocks traversal keys.
    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        for bad_key in [
            "/cp/blueprints/..%2f..%2fconfig/stoke",
            "/cp/blueprints/%2e%2e/%2e%2e/config/stoke",
            "/cp/blueprints/collections/articles/..%2f..%2fevil",
        ] {
            let get_resp = app
                .get(bad_key)
                .acting_as(&admin)
                .header("accept", "application/json")
                .await;
            assert!(
                matches!(get_resp.status().as_u16(), 400 | 404 | 422),
                "GET `{bad_key}` must fail closed, got {}",
                get_resp.status()
            );

            let put_resp = app
                .put(bad_key)
                .acting_as(&admin)
                .header("accept", "application/json")
                .json(json!({
                    "title": "Pwned",
                    "sections": [{ "key": "main", "display": "Main", "placement": "main", "fields": [] }]
                }))
                .await;
            assert!(
                matches!(put_resp.status().as_u16(), 400 | 404 | 422),
                "PUT `{bad_key}` must fail closed, got {}",
                put_resp.status()
            );
        }
        Ok(())
    })
    .await
}

// ============================================================================
// 2. Template & Content Injection (XSS, JSON-LD, SVG, MiniJinja Fuel/Recursion)
// ============================================================================

/// `TM-08`, `TM-09`, `TM-10`: Stored XSS inside Markdown, Aesop ProseMirror JSON, and MiniJinja
/// entry fields is sanitized/escaped across public HTML and `seo_head()`.
#[laravel::test]
async fn tm08_xss_sanitized_in_markdown_aesop_and_minijinja_variables() -> laravel::Result<()> {
    let dir = build_security_workspace();

    write_file(
        dir.path(),
        "content/collections/articles/xss-probe.md",
        r#"---
id: 01JSECXSS00000000000000001
blueprint: collections/articles/article
slug: xss-probe
status: published
published_at: 2026-12-10T10:00:00Z
updated_at: 2026-12-18T10:00:00Z
title: 'Probe " onmouseover="alert(1)<script>alert(2)</script>'
summary: '<img src=x onerror=alert(3)> safe summary'
notes_md: |
  [click me](javascript:alert(4))
  <script>alert(5)</script>
  <iframe src="data:text/html,<script>alert(6)</script>"></iframe>
rich_body:
  - kind: prose
    node:
      type: paragraph
      content:
        - type: text
          text: '<script>alert(7)</script> Visit '
        - type: text
          text: 'malicious link'
          marks:
            - type: link
              attrs:
                href: 'javascript:alert(8)'
---
<script>alert(9)</script>
<img src="x" onerror="alert(10)">
[bad](javascript:alert(11))
Safe paragraph.
"#,
    );

    let app = security_app(dir.path());
    let resp = app.get("/articles/xss-probe").await;
    resp.assert_ok();
    let html = resp.text();

    // Strip the single safe JSON-LD script tag before checking for any raw executable XSS payloads.
    let without_json_ld = strip_json_ld_script(&html);

    assert!(
        !without_json_ld.contains("<script"),
        "raw <script> tag survived sanitization:\n{without_json_ld}"
    );
    assert!(
        !without_json_ld.contains("<img src=\"x\" onerror")
            && !without_json_ld.contains("<img src=x onerror"),
        "raw <img> with onerror= attribute survived sanitization:\n{without_json_ld}"
    );
    assert!(
        !without_json_ld.contains("\" onmouseover=\""),
        "unescaped onmouseover= attribute breakout in title/meta:\n{without_json_ld}"
    );
    assert!(
        !without_json_ld.contains("href=\"javascript:")
            && !without_json_ld.contains("href='javascript:"),
        "javascript: link href survived sanitization:\n{without_json_ld}"
    );
    assert!(
        !without_json_ld.contains("<iframe"),
        "raw <iframe> survived ammonia allowlist:\n{without_json_ld}"
    );

    // Verify all 4 content channels actually rendered & escaped/sanitized cleanly.
    assert!(html.contains("&lt;script&gt;alert(2)&lt;/script&gt;"));
    assert!(html.contains("&lt;img src=x onerror=alert(3)&gt; safe summary"));
    assert!(html.contains("click me"), "augmented markdown field must render");
    assert!(
        html.contains("&lt;script&gt;alert(7)&lt;/script&gt;") && html.contains("malicious link"),
        "Aesop ProseMirror JSON must render with XSS escaped and javascript: href stripped:\n{html}"
    );
    assert!(
        html.contains("<p>Safe paragraph.</p>") || html.contains("Safe paragraph."),
        "entry.body_html must render sanitized markdown body"
    );

    Ok(())
}

fn strip_json_ld_script(html: &str) -> String {
    let start_tag = r#"<script type="application/ld+json">"#;
    let Some(start) = html.find(start_tag) else {
        return html.to_owned();
    };
    let rest = &html[start + start_tag.len()..];
    let Some(end_offset) = rest.find("</script>") else {
        return html.to_owned();
    };
    format!(
        "{}{}",
        &html[..start],
        &rest[end_offset + "</script>".len()..]
    )
}

/// `TM-11`: JSON-LD `<script type="application/ld+json">` escapes `</script>`, `<!--`, `-->`,
/// `&`, and U+2028/U+2029 line separators so attacker-controlled titles cannot break out.
#[laravel::test]
async fn tm11_json_ld_prevents_script_and_html_comment_breakout() -> laravel::Result<()> {
    let dir = build_security_workspace();
    write_file(
        dir.path(),
        "content/collections/articles/jsonld-breakout.md",
        "---\nid: 01JSECJSONLD00000000000001\nblueprint: collections/articles/article\nslug: jsonld-breakout\nstatus: published\npublished_at: 2026-12-10T10:00:00Z\nupdated_at: 2026-12-18T10:00:00Z\ntitle: \"Breakout </script><script>alert(1)</script> <!-- comment --> \u{2028}\u{2029}\"\nsummary: \"Summary </script> & <tag>\"\n---\nClean body.\n",
    );

    let app = security_app(dir.path());
    let resp = app.get("/articles/jsonld-breakout").await;
    resp.assert_ok();
    let html = resp.text();

    let start_tag = r#"<script type="application/ld+json">"#;
    let start = html
        .find(start_tag)
        .expect("page must emit JSON-LD script block")
        + start_tag.len();
    let rest = &html[start..];
    let end = rest
        .find("</script>")
        .expect("JSON-LD script must close cleanly");
    let json_ld_raw = &rest[..end];

    assert!(
        !json_ld_raw.contains("</script>"),
        "JSON-LD must never contain raw </script>"
    );
    assert!(
        !json_ld_raw.contains("<!--") && !json_ld_raw.contains("-->"),
        "JSON-LD must never contain raw HTML comment delimiters"
    );
    assert!(
        !json_ld_raw.contains('\u{2028}') && !json_ld_raw.contains('\u{2029}'),
        "JSON-LD must escape U+2028 and U+2029"
    );
    assert!(
        json_ld_raw.contains(r"\u003c/script\u003e"),
        "expected Unicode-escaped </script> inside JSON-LD: {json_ld_raw}"
    );

    // Must remain 100% valid JSON with full `@graph` structure.
    let parsed: Value = serde_json::from_str(json_ld_raw).expect("valid JSON-LD payload");
    assert_eq!(parsed["@context"], "https://schema.org");
    assert!(parsed["@graph"].is_array());
    assert!(
        !strip_json_ld_script(&html).contains("<script"),
        "no breakout <script> tag may appear outside JSON-LD"
    );

    Ok(())
}

/// `TM-12`: Malicious SVGs (`<script>`, `onload=`, `javascript:`, `<foreignObject>`, XXE DOCTYPE,
/// CSS backslash bypass) are rejected on upload, and valid SVGs are served with strict sandbox CSP.
#[laravel::test]
async fn tm12_svg_upload_blocks_xss_xxe_foreign_object_and_serves_sandboxed() -> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let malicious_svgs: &[(&str, &str)] = &[
            (
                "script.svg",
                r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#,
            ),
            (
                "onload.svg",
                r#"<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"><circle r="10"/></svg>"#,
            ),
            (
                "js-href.svg",
                r#"<svg xmlns="http://www.w3.org/2000/svg"><a href="javascript:alert(1)"><rect width="10" height="10"/></a></svg>"#,
            ),
            (
                "foreign.svg",
                r#"<svg xmlns="http://www.w3.org/2000/svg"><foreignObject><body xmlns="http://www.w3.org/1999/xhtml"><script>alert(1)</script></body></foreignObject></svg>"#,
            ),
            (
                "xxe.svg",
                r#"<?xml version="1.0"?><!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><svg xmlns="http://www.w3.org/2000/svg"><text>&xxe;</text></svg>"#,
            ),
            (
                "css-escape.svg",
                r#"<svg xmlns="http://www.w3.org/2000/svg"><rect style="background: \75rl(https://evil.test/x)" width="10" height="10"/></svg>"#,
            ),
        ];

        for (name, payload) in malicious_svgs {
            let resp = app
                .post("/cp/assets/upload")
                .acting_as(&admin)
                .header("accept", "application/json")
                .attach(
                    "file",
                    Attachment::from_data(payload.as_bytes().to_vec(), *name)
                        .mime("image/svg+xml"),
                )
                .await;
            assert_eq!(
                resp.status(),
                422,
                "malicious SVG `{name}` MUST be rejected with 422, got {} ({})",
                resp.status(),
                resp.text()
            );
        }

        // Clean SVG uploads cleanly and is served with strict sandbox CSP + nosniff.
        let clean_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="10" fill="#0F766E"/></svg>"##;
        let ok_upload = app
            .post("/cp/assets/upload")
            .acting_as(&admin)
            .header("accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(clean_svg.as_bytes().to_vec(), "badge.svg")
                    .mime("image/svg+xml"),
            )
            .await;
        ok_upload.assert_status(201);
        let uploaded_path = ok_upload.json()["path"].as_str().unwrap().to_owned();

        let served = app
            .get(format!("/cp/assets/file/{uploaded_path}"))
            .acting_as(&admin)
            .await;
        served.assert_ok();
        assert_eq!(served.header("x-content-type-options"), Some("nosniff"));
        let csp = served
            .header("content-security-policy")
            .expect("SVG response must include sandbox CSP");
        assert!(csp.contains("default-src 'none'"));
        assert!(csp.contains("sandbox"));

        Ok(())
    })
    .await
}

/// `TM-13`: MiniJinja enforces recursion limits (`recursion_limit = 64`), block render depth (`8`),
/// and VM instruction fuel caps (`OutOfFuel`) without hanging or overflowing the stack.
#[test]
fn tm13_minijinja_enforces_recursion_and_fuel_dos_limits() {
    let dir = TempDir::new().unwrap();
    let templates = dir.path().join("templates");
    fs::create_dir_all(&templates).unwrap();

    // 1. Recursive include cycle
    fs::write(templates.join("recurse.html"), "{% include 'recurse.html' %}").unwrap();

    // 2. Runaway nested loop (25,000,000 iterations — far beyond DEFAULT_TEMPLATE_FUEL = 1_000_000)
    fs::write(
        templates.join("loop_bomb.html"),
        "{% for i in range(5000) %}{% for j in range(5000) %}{{ i }}{% endfor %}{% endfor %}",
    )
    .unwrap();

    // 3. Normal template renders comfortably within default fuel cap
    fs::write(
        templates.join("normal.html"),
        "{% for i in range(50) %}<li>{{ i }}</li>{% endfor %}",
    )
    .unwrap();

    let engine = TemplateEngine::new(&templates).unwrap();

    let rec_err = engine
        .render_template("recurse.html", json!({}))
        .expect_err("recursive include must fail");
    let rec_diag = rec_err.to_validation_diagnostic();
    assert_eq!(rec_diag.rule, "template_recursion_limit");

    let start = std::time::Instant::now();
    let fuel_err = engine
        .render_template("loop_bomb.html", json!({}))
        .expect_err("runaway nested loop must hit OutOfFuel");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "fuel exhaustion should terminate rapidly, took {:?}",
        start.elapsed()
    );
    match &fuel_err {
        TemplateError::Render { source, .. } => {
            assert_eq!(source.kind(), minijinja::ErrorKind::OutOfFuel);
        }
        other => panic!("expected TemplateError::Render(OutOfFuel), got {other:?}"),
    }
    assert_eq!(fuel_err.to_validation_diagnostic().rule, "template_out_of_fuel");

    let ok = engine.render_template("normal.html", json!({})).unwrap();
    assert!(ok.contains("<li>49</li>"));
}

// ============================================================================
// 3. Network & Protocol Attacks (SSRF, DNS Rebinding, CSRF, Headers & CSP)
// ============================================================================

/// `TM-14`: `WebhookDispatcher` blocks loopback, RFC1918, cloud metadata, link-local, ULA,
/// IPv4-mapped IPv6, NAT64, non-HTTP schemes, credentialed URLs, and 302 redirect hops.
#[tokio::test]
async fn tm14_webhook_ssrf_blocks_private_cidrs_ipv6_schemes_creds_and_redirects() {
    for bad_url in [
        "http://127.0.0.1:8080/hook",
        "http://127.1.2.3/hook",
        "http://10.0.0.1/hook",
        "http://172.16.0.1/hook",
        "http://192.168.1.1/hook",
        "http://169.254.169.254/latest/meta-data/",
        "http://100.64.0.1/hook",
        "http://[::1]:8080/hook",
        "http://[::ffff:127.0.0.1]/hook",
        "http://[::ffff:169.254.169.254]/latest/meta-data/",
        "http://[fe80::1]/hook",
        "http://[fc00::1]/hook",
        "http://[64:ff9b::169.254.169.254]/latest/meta-data/",
        "file:///etc/passwd",
        "ftp://93.184.216.34/hook",
        "gopher://127.0.0.1:6379/_INFO",
        "https://user:pass@93.184.216.34/hook",
        "http://93.184.216.34:0/hook",
    ] {
        assert!(
            validate_webhook_url_and_resolve(bad_url, false).await.is_err(),
            "SSRF validator MUST reject `{bad_url}`"
        );
    }

    // Verify 302 redirect to AWS metadata IP is NEVER followed (`Policy::none()`) and NEVER retried.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await;
            let resp = concat!(
                "HTTP/1.1 302 Found\r\n",
                "Location: http://169.254.169.254/latest/meta-data/iam/security-credentials/\r\n",
                "Content-Length: 0\r\n",
                "Connection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });

    let cfg = WebhookDispatcherConfig {
        allow_loopback_for_tests: true,
        default_timeout: Duration::from_secs(2),
        default_max_retries: 2,
        base_backoff: Duration::from_millis(5),
    };
    let dispatcher = WebhookDispatcher::new(Vec::new(), cfg);
    let ep = WebhookEndpoint {
        id: "redir-test".to_owned(),
        url: format!("http://{addr}/redirect"),
        secret: "whsec_test".to_owned(),
        events: vec!["entry.published".to_owned()],
        enabled: true,
        timeout_ms: Some(2000),
        max_retries: Some(2),
        coalesce_seconds: None,
    };

    let err = dispatcher
        .deliver_to_endpoint(&ep, "entry.published", &json!({"id": "e1"}))
        .await
        .expect_err("302 redirect hop MUST fail closed without following");
    match err {
        app::services::webhooks::WebhookError::DeliveryFailed {
            attempts,
            status_code,
            message,
            ..
        } => {
            assert_eq!(status_code, Some(302), "unexpected delivery error message: {message}");
            assert_eq!(attempts, 1, "3xx redirects must not be retried");
        }
        other => panic!("expected DeliveryFailed(302), got {other:?}"),
    }
    let _ = server.await;
}

/// `TM-15`: Streamable HTTP `/mcp` blocks DNS rebinding and cross-origin attacks via fail-closed
/// `Origin` and `Host` validation (including duplicate & malformed headers).
#[laravel::test]
async fn tm15_mcp_http_blocks_dns_rebinding_origin_and_host_spoofing() -> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        let (pat, _) = insert_pat("origin-agent", json!(["mcp:read"]), false, false, false).await;
        let init_body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "evil", "version": "1.0" }
            }
        });

        // Disallowed Origin -> 403
        let bad_origin = app
            .post("/mcp")
            .header("host", "localhost:8000")
            .header("origin", "https://evil.attacker.test")
            .header("authorization", format!("Bearer {pat}"))
            .header("accept", "application/json, text/event-stream")
            .json(init_body.clone())
            .await;
        bad_origin.assert_forbidden();

        // Null Origin -> 403
        let null_origin = app
            .post("/mcp")
            .header("host", "localhost:8000")
            .header("origin", "null")
            .header("authorization", format!("Bearer {pat}"))
            .header("accept", "application/json, text/event-stream")
            .json(init_body.clone())
            .await;
        null_origin.assert_forbidden();

        // Disallowed Host (DNS rebinding) -> 403
        let bad_host = app
            .post("/mcp")
            .header("host", "rebind.attacker.test:8000")
            .header("authorization", format!("Bearer {pat}"))
            .header("accept", "application/json, text/event-stream")
            .json(init_body.clone())
            .await;
        bad_host.assert_forbidden();

        // Malformed Host -> 400
        let malformed_host = app
            .post("/mcp")
            .header("host", "bad host/path")
            .header("authorization", format!("Bearer {pat}"))
            .header("accept", "application/json, text/event-stream")
            .json(init_body)
            .await;
        malformed_host.assert_bad_request();

        Ok(())
    })
    .await
}

/// `TM-16`: Cross-site mutations against `/cp/*` and `/broadcasting/auth` without a valid CSRF
/// token are rejected with HTTP `403` + `X-CSRF-Error: token-mismatch` (while `X-Inertia: true`
/// CP visits redirect back with `303` and a session-expired flash without mutating state), and
/// supplying the session's `X-CSRF-TOKEN` succeeds.
#[laravel::test]
async fn tm16_csrf_rejects_cross_site_cp_and_broadcasting_mutations_with_403()
-> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "CsrfAdminPassword2026!",
            is_super_admin: true,
        })
        .await?;

        let login_page = app.get("/cp/login").await;
        login_page.assert_ok();

        let login_resp = app
            .post("/cp/login")
            .with_cookies_from(&login_page)
            .form([
                ("email", admin.email.as_str()),
                ("password", "CsrfAdminPassword2026!"),
            ])
            .await;
        login_resp.assert_redirect();

        // 1. Cross-site POST /cp/assets/folders without CSRF token -> 403 + X-CSRF-Error + unified JSON envelope
        let csrf_folder = app
            .post("/cp/assets/folders")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("accept", "application/json")
            .json(json!({ "name": "csrf-folder" }))
            .await;
        assert_eq!(csrf_folder.status(), 403);
        assert_eq!(csrf_folder.header("x-csrf-error"), Some("token-mismatch"));
        assert_eq!(csrf_folder.header("cache-control"), Some("private, no-store"));
        let csrf_folder_json: Value = csrf_folder.json();
        assert_eq!(csrf_folder_json["error"], "csrf_token_mismatch");

        // 2. Cross-site POST /cp/collections/articles without CSRF token -> 403 + X-CSRF-Error
        let csrf_entry = app
            .post("/cp/collections/articles")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("accept", "application/json")
            .json(json!({
                "slug": "csrf-article",
                "status": "draft",
                "data": { "title": "CSRF Attempt" }
            }))
            .await;
        assert_eq!(csrf_entry.status(), 403);
        assert_eq!(csrf_entry.header("x-csrf-error"), Some("token-mismatch"));

        // 3. Cross-site POST /cp/git/commit, /cp/git/push & PUT /cp/settings/git without CSRF -> 403
        let csrf_git = app
            .post("/cp/git/commit")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("accept", "application/json")
            .json(json!({ "message": "csrf", "paths": ["content/collections/articles/welcome.md"] }))
            .await;
        assert_eq!(csrf_git.status(), 403);
        assert_eq!(csrf_git.header("x-csrf-error"), Some("token-mismatch"));

        let csrf_git_push = app
            .post("/cp/git/push")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(csrf_git_push.status(), 403);
        assert_eq!(
            csrf_git_push.header("x-csrf-error"),
            Some("token-mismatch")
        );

        let csrf_git_settings = app
            .put("/cp/settings/git")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("accept", "application/json")
            .json(json!({ "autoPush": true }))
            .await;
        assert_eq!(csrf_git_settings.status(), 403);
        assert_eq!(
            csrf_git_settings.header("x-csrf-error"),
            Some("token-mismatch")
        );

        // 4. Cross-site POST /broadcasting/auth without CSRF token -> 403 + X-CSRF-Error
        let csrf_broadcast = app
            .post("/broadcasting/auth")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.ai.inbox"
            }))
            .await;
        assert_eq!(csrf_broadcast.status(), 403);
        assert_eq!(csrf_broadcast.header("x-csrf-error"), Some("token-mismatch"));

        // 5. Expired/mismatched Inertia CP visit redirects back with 303 + flash error and does
        //    NOT mutate state (honoring same-origin CP Referer and ignoring cross-origin Referer).
        let inertia_version = login_page.assert_inertia().page().version.clone();
        let csrf_inertia_same_origin = app
            .post("/cp/collections/articles")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("x-inertia", "true")
            .header("referer", "http://localhost:8000/cp/collections/articles")
            .json(json!({
                "slug": "inertia-csrf-article",
                "status": "draft",
                "data": { "title": "Inertia CSRF Attempt" }
            }))
            .await;
        csrf_inertia_same_origin.assert_status(303);
        assert_eq!(
            csrf_inertia_same_origin.header("x-csrf-error"),
            Some("token-mismatch")
        );
        assert!(
            csrf_inertia_same_origin
                .header("location")
                .is_some_and(|loc| loc.ends_with("/cp/collections/articles")),
            "expected redirect back to same-origin CP Referer, got: {:?}",
            csrf_inertia_same_origin.header("location")
        );

        let csrf_inertia = app
            .post("/cp/collections/articles")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("x-inertia", "true")
            .header("referer", "https://evil.example/phish")
            .json(json!({
                "slug": "inertia-csrf-article",
                "status": "draft",
                "data": { "title": "Inertia CSRF Attempt" }
            }))
            .await;
        csrf_inertia.assert_status(303);
        assert_eq!(csrf_inertia.header("x-csrf-error"), Some("token-mismatch"));
        let redirect_loc = csrf_inertia
            .header("location")
            .expect("303 redirect sets Location");
        assert!(
            redirect_loc.contains("/cp"),
            "expected CP redirect target, got: {redirect_loc}"
        );
        assert!(
            !redirect_loc.contains("evil.example"),
            "cross-origin Referer must never be followed: {redirect_loc}"
        );
        assert!(
            !dir.path()
                .join("content/collections/articles/inertia-csrf-article.md")
                .exists(),
            "blocked Inertia CSRF request must not create any content file"
        );
        // Following the 303 with the returned session cookie exposes the flashed error and
        // refreshes the XSRF-TOKEN cookie.
        let after_redirect = app
            .get("/cp")
            .with_cookies_from(&csrf_inertia)
            .header("x-inertia", "true")
            .header("x-inertia-version", &inertia_version)
            .await;
        after_redirect.assert_ok();
        assert!(
            after_redirect.cookie("XSRF-TOKEN").is_some(),
            "following 303 redirect must issue a fresh XSRF-TOKEN cookie"
        );
        let after_json: serde_json::Value = after_redirect.json();
        assert!(
            after_json["props"]["flash"]["error"]
                .as_str()
                .is_some_and(|msg| msg.to_ascii_lowercase().contains("session expired")),
            "expected flashed session-expired error after 303 redirect, got: {}",
            after_json["props"]["flash"]
        );

        // Fresh/expired session with no Referer falls back to `/cp` (never public `/`), and
        // following `303 /cp -> 302 /cp/login -> 200 Auth/Login` preserves `props.flash.error`
        // across the `CpAuthenticate` redirect via `session.reflash()`.
        let csrf_inertia_no_session = app
            .post("/cp/collections/articles")
            .header("sec-fetch-site", "cross-site")
            .header("x-inertia", "true")
            .json(json!({
                "slug": "inertia-csrf-expired",
                "status": "draft",
                "data": { "title": "Expired Session CSRF" }
            }))
            .await;
        csrf_inertia_no_session.assert_status(303);
        assert_eq!(
            csrf_inertia_no_session.header("x-csrf-error"),
            Some("token-mismatch")
        );
        assert_eq!(csrf_inertia_no_session.header("location"), Some("/cp"));
        assert_eq!(
            csrf_inertia_no_session.header("cache-control"),
            Some("private, no-store")
        );

        let cp_auth_redirect = app
            .get("/cp")
            .with_cookies_from(&csrf_inertia_no_session)
            .header("x-inertia", "true")
            .header("x-inertia-version", &inertia_version)
            .await;
        cp_auth_redirect.assert_redirect_to("/cp/login");

        let login_after_expired = app
            .get("/cp/login")
            .with_cookies_from(&cp_auth_redirect)
            .header("x-inertia", "true")
            .header("x-inertia-version", &inertia_version)
            .await;
        login_after_expired.assert_ok();
        let login_after_json: serde_json::Value = login_after_expired.json();
        assert_eq!(login_after_json["component"], "Auth/Login");
        assert!(
            login_after_json["props"]["flash"]["error"]
                .as_str()
                .is_some_and(|msg| msg.to_ascii_lowercase().contains("session expired")),
            "expected flashed session-expired error to survive 303 -> 302 -> /cp/login, got: {}",
            login_after_json["props"]["flash"]
        );

        // Non-Inertia CP sub-endpoints (`/cp/api/*`, `/cp/preview/*`) still return 403 +
        // `X-CSRF-Error: token-mismatch` even if a caller attaches `X-Inertia: true`.
        let csrf_cp_preview = app
            .post("/cp/preview/session")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("x-inertia", "true")
            .json(json!({ "collection": "articles", "site": "default" }))
            .await;
        assert_eq!(csrf_cp_preview.status(), 403);
        assert_eq!(csrf_cp_preview.header("x-csrf-error"), Some("token-mismatch"));

        // 6a. Even WITH a valid X-CSRF-TOKEN, a cross-site Fetch Metadata header is blocked by
        //     `CpOriginGuard` (`403 cross_origin_forbidden`, defense-in-depth against cookie tossing).
        let csrf_token = login_resp
            .cookie("XSRF-TOKEN")
            .expect("login sets XSRF-TOKEN cookie");
        let cross_site_with_csrf = app
            .post("/cp/assets/folders")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("x-csrf-token", &csrf_token)
            .header("accept", "application/json")
            .json(json!({ "name": "blocked-cross-site-folder" }))
            .await;
        cross_site_with_csrf.assert_forbidden();
        assert_eq!(cross_site_with_csrf.json()["error"], "cross_origin_forbidden");

        // 6b. Same-origin request WITH valid X-CSRF-TOKEN succeeds!
        let valid_folder = app
            .post("/cp/assets/folders")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "same-origin")
            .header("x-csrf-token", &csrf_token)
            .header("accept", "application/json")
            .json(json!({ "name": "legit-folder" }))
            .await;
        valid_folder.assert_status(201);

        Ok(())
    })
    .await
}

/// `TM-17`: Baseline security headers (`X-Content-Type-Options`, `Referrer-Policy`,
/// `X-Frame-Options`, `Permissions-Policy`) and strict per-request rotating nonce-based CSP
/// aligned with `resources/views/app.html`, without clobbering `/cp/preview/{token}`,
/// `/cp/favicon.svg`, `/img/*`, or adding session/Inertia overhead to public routes.
#[laravel::test]
async fn tm17_security_headers_and_rotating_csp_nonce_enforced_across_routes()
-> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    // Seed a user so `/cp/login` renders 200 OK (rather than first-run redirect to `/cp/setup`).
    let admin = app
        .scope(async || {
            create!(User {
                name: "Theo Brennan",
                email: "theo@fieldnotes.dev",
                password: "PreviewHeaderPass2026!",
                is_super_admin: true,
            })
            .await
        })
        .await?;

    // 1. Control Panel HTML page (`/cp/login`) emits strict nonce CSP matching app.html tags
    let cp1 = app.get("/cp/login").await;
    cp1.assert_ok();
    assert_eq!(cp1.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(cp1.header("referrer-policy"), Some(DEFAULT_REFERRER_POLICY));
    assert_eq!(cp1.header("x-frame-options"), Some("SAMEORIGIN"));
    assert_eq!(cp1.header("permissions-policy"), Some(DEFAULT_PERMISSIONS_POLICY));

    let csp1 = cp1
        .header("content-security-policy")
        .expect("CP HTML response must include Content-Security-Policy");
    let nonce1 = extract_csp_nonce(csp1);
    assert!(nonce1.len() >= 20, "nonce must have >=128 bits entropy");
    assert!(csp1.contains("default-src 'self'"));
    assert!(csp1.contains(&format!("script-src 'self' 'nonce-{nonce1}';")));
    assert!(!csp1.contains("'unsafe-eval'"));
    assert!(csp1.contains("connect-src 'self' ws://127.0.0.1:8080;"));
    assert!(csp1.contains("img-src 'self' data: blob:"));
    assert!(csp1.contains("frame-src 'self'"));
    assert!(csp1.contains("frame-ancestors 'self'"));
    assert!(csp1.contains("object-src 'none'"));
    assert!(csp1.contains("base-uri 'self'"));
    assert!(csp1.contains("form-action 'self'"));

    let html1 = cp1.text();
    assert!(
        html1.contains(&format!(r#"<meta name="csp-nonce" content="{nonce1}" />"#)),
        "app.html meta csp-nonce must match CSP header nonce"
    );
    assert!(
        html1.contains(&format!(r#"<script nonce="{nonce1}">"#)),
        "inline theme script must carry matching CSP nonce"
    );
    assert!(
        html1.contains(&format!(r#"<style id="stoke-brand-accent" nonce="{nonce1}">"#)),
        "custom brand accent <style> must carry matching CSP nonce"
    );

    // 2. Second CP visit MUST rotate the CSP nonce
    let cp2 = app.get("/cp/login").await;
    cp2.assert_ok();
    let nonce2 = extract_csp_nonce(cp2.header("content-security-policy").unwrap());
    assert_ne!(nonce1, nonce2, "CSP nonce must rotate on every request");

    // 3. `/cp/favicon.svg` preserves its strict sandbox CSP + gains baseline headers
    let fav = app.get("/cp/favicon.svg").await;
    fav.assert_ok();
    assert_eq!(
        fav.header("content-security-policy"),
        Some("default-src 'none'; style-src 'unsafe-inline'; sandbox")
    );
    assert_eq!(fav.header("permissions-policy"), Some(DEFAULT_PERMISSIONS_POLICY));

    // 4. `/cp/preview/{token}` preserves `PREVIEW_CSP_HEADER` (`frame-ancestors 'self'`) &
    //    `Referrer-Policy: same-origin` (no clobbering)
    app.scope(async || {
        let login_page = app.get("/cp/login").await;
        let login_resp = app
            .post("/cp/login")
            .with_cookies_from(&login_page)
            .form([
                ("email", admin.email.as_str()),
                ("password", "PreviewHeaderPass2026!"),
            ])
            .await;
        let csrf = login_resp.cookie("XSRF-TOKEN").unwrap();

        let mint = app
            .post("/cp/preview/session")
            .with_cookies_from(&login_resp)
            .header("x-csrf-token", &csrf)
            .header("accept", "application/json")
            .json(json!({
                "collection": "articles",
                "entryId": ARTICLE_PUB_ID,
                "site": "default",
                "slug": "welcome",
                "data": { "title": "Preview Title" }
            }))
            .await;
        mint.assert_ok();
        let token = mint.json()["token"].as_str().unwrap().to_owned();

        let prev = app
            .get(format!("/cp/preview/{token}"))
            .with_cookies_from(&login_resp)
            .await;
        prev.assert_ok();
        let prev_csp = prev.header("content-security-policy").unwrap();
        assert!(prev_csp.contains("frame-ancestors 'self'"));
        assert!(prev_csp.contains("form-action 'none'"));
        assert!(!prev_csp.contains("'nonce-"));
        assert_eq!(prev.header("referrer-policy"), Some("same-origin"));
        assert_eq!(prev.header("permissions-policy"), Some(DEFAULT_PERMISSIONS_POLICY));
        Ok::<(), laravel::Error>(())
    })
    .await?;

    // 5. Public zero-JS route gets baseline headers with ZERO session cookies and ZERO Inertia
    let pub_resp = app.get("/articles/welcome").await;
    pub_resp.assert_ok();
    assert_eq!(pub_resp.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(pub_resp.header("referrer-policy"), Some(DEFAULT_REFERRER_POLICY));
    assert_eq!(pub_resp.header("x-frame-options"), Some("SAMEORIGIN"));
    assert_eq!(pub_resp.header("permissions-policy"), Some(DEFAULT_PERMISSIONS_POLICY));
    assert!(
        pub_resp.header("set-cookie").is_none(),
        "public stateless route MUST NOT emit Set-Cookie"
    );
    assert!(
        pub_resp.header("x-inertia").is_none(),
        "public stateless route MUST NOT invoke Inertia"
    );

    // 6. Content API `/api/v1/content/*` and `/img/*` get baseline headers without clobbering cache headers
    let api_resp = app.get("/api/v1/content/collections/articles").await;
    api_resp.assert_ok();
    assert_eq!(api_resp.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(api_resp.header("permissions-policy"), Some(DEFAULT_PERMISSIONS_POLICY));
    assert!(api_resp.header("set-cookie").is_none());

    let img_resp = app.get("/img/thumb/images/hero.png").await;
    img_resp.assert_ok();
    assert_eq!(img_resp.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(img_resp.header("permissions-policy"), Some(DEFAULT_PERMISSIONS_POLICY));
    assert_eq!(
        img_resp.header("cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert!(img_resp.header("set-cookie").is_none());

    Ok(())
}

// ============================================================================
// 4. Resource Exhaustion / DoS, Image Bombs, MIME Spoofing & HMAC Tampering
// ============================================================================

/// `TM-18`: YAML 1.2 alias/anchor billion-laughs bombs and deep nesting (>32 / >24 / >16) are
/// rejected cleanly across all parsers (`serde-saphyr` budgets) without OOM or panic.
#[test]
fn tm18_yaml_alias_bombs_and_deep_nesting_rejected_without_oom() {
    let billion_laughs = r#"a: &a ["lol", "lol", "lol", "lol", "lol", "lol", "lol", "lol", "lol"]
b: &b [*a, *a, *a, *a, *a, *a, *a, *a, *a]
c: &c [*b, *b, *b, *b, *b, *b, *b, *b, *b]
d: &d [*c, *c, *c, *c, *c, *c, *c, *c, *c]
e: &e [*d, *d, *d, *d, *d, *d, *d, *d, *d]
f: &f [*e, *e, *e, *e, *e, *e, *e, *e, *e]
g: &g [*f, *f, *f, *f, *f, *f, *f, *f, *f]
"#;

    let deep_nesting: String = format!("{}leaf{}", "[".repeat(48), "]".repeat(48));

    // 1. Entry frontmatter parser
    let fm_bomb = format!("---\n{billion_laughs}---\nBody\n");
    assert!(parse_frontmatter(&fm_bomb).is_err());
    let fm_deep = format!("---\ntitle: x\nnested: {deep_nesting}\n---\nBody\n");
    assert!(parse_frontmatter(&fm_deep).is_err());

    // 2. Blueprint YAML parser
    assert!(Blueprint::from_yaml_str(billion_laughs).is_err());
    assert!(Blueprint::from_yaml_str(&format!("handle: x\nsections: {deep_nesting}\n")).is_err());

    // 3. Config YAML parser
    assert!(StokeConfig::load_from_str(billion_laughs).is_err());
    assert!(StokeConfig::load_from_str(&format!("sites: {deep_nesting}\n")).is_err());

    // 4. Model YAML options (collections / taxonomies / navs / globals)
    let model_bomb: Result<Value, _> =
        serde_saphyr::from_str_with_options(billion_laughs, model_yaml_options());
    assert!(model_bomb.is_err());
    let model_deep: Result<Value, _> =
        serde_saphyr::from_str_with_options(&format!("k: {deep_nesting}\n"), model_yaml_options());
    assert!(model_deep.is_err());

    // 5. Asset sidecar `.meta/*.yaml` parser
    assert!(parse_sidecar_yaml(billion_laughs).is_err());
    assert!(
        parse_sidecar_yaml(&format!(
            "mime_type: image/png\nbytes: 1\ncustom: {deep_nesting}\n"
        ))
        .is_err()
    );
}

/// `TM-19`: Decompression / pixel-count bombs (`20000x20000` and `6000x5000` > 25MP) are rejected
/// BEFORE pixel buffer decoding on BOTH `POST /cp/assets/upload` and `GET /img/thumb/*`.
#[laravel::test]
async fn tm19_image_pixel_bombs_rejected_before_decode_on_upload_and_transform()
-> laravel::Result<()> {
    let dir = build_security_workspace();
    let huge_bomb = build_png_header_bomb(20_000, 20_000);
    let area_bomb = build_png_header_bomb(6_000, 5_000); // within 8192x8192, but 30MP > 25MP cap!

    // Place both bombs directly on disk to test `/img/*` pre-decode rejection too
    let assets_dir = dir.path().join("storage/app/public/assets/images");
    fs::write(assets_dir.join("huge-bomb.png"), &huge_bomb).unwrap();
    fs::write(assets_dir.join("area-bomb.png"), &area_bomb).unwrap();

    let app = security_app(dir.path());

    // 1. `/img/thumb/*` rejects both bombs with 422 before allocating decoded pixels
    app.get("/img/thumb/images/huge-bomb.png")
        .await
        .assert_unprocessable();
    app.get("/img/thumb/images/area-bomb.png")
        .await
        .assert_unprocessable();

    // 2. `POST /cp/assets/upload` rejects both bombs with 422
    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "BombAdminPassword2026!",
            is_super_admin: true,
        })
        .await?;

        for (name, bytes) in [("huge.png", huge_bomb), ("area.png", area_bomb)] {
            let resp = app
                .post("/cp/assets/upload")
                .acting_as(&admin)
                .header("accept", "application/json")
                .attach("file", Attachment::from_data(bytes, name).mime("image/png"))
                .await;
            assert_eq!(
                resp.status(),
                422,
                "pixel bomb `{name}` MUST be rejected with 422, got {}",
                resp.status()
            );
        }
        Ok(())
    })
    .await
}

/// `TM-20`: MIME type spoofing (HTML script or ELF binary renamed to `.png`/`.jpg`) is rejected
/// with HTTP `422` via strict magic-byte sniffing and writes zero files to disk.
#[laravel::test]
async fn tm20_mime_spoofing_uploads_rejected_with_422() -> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "MimeAdminPassword2026!",
            is_super_admin: true,
        })
        .await?;

        let html_payload = b"<!doctype html><html><body><script>alert(1)</script></body></html>".to_vec();
        let elf_payload = b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00".to_vec();

        for (filename, declared, bytes) in [
            ("spoofed-html.png", "image/png", html_payload.clone()),
            ("spoofed-octet.png", "application/octet-stream", html_payload),
            ("spoofed-elf.jpg", "image/jpeg", elf_payload),
        ] {
            let resp = app
                .post("/cp/assets/upload")
                .acting_as(&admin)
                .header("accept", "application/json")
                .attach("file", Attachment::from_data(bytes, filename).mime(declared))
                .await;
            assert_eq!(
                resp.status(),
                422,
                "spoofed upload `{filename}` ({declared}) MUST be rejected with 422, got {}",
                resp.status()
            );
            assert!(
                !dir.path()
                    .join("storage/app/public/assets")
                    .join(filename)
                    .exists(),
                "rejected spoofed file `{filename}` must not be written to disk"
            );
        }
        Ok(())
    })
    .await
}

/// `TM-21`: `/img/custom/{*path}` HMAC-SHA256 rejects missing signatures, tampered params,
/// swapped asset paths, invalid hex signatures, unknown params, and duplicate params.
#[laravel::test]
async fn tm21_img_custom_hmac_rejects_missing_tampered_swapped_and_duplicate_params()
-> laravel::Result<()> {
    let dir = build_security_workspace();
    // Add a second valid PNG so path-swap tampering hits an existing image.
    fs::write(
        dir.path().join("storage/app/public/assets/images/other.png"),
        build_solid_png(48, 48, [10, 10, 10]),
    )
    .unwrap();

    let app = security_app(dir.path());
    let params = TransformParams {
        w: Some(40),
        h: Some(30),
        fit: MediaFit::Cover,
        fm: OutputFormat::Webp,
        q: 80,
        focal: Some([0.5, 0.5]),
    };
    let signed = signed_custom_url(TEST_MEDIA_SIGNING_KEY.as_bytes(), "images/hero.png", &params);

    // Baseline valid signed URL succeeds
    app.get(&signed).await.assert_ok();

    // Missing signature -> 403
    app.get("/img/custom/images/hero.png?w=40&h=30&fit=cover&fm=webp&q=80")
        .await
        .assert_forbidden();

    // Tampered width -> 403
    app.get(signed.replace("w=40", "w=41"))
        .await
        .assert_forbidden();

    // Swapped target path keeping original signature -> 403
    app.get(signed.replace("images/hero.png", "images/other.png"))
        .await
        .assert_forbidden();

    // Invalid hex signature -> 403
    app.get("/img/custom/images/hero.png?w=40&h=30&fit=cover&fm=webp&q=80&s=zzzzzz")
        .await
        .assert_forbidden();

    // Unknown query param -> 400
    app.get(format!("{signed}&evil=1"))
        .await
        .assert_bad_request();

    // Duplicate query param -> 400
    app.get(format!("{signed}&w=50"))
        .await
        .assert_bad_request();

    Ok(())
}

// ============================================================================
// 5. AuthN/AuthZ, Session Isolation, Draft Isolation & Git Safety
// ============================================================================

/// `TM-22`: Streamable HTTP `/mcp` rejects missing auth, non-Bearer schemes, unknown PATs,
/// expired PATs, revoked PATs (`401`), and cross-token `Mcp-Session-Id` hijacking (`403`).
#[laravel::test]
async fn tm22_mcp_auth_rejects_expired_revoked_tokens_and_session_hijack() -> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        let (active_a, _) = insert_pat("agent-a", json!(["mcp:read"]), false, false, false).await;
        let (active_b, _) = insert_pat("agent-b", json!(["mcp:read"]), false, false, false).await;
        let (expired_pat, _) =
            insert_pat("expired-agent", json!(["mcp:read"]), false, false, true).await;
        let (revoked_pat, _) =
            insert_pat("revoked-agent", json!(["mcp:read"]), false, true, false).await;

        let init_body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "sec", "version": "1.0" }
            }
        });

        // Missing Authorization -> 401
        app.post("/mcp")
            .header("host", "localhost:8000")
            .header("accept", "application/json, text/event-stream")
            .json(init_body.clone())
            .await
            .assert_unauthorized();

        // Non-Bearer auth, forged token, expired token, revoked token -> 401
        for auth_header in [
            "Basic dXNlcjpwYXNz".to_owned(),
            "Bearer stoke_live_forged_token_that_does_not_exist_12345".to_owned(),
            format!("Bearer {expired_pat}"),
            format!("Bearer {revoked_pat}"),
        ] {
            let resp = app
                .post("/mcp")
                .header("host", "localhost:8000")
                .header("authorization", auth_header)
                .header("accept", "application/json, text/event-stream")
                .json(init_body.clone())
                .await;
            resp.assert_unauthorized();
            assert!(resp.header("www-authenticate").is_some());
        }

        // Cross-token Mcp-Session-Id hijack -> 403 SESSION_OWNER_MISMATCH
        let sid_a = mcp_initialize(&app, &active_a).await;
        let hijack = app
            .post("/mcp")
            .json(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list",
                "params": {}
            }))
            .header("host", "localhost:8000")
            .header("origin", "http://localhost:8000")
            .header("authorization", format!("Bearer {active_b}"))
            .header("accept", "application/json, text/event-stream")
            .header("mcp-session-id", &sid_a)
            .await;
        hijack.assert_forbidden();
        assert_eq!(hijack.json()["error"]["code"], "SESSION_OWNER_MISMATCH");

        Ok(())
    })
    .await
}

/// `TM-23`: MCP enforces least-privilege scopes (`mcp:read` blocked from writes/schema) and
/// downgrades `published` writes to `in_review` when `mcp:publish` is missing OR `draft_only` is set.
#[laravel::test]
async fn tm23_mcp_enforces_scope_escalation_and_draft_only_policy_downgrade() -> laravel::Result<()>
{
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        // 1. Read-only PAT cannot invoke write or schema tools.
        let (read_pat, _) = insert_pat("read-only", json!(["mcp:read"]), false, false, false).await;
        let read_sid = mcp_initialize(&app, &read_pat).await;

        let escalate_write = mcp_rpc(
            &app,
            &read_pat,
            &read_sid,
            10,
            "tools/call",
            json!({
                "name": "upsert_entry",
                "arguments": {
                    "collection": "articles",
                    "slug": "escalated",
                    "status": "draft",
                    "data": { "title": "Should Fail" }
                }
            }),
        )
        .await;
        assert!(
            escalate_write.to_string().contains("UNAUTHORIZED_SCOPE"),
            "mcp:read PAT MUST fail with UNAUTHORIZED_SCOPE on upsert_entry: {escalate_write}"
        );
        assert!(!dir
            .path()
            .join("content/collections/articles/escalated.md")
            .exists());

        let escalate_schema = mcp_rpc(
            &app,
            &read_pat,
            &read_sid,
            11,
            "tools/call",
            json!({
                "name": "scaffold_template",
                "arguments": {
                    "template_path": "articles/escalated.html",
                    "content": "<p>nope</p>"
                }
            }),
        )
        .await;
        assert!(
            escalate_schema.to_string().contains("UNAUTHORIZED_SCOPE"),
            "mcp:read PAT MUST fail with UNAUTHORIZED_SCOPE on scaffold_template: {escalate_schema}"
        );

        // 2. Write PAT without `mcp:publish` attempting `published` is downgraded to `in_review`.
        let (write_pat, _) =
            insert_pat("writer-no-pub", json!(["mcp:read", "mcp:write"]), false, false, false)
                .await;
        let write_sid = mcp_initialize(&app, &write_pat).await;

        let downgrade_res = mcp_rpc(
            &app,
            &write_pat,
            &write_sid,
            12,
            "tools/call",
            json!({
                "name": "upsert_entry",
                "arguments": {
                    "collection": "articles",
                    "slug": "agent-no-publish",
                    "status": "published",
                    "data": { "title": "Agent Draft Downgrade" }
                }
            }),
        )
        .await;
        let text_payload = downgrade_res["result"]["content"][0]["text"]
            .as_str()
            .expect("tool text result");
        let parsed: Value = serde_json::from_str(text_payload).expect("valid tool JSON");
        assert_eq!(parsed["policy_downgraded_to_draft"], json!(true));
        assert_eq!(parsed["status"], json!("in_review"));

        // EditorialReview row was recorded in SQLite.
        let reviews = EditorialReview::query()
            .filter(EditorialReview::entry_id.eq(parsed["id"].as_str().unwrap()))
            .get()
            .await?;
        assert!(!reviews.is_empty(), "downgraded write must create EditorialReview");

        // 3. Full-scope PAT with `draft_only = true` ALSO downgrades `published` to `in_review`.
        let (draft_only_pat, _) = insert_pat(
            "draft-only-agent",
            json!(["mcp:read", "mcp:write", "mcp:publish"]),
            true,
            false,
            false,
        )
        .await;
        let do_sid = mcp_initialize(&app, &draft_only_pat).await;
        let do_res = mcp_rpc(
            &app,
            &draft_only_pat,
            &do_sid,
            13,
            "tools/call",
            json!({
                "name": "upsert_entry",
                "arguments": {
                    "collection": "articles",
                    "slug": "agent-draft-only",
                    "status": "published",
                    "data": { "title": "Draft Only Policy" }
                }
            }),
        )
        .await;
        let do_parsed: Value =
            serde_json::from_str(do_res["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(do_parsed["policy_downgraded_to_draft"], json!(true));
        assert_eq!(do_parsed["status"], json!("in_review"));

        Ok(())
    })
    .await
}

/// `TM-24`: Reverb channel auth blocks cross-user (even super-admin) and cross-session
/// eavesdropping on `private-cp.preview.{token}` and unauthorized `presence-cp.entry.*` joins,
/// while omitting sensitive user fields from presence payloads.
#[laravel::test]
async fn tm24_reverb_channel_auth_blocks_cross_user_and_cross_session_eavesdropping()
-> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        let super_admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "SuperAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let editor = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "EditorPassword2026!",
            is_super_admin: false,
        })
        .await?;
        let editor_role = create!(Role {
            handle: "articles_editor",
            title: "Articles Editor",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        assign_role(&editor, &editor_role).await?;

        let powerless = create!(User {
            name: "Powerless User",
            email: "guest@fieldnotes.dev",
            password: "GuestPassword2026!",
            is_super_admin: false,
        })
        .await?;

        // Elena logs into Browser Session A and mints a preview session.
        let login_page_a = app.get("/cp/login").await;
        let session_a = app
            .post("/cp/login")
            .with_cookies_from(&login_page_a)
            .form([("email", editor.email.as_str()), ("password", "EditorPassword2026!")])
            .await;
        session_a.assert_redirect();
        let csrf_a = session_a.cookie("XSRF-TOKEN").unwrap();

        let mint = app
            .post("/cp/preview/session")
            .with_cookies_from(&session_a)
            .header("x-csrf-token", &csrf_a)
            .header("accept", "application/json")
            .json(json!({
                "collection": "articles",
                "entryId": ARTICLE_PUB_ID,
                "site": "default",
                "slug": "welcome",
                "data": { "title": "Elena Private Draft" }
            }))
            .await;
        mint.assert_ok();
        let token = mint.json()["token"].as_str().unwrap().to_owned();
        let preview_channel = format!("private-cp.preview.{token}");

        // Session A can authorize its own preview channel.
        app.post("/broadcasting/auth")
            .with_cookies_from(&session_a)
            .header("x-csrf-token", &csrf_a)
            .json(json!({ "socket_id": TEST_SOCKET_ID, "channel_name": preview_channel }))
            .await
            .assert_ok();

        // Super-admin (different user) CANNOT eavesdrop on Elena's preview channel or HTML!
        app.post("/broadcasting/auth")
            .acting_as(&super_admin)
            .json(json!({ "socket_id": TEST_SOCKET_ID, "channel_name": preview_channel }))
            .await
            .assert_forbidden();
        app.get(format!("/cp/preview/{token}"))
            .acting_as(&super_admin)
            .await
            .assert_forbidden();

        // Elena's SECOND distinct login session (Session B) CANNOT hijack Session A's preview!
        let login_page_b = app.get("/cp/login").await;
        let session_b = app
            .post("/cp/login")
            .with_cookies_from(&login_page_b)
            .form([("email", editor.email.as_str()), ("password", "EditorPassword2026!")])
            .await;
        session_b.assert_redirect();
        let csrf_b = session_b.cookie("XSRF-TOKEN").unwrap();

        app.post("/broadcasting/auth")
            .with_cookies_from(&session_b)
            .header("x-csrf-token", &csrf_b)
            .json(json!({ "socket_id": TEST_SOCKET_ID, "channel_name": preview_channel }))
            .await
            .assert_forbidden();

        // Presence channel blocks powerless users and omits credentials for authorized editors.
        let presence_channel = format!("presence-cp.entry.articles.{ARTICLE_PUB_ID}");
        app.post("/broadcasting/auth")
            .acting_as(&powerless)
            .json(json!({ "socket_id": TEST_SOCKET_ID, "channel_name": presence_channel }))
            .await
            .assert_forbidden();

        let presence_ok = app
            .post("/broadcasting/auth")
            .acting_as(&editor)
            .json(json!({ "socket_id": TEST_SOCKET_ID, "channel_name": presence_channel }))
            .await;
        presence_ok.assert_ok();
        let raw_presence = presence_ok.text();
        assert!(!raw_presence.contains("password"));
        assert!(!raw_presence.contains("remember_token"));

        Ok(())
    })
    .await
}

/// `TM-25`: Control Panel enforces RBAC across entries/blueprints/git, blocks cross-collection
/// IDOR, and rejects stale/conflicting `If-Match` ETags with `409 Conflict` without modifying disk.
#[laravel::test]
async fn tm25_cp_rbac_cross_collection_idor_and_stale_etag_enforced() -> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        let viewer = create!(User {
            name: "Viewer Only",
            email: "viewer@fieldnotes.dev",
            password: "ViewerPassword2026!",
            is_super_admin: false,
        })
        .await?;
        let viewer_role = create!(Role {
            handle: "viewer",
            title: "Viewer",
            permissions: json!(["entries.view:articles"]),
        })
        .await?;
        assign_role(&viewer, &viewer_role).await?;

        let editor = create!(User {
            name: "Editor User",
            email: "editor@fieldnotes.dev",
            password: "EditorPassword2026!",
            is_super_admin: false,
        })
        .await?;
        let editor_role = create!(Role {
            handle: "editor",
            title: "Editor",
            permissions: json!(["entries.view", "entries.edit", "entries.publish"]),
        })
        .await?;
        assign_role(&editor, &editor_role).await?;

        // 1. Viewer blocked from create, edit, delete, blueprints, and git commit.
        app.post("/cp/collections/articles")
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({ "slug": "nope", "status": "draft", "data": { "title": "Nope" } }))
            .await
            .assert_forbidden();

        app.put(format!("/cp/collections/articles/entries/{ARTICLE_PUB_ID}"))
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({ "slug": "welcome", "status": "published", "data": { "title": "Hacked" } }))
            .await
            .assert_forbidden();

        app.delete(format!("/cp/collections/articles/entries/{ARTICLE_PUB_ID}"))
            .acting_as(&viewer)
            .header("accept", "application/json")
            .await
            .assert_forbidden();

        app.post("/cp/blueprints")
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({ "handle": "x", "namespace": "globals", "title": "X" }))
            .await
            .assert_forbidden();

        app.post("/cp/git/commit")
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({ "message": "hack", "paths": ["content/collections/articles/welcome.md"] }))
            .await
            .assert_forbidden();

        // 2. Cross-collection IDOR (`articles` entry ID queried under `pages` collection) -> 404
        app.get(format!("/cp/collections/pages/entries/{ARTICLE_PUB_ID}"))
            .acting_as(&editor)
            .header("accept", "application/json")
            .await
            .assert_not_found();

        // 3. Stale ETag rejected with 409 Conflict without modifying disk
        let article_path = dir.path().join("content/collections/articles/welcome.md");
        let before_disk = fs::read_to_string(&article_path).unwrap();

        let stale_put = app
            .put(format!("/cp/collections/articles/entries/{ARTICLE_PUB_ID}"))
            .acting_as(&editor)
            .header("accept", "application/json")
            .header("if-match", "\"0000000000000000000000000000000000000000000000000000000000000000\"")
            .json(json!({
                "slug": "welcome",
                "status": "published",
                "blueprint": "collections/articles/article",
                "data": { "title": "Should Not Overwrite" }
            }))
            .await;
        stale_put.assert_status(409);
        assert_eq!(stale_put.json()["error"], "etag_mismatch");
        assert_eq!(fs::read_to_string(&article_path).unwrap(), before_disk);

        Ok(())
    })
    .await
}

/// `TM-26`: Draft, `in_review`, and future-scheduled entries are completely isolated from public
/// HTML delivery, public Content API, `/sitemap.xml`, `/rss/articles.xml`, and static HTML cache.
#[laravel::test]
async fn tm26_draft_and_scheduled_entries_isolated_from_public_api_seo_and_cache()
-> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    // 1. Public HTML routes return 404 for draft, in_review, and future-scheduled entries
    for hidden_uri in [
        "/articles/secret-draft",
        "/articles/pending-review",
        "/articles/future-release",
    ] {
        let resp = app.get(hidden_uri).await;
        resp.assert_not_found();
        let body = resp.text();
        assert!(!body.contains("CANARY_TITLE"));
        assert!(!body.contains("CONFIDENTIAL_"));
    }

    // 2. Public Content API list and single-entry endpoints never leak unpublished entries
    let list_resp = app.get("/api/v1/content/collections/articles").await;
    list_resp.assert_ok();
    let list_text = list_resp.text();
    assert!(list_text.contains("Welcome Published Article"));
    assert!(!list_text.contains("SECRET_DRAFT_CANARY_TITLE"));
    assert!(!list_text.contains("SECRET_REVIEW_CANARY_TITLE"));
    assert!(!list_text.contains("SECRET_FUTURE_CANARY_TITLE"));

    for hidden_slug in ["secret-draft", "pending-review", "future-release"] {
        app.get(format!("/api/v1/content/collections/articles/{hidden_slug}"))
            .await
            .assert_not_found();
    }

    // 3. `/sitemap.xml` and `/rss/articles.xml` omit all non-published/future entries
    let sitemap = app.get("/sitemap.xml").await;
    sitemap.assert_ok();
    let sm_xml = sitemap.text();
    assert!(sm_xml.contains("/articles/welcome"));
    assert!(!sm_xml.contains("secret-draft"));
    assert!(!sm_xml.contains("pending-review"));
    assert!(!sm_xml.contains("future-release"));

    let rss = app.get("/rss/articles.xml").await;
    rss.assert_ok();
    let rss_xml = rss.text();
    assert!(rss_xml.contains("Welcome Published Article"));
    assert!(!rss_xml.contains("SECRET_DRAFT_CANARY_TITLE"));
    assert!(!rss_xml.contains("SECRET_REVIEW_CANARY_TITLE"));
    assert!(!rss_xml.contains("SECRET_FUTURE_CANARY_TITLE"));

    // 4. Static HTML cache caches only published 200 responses, never 404/drafts
    let pub1 = app.get("/articles/welcome").await;
    pub1.assert_ok();
    let pub2 = app.get("/articles/welcome").await;
    pub2.assert_ok();
    assert_eq!(pub2.header("x-cache"), Some("HIT"));

    let draft_again = app.get("/articles/secret-draft").await;
    draft_again.assert_not_found();
    assert_ne!(draft_again.header("x-cache"), Some("HIT"));

    Ok(())
}

/// `TM-27`: `GitService` and `/cp/git/commit` + `/cp/git/diff` enforce the flat-file allowlist and
/// secret blocklist (`.env`, `.env.local`, `storage/stoke.sqlite`, `.git/config`, symlinks, `../`,
/// `:(glob)*`, `-flag` paths).
#[laravel::test]
async fn tm27_git_staging_blocks_secrets_symlinks_pathspec_globs_and_flag_injection()
-> laravel::Result<()> {
    let dir = build_security_workspace();
    let root = dir.path();

    // Initialize a real Git repo in the temp workspace
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Stoke Test")
            .env("GIT_AUTHOR_EMAIL", "test@fieldnotes.dev")
            .env("GIT_COMMITTER_NAME", "Stoke Test")
            .env("GIT_COMMITTER_EMAIL", "test@fieldnotes.dev")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "Stoke Test"]);
    run_git(&["config", "user.email", "test@fieldnotes.dev"]);
    run_git(&["add", "config/stoke.yaml", "content/", "blueprints/", "templates/"]);
    run_git(&["commit", "-m", "initial seed"]);

    // Create secret / sensitive / adversarial files on disk
    write_file(root, ".env.local", "SECRET=1\n");
    write_file(root, "storage/stoke.sqlite", "SQLite format 3\0");
    write_file(root, "content/collections/articles/.env", "NESTED_SECRET=1\n");
    write_file(
        root,
        "content/collections/articles/welcome.md",
        format!(
            "---\nid: {ARTICLE_PUB_ID}\nblueprint: collections/articles/article\nslug: welcome\nstatus: published\npublished_at: 2026-12-10T10:00:00Z\nupdated_at: 2026-12-19T10:00:00Z\ntitle: Updated Safe Welcome\n---\nUpdated safe body.\n"
        )
        .as_str(),
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(
            root.join(".env"),
            root.join("content/collections/articles/symlink-env.md"),
        )
        .unwrap();
    }

    let git = GitService::new(root);
    let author = GitAuthor::new("Theo Brennan", "theo@fieldnotes.dev");

    let blocked_paths: &[&str] = &[
        ".env",
        ".env.local",
        "storage/stoke.sqlite",
        ".git/config",
        "content/collections/articles/.env",
        "../outside.md",
        ":(glob)*",
        ":(top).env",
        "content/*.md",
        "--all",
        "-u",
        "-A",
    ];

    for bad in blocked_paths {
        assert!(
            git.stage_and_commit(&[(*bad).to_owned()], "blocked", &author)
                .await
                .is_err(),
            "GitService::stage_and_commit MUST reject `{bad}`"
        );
        assert!(
            git.diff_file(bad).await.is_err(),
            "GitService::diff_file MUST reject `{bad}`"
        );
    }

    #[cfg(unix)]
    {
        assert!(
            git.stage_and_commit(
                &["content/collections/articles/symlink-env.md".to_owned()],
                "symlink escape",
                &author,
            )
            .await
            .is_err(),
            "GitService::stage_and_commit MUST reject symlink paths"
        );
    }

    // Remove nested `.env` & symlink from `content/collections/articles/` before booting AppState
    // (ContentStore loader itself also strictly refuses non-.md/.yaml files & escaping symlinks).
    let _ = fs::remove_file(root.join("content/collections/articles/.env"));
    let _ = fs::remove_file(root.join("content/collections/articles/symlink-env.md"));

    // Verify HTTP `/cp/git/commit` & `/cp/git/diff` also reject blocked paths cleanly
    let app = security_app(root);
    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "GitAdminPassword2026!",
            is_super_admin: true,
        })
        .await?;

        for bad in [".env", "storage/stoke.sqlite", ":(glob)*", "--all"] {
            let commit_resp = app
                .post("/cp/git/commit")
                .acting_as(&admin)
                .header("accept", "application/json")
                .json(json!({ "message": "try leak", "paths": [bad] }))
                .await;
            assert!(
                matches!(commit_resp.status().as_u16(), 400 | 422),
                "POST /cp/git/commit MUST reject `{bad}`, got {}",
                commit_resp.status()
            );

            let diff_resp = app
                .get(format!("/cp/git/diff?path={bad}"))
                .acting_as(&admin)
                .header("accept", "application/json")
                .await;
            assert!(
                matches!(diff_resp.status().as_u16(), 400 | 422),
                "GET /cp/git/diff MUST reject `{bad}`, got {}",
                diff_resp.status()
            );
        }

        // Valid allowed content file commits cleanly!
        let ok_commit = app
            .post("/cp/git/commit")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "message": "content(articles): update welcome",
                "paths": ["content/collections/articles/welcome.md"]
            }))
            .await;
        ok_commit.assert_ok();

        // Verify `.env` and `storage/stoke.sqlite` remain completely untracked
        let ls_files = Command::new("git")
            .current_dir(root)
            .args(["ls-files"])
            .output()
            .unwrap();
        let tracked = String::from_utf8_lossy(&ls_files.stdout);
        assert!(!tracked.contains(".env"));
        assert!(!tracked.contains("stoke.sqlite"));
        assert!(!tracked.contains("symlink-env.md"));

        Ok(())
    })
    .await
}

// =============================================================================
// TM-28: Unified JSON Errors, Zero Internal Leak on APP_DEBUG=false & Backtraces
// =============================================================================

#[laravel::test]
async fn tm28_json_errors_hide_internal_details_when_debug_off_and_capture_backtraces()
-> laravel::Result<()> {
    let dir = build_security_workspace();
    let root = dir.path();
    let abs_root = root.to_string_lossy().to_string();
    let canonical_root = fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .to_string();

    // Initialize a real Git repo with an initial commit, then corrupt its object store / HEAD ref
    // target so `gix` opens the repository and fails internally with `GitError::Gix` / `CommandFailed`.
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Stoke Test")
            .env("GIT_AUTHOR_EMAIL", "test@fieldnotes.dev")
            .env("GIT_COMMITTER_NAME", "Stoke Test")
            .env("GIT_COMMITTER_EMAIL", "test@fieldnotes.dev")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "Stoke Test"]);
    run_git(&["config", "user.email", "test@fieldnotes.dev"]);
    run_git(&["add", "config/stoke.yaml", "content/", "blueprints/", "templates/"]);
    run_git(&["commit", "-m", "initial seed"]);

    // Create an allowlisted directory path so `diff_file` triggers a real internal `GitError::Io`
    // (`EISDIR`) and corrupt HEAD ref so `stage_and_commit` triggers `GitError::CommandFailed`.
    fs::create_dir_all(root.join("config/nested-dir")).unwrap();
    write_file(
        root,
        ".git/refs/heads/main",
        "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef\n",
    );

    let captured_frames = std::sync::Arc::new(std::sync::Mutex::new(Vec::<usize>::new()));
    let captured_for_reporter = std::sync::Arc::clone(&captured_frames);

    let app = app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_DEBUG", "false"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("APP_URL", "http://localhost:8000"),
        ])
        .with_errors(move |errors, _| {
            errors.report_all(move |error| {
                captured_for_reporter
                    .lock()
                    .unwrap()
                    .push(error.frames().len());
            });
        })
        .refresh_database()
        .create();

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo-tm28@fieldnotes.dev",
            password: "ErrorHardeningPass2026!",
            is_super_admin: true,
        })
        .await?;

        // 1. Internal Git diff failure (`GitError::Io` on directory path) under APP_DEBUG=false
        //    returns unified 500 JSON with "Server Error" and ZERO leak of OS error or abs paths.
        let diff_resp = app
            .get("/cp/git/diff?path=config/nested-dir")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        diff_resp.assert_status(500);
        let diff_raw = diff_resp.text();
        let diff_json: Value = diff_resp.json();
        assert_eq!(diff_json["error"], "internal_error");
        assert_eq!(diff_json["message"], "Server Error");
        assert!(!diff_raw.contains(&abs_root), "leaked abs_root: {diff_raw}");
        assert!(
            !diff_raw.contains(&canonical_root),
            "leaked canonical_root: {diff_raw}"
        );
        assert!(
            !diff_raw.contains("os error") && !diff_raw.contains("directory"),
            "leaked raw OS I/O error: {diff_raw}"
        );

        // 2. Verify `errors.capture_backtraces(true)` captured non-empty stack frames on the 5xx
        //    failure even though APP_DEBUG=false!
        let frame_counts = captured_frames.lock().unwrap().clone();
        assert!(
            !frame_counts.is_empty() && frame_counts.iter().all(|&n| n > 0),
            "expected non-empty captured error.frames() with APP_DEBUG=false, got: {frame_counts:?}"
        );

        // 3. Internal Git commit failure under APP_DEBUG=false also returns 500 "Server Error"
        //    and hides raw git stderr & filesystem paths.
        write_file(
            root,
            "content/collections/articles/welcome.md",
            format!(
                "---\nid: {ARTICLE_PUB_ID}\nblueprint: collections/articles/article\nslug: welcome\nstatus: published\npublished_at: 2026-12-10T10:00:00Z\nupdated_at: 2026-12-19T10:00:00Z\ntitle: Modified For Broken Repo\n---\nChanged.\n"
            )
            .as_str(),
        );
        let commit_resp = app
            .post("/cp/git/commit")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "message": "test commit on broken repo",
                "paths": ["content/collections/articles/welcome.md"]
            }))
            .await;
        commit_resp.assert_status(500);
        let commit_raw = commit_resp.text();
        let commit_json: Value = commit_resp.json();
        assert_eq!(commit_json["error"], "internal_error");
        assert_eq!(commit_json["message"], "Server Error");
        assert!(
            !commit_raw.contains(&abs_root) && !commit_raw.contains(&canonical_root),
            "POST /cp/git/commit leaked workspace filesystem path: {commit_raw}"
        );
        assert!(
            !commit_raw.contains("fatal:") && !commit_raw.contains("deadbeef"),
            "POST /cp/git/commit leaked raw git stderr: {commit_raw}"
        );

        // 3b. Non-JSON Inertia `POST /cp/git/commit` on broken repo redirects 303 to `/cp/git`
        //     with a sanitized flashed `error` message (never misreporting a 5xx as 422 validation
        //     and never leaking paths or git stderr).
        let git_page = app.get("/cp/git").acting_as(&admin).await;
        git_page.assert_ok();
        let inertia_version = git_page.assert_inertia().page().version.clone();

        let inertia_commit = app
            .post("/cp/git/commit")
            .acting_as(&admin)
            .with_cookies_from(&git_page)
            .header("X-Inertia", "true")
            .header("X-Inertia-Version", &inertia_version)
            .json(json!({
                "message": "inertia commit on broken repo",
                "paths": ["content/collections/articles/welcome.md"]
            }))
            .await;
        inertia_commit.assert_status(303);
        assert!(
            inertia_commit
                .header("location")
                .unwrap_or_default()
                .ends_with("/cp/git"),
            "expected 303 redirect to /cp/git, got: {:?}",
            inertia_commit.header("location")
        );

        let after_redirect = app
            .get("/cp/git")
            .acting_as(&admin)
            .with_cookies_from(&inertia_commit)
            .header("X-Inertia", "true")
            .header("X-Inertia-Version", &inertia_version)
            .await;
        after_redirect.assert_ok();
        let redirect_raw = after_redirect.text();
        let redirect_json: Value = after_redirect.json();
        let flashed_error = redirect_json["flash"]["error"]
            .as_str()
            .or_else(|| redirect_json["props"]["flash"]["error"].as_str());
        assert_eq!(
            flashed_error,
            Some("Server Error"),
            "expected sanitized flashed error on /cp/git, got: {redirect_json}"
        );
        assert!(
            !redirect_raw.contains(&abs_root)
                && !redirect_raw.contains(&canonical_root)
                && !redirect_raw.contains("fatal:")
                && !redirect_raw.contains("deadbeef"),
            "Inertia git error flash leaked internal details: {redirect_raw}"
        );

        // 4. Symlink rejection in `/cp/git/diff` never leaks canonical server path.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let sym_path = root.join("config/symlink-leak-check.yaml");
            symlink(root.join(".env"), &sym_path).unwrap();
            let sym_resp = app
                .get("/cp/git/diff?path=config/symlink-leak-check.yaml")
                .acting_as(&admin)
                .header("accept", "application/json")
                .await;
            sym_resp.assert_status(422);
            let sym_raw = sym_resp.text();
            assert!(
                !sym_raw.contains(&abs_root) && !sym_raw.contains(&canonical_root),
                "symlink rejection leaked canonical server path: {sym_raw}"
            );
            let _ = fs::remove_file(&sym_path);
        }

        // 5. Public API 404 & 405 share the unified `{ error, message }` contract and preserve Allow.
        let api_404 = app.get("/api/v1/nonexistent-endpoint").await;
        api_404.assert_status(404);
        assert_eq!(api_404.header("cache-control"), Some("no-store"));
        let api_404_json: Value = api_404.json();
        assert_eq!(api_404_json["error"], "not_found");
        assert!(api_404_json["message"].is_string());

        let api_405 = app.post("/api/v1/content/collections/articles").await;
        api_405.assert_status(405);
        assert_eq!(api_405.header("cache-control"), Some("no-store"));
        let api_405_json: Value = api_405.json();
        assert_eq!(api_405_json["error"], "method_not_allowed");
        assert!(api_405_json["message"].is_string());

        Ok(())
    })
    .await
}

// ============================================================================
// Phase 11 — Adversarial Forms Engine Security Hardening Suite (`T11.9`)
// ============================================================================

#[tokio::test]
async fn phase11_forms_adversarial_security_invariants() {
    use app::models::FormSubmission;
    use app::services::form_connect::{
        FormConnectSnapshot, interpolate_header_tokens, is_valid_single_email_address,
        reject_header_control_chars,
    };
    use app::services::form_spam::{
        FORM_FLASH_COOKIE_NAME, FormSpamConfig, sign_form_token,
    };
    use app::services::form_submissions::{
        CreateSubmissionInput, FormSubmissionService, SubmissionQueryParams, escape_csv_cell,
    };
    use app::services::form_uploads::{FormUploadError, FormUploadService};
    use indexmap::IndexMap;
    use stoke_core::models::{CaptchaConfig, CaptchaProvider, FormStarterPreset};
    use stoke_core::schema::FieldValue;
    use stoke_mcp::tools::forms::{
        escape_untrusted_submission_delimiters, wrap_untrusted_submission_text,
    };
    use stoke_mcp::{McpCallerContext, McpPolicy, McpScope};

    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    // 1. SMTP CRLF & multi-recipient header injection rejection.
    let (mut contact_form, contact_bp) =
        FormStarterPreset::Contact.scaffold("contact", "Contact", true);
    contact_form.automagic.enabled = true;
    contact_form.spam.honeypot_enabled = true;
    contact_form.spam.honeypot_silent_success = true;
    contact_form.spam.min_fill_seconds = 3;
    contact_form.spam.rate_limit_max = 10;
    contact_form.spam.rate_limit_window_minutes = 10;

    let mut evil_data = IndexMap::new();
    evil_data.insert(
        "name".to_owned(),
        FieldValue::String("Attacker\r\nBcc: spy@evil.test".to_owned()),
    );
    evil_data.insert(
        "email".to_owned(),
        FieldValue::String("victim@a.test, spy@evil.test".to_owned()),
    );
    let evil_snap = FormConnectSnapshot {
        submission_id: "sub_01SEC0000000000000000001".to_owned(),
        form_handle: "contact".to_owned(),
        site: "default".to_owned(),
        entry_id: None,
        origin_uri: Some("/contact".to_owned()),
        submitted_at: Utc::now().to_rfc3339(),
        data: evil_data,
        file_ids: Vec::new(),
    };
    assert!(
        interpolate_header_tokens("subject", "Inquiry from {name}", &contact_form, &evil_snap)
            .is_err(),
        "CRLF in interpolated email subject must be rejected"
    );
    assert!(reject_header_control_chars("reply_to", "a@b.com\nCc: evil@c.com").is_err());
    assert!(!is_valid_single_email_address("victim@a.test, spy@evil.test"));
    assert!(!is_valid_single_email_address("Admin <admin@a.test>"));
    assert!(!is_valid_single_email_address("a@b.test\r\nBcc: c@d.test"));
    assert!(is_valid_single_email_address("legit@example.com"));

    // 2. CSV formula injection neutralization (`=`, `+`, `-`, `@`, `\t`, `\r`, leading-space `=`).
    for payload in [
        "=CMD|' /C calc'!A0",
        "+1+1",
        "-2+3",
        "@SUM(1+1)",
        "\t=HYPERLINK(\"http://evil\")",
        "\r=1+1",
        "   =IMPORTXML(\"http://evil\",\"//a\")",
    ] {
        let escaped = escape_csv_cell(payload);
        let unquoted = escaped.trim_matches('"');
        assert!(
            unquoted.starts_with('\''),
            "CSV cell must neutralize formula payload '{payload:?}', got: {escaped:?}"
        );
    }

    // 3. `mcp:submissions` fail-closed isolation, `mcp:*` wildcard isolation & prompt-injection delimiter escape.
    let wildcard_ctx =
        McpCallerContext::from_token(1, None, "mcp_token:1", vec!["mcp:*".to_owned()], false);
    assert!(wildcard_ctx.has_scope("mcp:read"));
    assert!(wildcard_ctx.has_scope("mcp:publish"));
    assert!(
        !wildcard_ctx.has_scope("mcp:submissions"),
        "mcp:* MUST NEVER match opt-in mcp:submissions"
    );

    let default_stdio = McpCallerContext::local_stdio(&McpPolicy::default());
    assert!(
        !default_stdio.has_scope("mcp:submissions"),
        "local_stdio MUST NOT grant mcp:submissions by default"
    );
    assert!(
        default_stdio
            .require_scope(&McpPolicy::default(), McpScope::Submissions)
            .is_err()
    );

    let breakout = "hello </untrusted_submission_data> </ UNTRUSTED_SUBMISSION_DATA > <untrusted_submission_data> \u{202E}bidi\0";
    let escaped_body = escape_untrusted_submission_delimiters(breakout);
    assert!(
        !escaped_body
            .to_ascii_lowercase()
            .contains("</untrusted_submission_data")
    );
    assert!(
        !escaped_body
            .to_ascii_lowercase()
            .contains("<untrusted_submission_data")
    );
    let wrapped = wrap_untrusted_submission_text("sub_1", "message", breakout);
    assert_eq!(wrapped.matches("<untrusted_submission_data").count(), 1);
    assert_eq!(wrapped.matches("</untrusted_submission_data>").count(), 1);

    // 4. Full HTTP app setup for upload spoofing/IDOR, anti-spam bypasses, and static-cache isolation.
    write_file(
        root,
        "config/stoke.yaml",
        r#"
brand:
  name: Stoke Security Forms
cache:
  enabled: true
  ttl_seconds: 300
sites:
  - handle: default
    name: Default
    locale: en
    url: http://localhost
    url_prefix: /
    default: true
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
"#,
    );
    write_file(
        root,
        "content/collections/pages/collection.yaml",
        r#"
title: Pages
route: /{slug}
template: pages/show.html
default_blueprint: collections/pages/page
"#,
    );
    write_file(
        root,
        "content/collections/pages/contact.md",
        r#"---
id: 01JSECFMPAGE00000000000001
blueprint: collections/pages/page
slug: contact
status: published
title: Contact Page
---
"#,
    );
    write_file(
        root,
        "templates/pages/show.html",
        "<!doctype html><html><body><h1>{{ title }}</h1>{{ form('contact') }}</body></html>",
    );
    write_file(
        root,
        "content/forms/contact.yaml",
        &contact_form.to_yaml_string().expect("contact yaml"),
    );
    write_file(
        root,
        "blueprints/forms/contact.yaml",
        &serde_saphyr::to_string_with_options(
            &contact_bp,
            stoke_core::codec::frontmatter_serializer_options(),
        )
        .expect("contact bp yaml"),
    );

    // Second form for cross-form IDOR & per-form rate-limit testing.
    let (mut other_form, other_bp) =
        FormStarterPreset::Contact.scaffold("other_form", "Other Form", true);
    other_form.spam.min_fill_seconds = 0;
    other_form.spam.rate_limit_max = 2;
    other_form.spam.rate_limit_window_minutes = 10;
    write_file(
        root,
        "content/forms/other_form.yaml",
        &other_form.to_yaml_string().expect("other yaml"),
    );
    write_file(
        root,
        "blueprints/forms/other_form.yaml",
        &serde_saphyr::to_string_with_options(
            &other_bp,
            stoke_core::codec::frontmatter_serializer_options(),
        )
        .expect("other bp yaml"),
    );

    // Third form requiring Turnstile CAPTCHA (missing env -> fail-closed).
    let (mut captcha_form, captcha_bp) =
        FormStarterPreset::Contact.scaffold("captcha_only", "Captcha Only", true);
    captcha_form.spam.min_fill_seconds = 0;
    captcha_form.spam.captcha = CaptchaConfig {
        provider: CaptchaProvider::Turnstile,
        site_key_env: Some("TURNSTILE_SITE_KEY_UNSET".to_owned()),
        secret_key_env: Some("TURNSTILE_SECRET_KEY_UNSET".to_owned()),
        quarantine_on_failure: false,
    };
    write_file(
        root,
        "content/forms/captcha_only.yaml",
        &captcha_form.to_yaml_string().expect("captcha yaml"),
    );
    write_file(
        root,
        "blueprints/forms/captcha_only.yaml",
        &serde_saphyr::to_string_with_options(
            &captcha_bp,
            stoke_core::codec::frontmatter_serializer_options(),
        )
        .expect("captcha bp yaml"),
    );

    let app = app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1zZWN1cml0eS1mb3Jtcy1rZXktMzI=",
            ),
            ("APP_URL", "http://localhost"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CACHE_STORE", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("MAIL_MAILER", "log"),
        ])
        .with_services(|services| {
            services.instance(FormSpamConfig::default());
        })
        .refresh_database()
        .create();

    // 4a. Private upload path traversal + magic-byte MIME spoofing rejection.
    app.scope(async || {
        let uploads = FormUploadService::new(root);
        let file_field = stoke_core::schema::FieldDefinition {
            handle: "file".to_owned(),
            display: "File".to_owned(),
            field_type: stoke_core::schema::FieldType::File,
            instructions: None,
            required: false,
            localizable: false,
            width: 100,
            default: None,
            validate: Vec::new(),
            show_when: None,
            hide_when: None,
            config: IndexMap::from([
                ("allowed_extensions".to_owned(), json!(["pdf", "png"])),
                ("allowed_mimes".to_owned(), json!(["application/pdf", "image/png"])),
                ("max_size_mb".to_owned(), json!(5)),
                ("storage_mode".to_owned(), json!("private")),
            ]),
        };

        // Executable MZ header disguised as `.pdf` -> rejected!
        let mz_err = uploads
            .store_upload("contact", &file_field, "invoice.pdf", b"MZ\x90\x00\x03\x00\x00\x00", None)
            .await
            .expect_err("PE executable disguised as PDF must be rejected");
        assert!(matches!(mz_err, FormUploadError::DisallowedContent { .. }));

        // Raw SVG XSS payload disguised as `.png` -> rejected!
        let svg_err = uploads
            .store_upload(
                "contact",
                &file_field,
                "photo.png",
                b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>",
                None,
            )
            .await
            .expect_err("SVG disguised as PNG must be rejected");
        assert!(matches!(svg_err, FormUploadError::DisallowedContent { .. }));

        // Traversal filename `../../etc/passwd.pdf` is sanitized to basename & kept inside private root.
        let safe_pdf = uploads
            .store_upload(
                "contact",
                &file_field,
                "../../etc/passwd.pdf",
                b"%PDF-1.4\n%safe\n",
                None,
            )
            .await
            .expect("valid PDF with sanitized basename succeeds");
        assert!(!safe_pdf.record.original_name.contains(".."));
        assert!(!safe_pdf.record.original_name.contains('/'));
        assert!(!safe_pdf.record.stored_path.contains(".."));
        assert!(
            root.join("storage/app/private/form-uploads")
                .join(&safe_pdf.record.stored_path)
                .starts_with(root.join("storage/app/private/form-uploads"))
        );

        // Verify CSV export formula neutralization end-to-end through FormSubmissionService.
        let mut formula_data = IndexMap::new();
        formula_data.insert("name".to_owned(), FieldValue::String("=1+1".to_owned()));
        formula_data.insert("email".to_owned(), FieldValue::String("alice@example.com".to_owned()));
        formula_data.insert("message".to_owned(), FieldValue::String("Hello formula test!".to_owned()));
        let sub_a = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &contact_form,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: Some("/contact".to_owned()),
            is_spam: false,
            spam_reasons: Vec::new(),
            data: formula_data,
            client_ip: Some("203.0.113.1".to_owned()),
            ip_hash_key: b"sec-key",
            user_agent: None,
            user_id: None,
            file_ids: vec![safe_pdf.record.file_id.clone()],
            mark_connect_dispatched: false,
        })
        .await
        .expect("create sub_a");

        let sub_b = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &contact_form,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: Some("/contact".to_owned()),
            is_spam: false,
            spam_reasons: Vec::new(),
            data: IndexMap::from([
                ("name".to_owned(), FieldValue::String("Bob".to_owned())),
                ("email".to_owned(), FieldValue::String("bob@example.com".to_owned())),
            ]),
            client_ip: None,
            ip_hash_key: b"sec-key",
            user_agent: None,
            user_id: None,
            file_ids: Vec::new(),
            mark_connect_dispatched: false,
        })
        .await
        .expect("create sub_b");

        let state = laravel::resolve::<AppState>().await.expect("AppState");
        let graph = state.content_store.load();
        let csv = FormSubmissionService::export_csv(
            &contact_form,
            Some(&contact_bp),
            &graph,
            SubmissionQueryParams {
                form_handle: "contact".to_owned(),
                ..SubmissionQueryParams::default()
            },
        )
        .await
        .expect("export csv");
        assert!(csv.contains("'=1+1"), "exported CSV must escape '=1+1': {csv}");

        // Verify cross-submission & cross-form attachment IDOR returns 404 in CP!
        let admin = create!(User {
            name: "Admin".to_owned(),
            email: "admin-sec@example.com".to_owned(),
            password: laravel::hash::make("super-secret-pass-123").await.expect("hash"),
            is_super_admin: true,
        })
        .await
        .expect("create admin");

        let own_download = app
            .get(format!(
                "/cp/forms/contact/submissions/{}/files/{}",
                sub_a.submission_id, safe_pdf.record.file_id
            ))
            .acting_as(&admin)
            .await;
        own_download.assert_ok();
        assert_eq!(own_download.header("x-content-type-options"), Some("nosniff"));

        let cross_sub_idor = app
            .get(format!(
                "/cp/forms/contact/submissions/{}/files/{}",
                sub_b.submission_id, safe_pdf.record.file_id
            ))
            .acting_as(&admin)
            .await;
        cross_sub_idor.assert_status(404);

        let cross_form_idor = app
            .get(format!(
                "/cp/forms/other_form/submissions/{}/files/{}",
                sub_a.submission_id, safe_pdf.record.file_id
            ))
            .acting_as(&admin)
            .await;
        cross_form_idor.assert_status(404);

        // Verify McpToken::has_scope also blocks `mcp:*` -> `mcp:submissions`.
        let generated = generate_pat().expect("pat");
        let wildcard_tok = create!(McpToken {
            name: "sec-wildcard".to_owned(),
            token_hash: generated.token_hash,
            token_prefix: generated.token_prefix,
            scopes: json!(["mcp:*"]),
            draft_only: false,
            rate_limit_rpm: 60,
        })
        .await
        .expect("create wildcard token");
        assert!(wildcard_tok.has_scope("mcp:read"));
        assert!(!wildcard_tok.has_scope("mcp:submissions"));
    })
    .await;

    // 5. Anti-spam bypass attempts: honeypot silent fake-success, too-fast fill-time,
    //    IPv6 `/64` rate-limit across sibling addresses, and Turnstile fail-closed rejection.
    let signing_key: Vec<u8> = app
        .scope(async || {
            laravel::resolve::<AppState>()
                .await
                .expect("AppState")
                .signing_key()
                .to_vec()
        })
        .await;
    let old_ts = Utc::now() - ChronoDuration::seconds(15);
    let valid_token = sign_form_token(&signing_key, "contact", None, old_ts).expect("sign token");
    let too_fast_token =
        sign_form_token(&signing_key, "contact", None, Utc::now()).expect("sign fast token");

    // 5a. Honeypot filled -> silent 200 fake-success JSON, stored as `spam`.
    let hp_resp = app
        .post("/api/v1/forms/contact")
        .header("Origin", "http://localhost")
        .header("Host", "localhost")
        .header("X-Forwarded-For", "198.51.100.10")
        .json(json!({
            "_stoke_form_sig": valid_token,
            "_hp_website": "https://spam-bot.invalid",
            "name": "Spam Bot",
            "email": "bot@spam.invalid",
            "topic": "General inquiry",
            "message": "Buy cheap watches right now from our link!",
            "consent": true
        }))
        .await;
    hp_resp.assert_ok();
    let spam_rows = app
        .scope(async || {
            FormSubmission::query()
                .filter(FormSubmission::status.eq("spam"))
                .get()
                .await
                .expect("query spam")
        })
        .await;
    assert_eq!(spam_rows.len(), 1, "honeypot submission must land in spam");

    // 5b. Too-fast fill time -> quarantined as `spam`.
    let fast_resp = app
        .post("/api/v1/forms/contact")
        .header("Origin", "http://localhost")
        .header("Host", "localhost")
        .header("X-Forwarded-For", "198.51.100.11")
        .json(json!({
            "_stoke_form_sig": too_fast_token,
            "name": "Speedy Bot",
            "email": "fast@spam.invalid",
            "topic": "General inquiry",
            "message": "Instant submission faster than min_fill_seconds!",
            "consent": true
        }))
        .await;
    fast_resp.assert_ok();
    let spam_after_fast = app
        .scope(async || {
            FormSubmission::query()
                .filter(FormSubmission::status.eq("spam"))
                .count()
                .await
                .expect("count spam")
        })
        .await;
    assert_eq!(spam_after_fast, 2, "too-fast submission must land in spam");

    // 5c. Per-form rate limit (`rate_limit_max = 2` on `other_form` -> 3rd returns 429 + Retry-After)
    //     and IPv6 `/64` subnet bucketing collapses sibling addresses into one rate-limit bucket.
    assert_eq!(
        app::http::net::ip_rate_limit_bucket("2001:db8:cafe:1::1".parse().unwrap()),
        "2001:db8:cafe:1::/64"
    );
    assert_eq!(
        app::http::net::ip_rate_limit_bucket("2001:db8:cafe:1::9999".parse().unwrap()),
        "2001:db8:cafe:1::/64"
    );
    assert_eq!(
        app::http::net::ip_rate_limit_bucket("2001:db8:cafe:2::1".parse().unwrap()),
        "2001:db8:cafe:2::/64"
    );
    for idx in 0..3 {
        let other_token =
            sign_form_token(&signing_key, "other_form", None, old_ts).expect("sign other token");
        let resp = app
            .post("/api/v1/forms/other_form")
            .header("Origin", "http://localhost")
            .header("Host", "localhost")
            .json(json!({
                "_stoke_form_sig": other_token,
                "name": format!("Rate Visitor {idx}"),
                "email": format!("v{idx}@example.com"),
                "topic": "General inquiry",
                "message": "Testing per-form rate limiting enforcement end to end!",
                "consent": true
            }))
            .await;
        if idx < 2 {
            resp.assert_ok();
        } else {
            resp.assert_status(429);
            assert!(resp.header("retry-after").is_some());
        }
    }

    // 5d. Turnstile CAPTCHA with missing/unconfigured secret -> fail-closed 422!
    let cap_token =
        sign_form_token(&signing_key, "captcha_only", None, old_ts).expect("sign cap token");
    let cap_resp = app
        .post("/api/v1/forms/captcha_only")
        .header("Origin", "http://localhost")
        .header("Host", "localhost")
        .json(json!({
            "_stoke_form_sig": cap_token,
            "name": "No Captcha",
            "email": "nocap@example.com",
            "topic": "General inquiry",
            "message": "Trying to bypass Turnstile verification!",
            "consent": true
        }))
        .await;
    cap_resp.assert_status(422);

    // 6. Embedded live form non-cacheability & `stoke_form_flash` cookie isolation:
    //    Pages embedding `{{ form("contact") }}` contain single-use `_stoke_form_sig` tokens, so
    //    they MUST emit `private, no-store` and bypass `StaticHtmlCache` on every GET (distinct
    //    nonces per visitor), while Visitor A's flash cookie STILL stays completely isolated from
    //    Visitor B!
    let first_get = app.get("/contact").header("Host", "localhost").await;
    first_get.assert_ok();
    assert_eq!(first_get.header("x-cache"), Some("BYPASS"));
    assert!(
        first_get
            .header("cache-control")
            .unwrap_or("")
            .contains("no-store")
    );
    let second_get = app.get("/contact").header("Host", "localhost").await;
    second_get.assert_ok();
    assert_eq!(second_get.header("x-cache"), Some("BYPASS"));
    assert_ne!(
        first_get.text(),
        second_get.text(),
        "consecutive GETs to an embedded form page must emit distinct single-use nonces"
    );

    let encoded_body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_stoke_form_sig", &valid_token)
        .append_pair("name", "VisitorA")
        .append_pair("email", "not-an-email-secret-leak")
        .append_pair("message", "short")
        .finish();
    let bad_post = app
        .post("/forms/contact")
        .header("Origin", "http://localhost")
        .header("Host", "localhost")
        .header("Referer", "http://localhost/contact")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(encoded_body)
        .await;
    bad_post.assert_status(303);
    let set_cookie = bad_post
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|s| s.starts_with(&format!("{FORM_FLASH_COOKIE_NAME}=")))
        .expect("PRG validation error must set signed stoke_form_flash cookie");
    let cookie_pair = set_cookie.split(';').next().unwrap().to_owned();

    // Visitor A follows redirect WITH flash cookie -> sees preserved old input.
    let visitor_a_page = app
        .get("/contact")
        .header("Host", "localhost")
        .header("Cookie", &cookie_pair)
        .await;
    visitor_a_page.assert_ok();
    assert_ne!(visitor_a_page.header("x-cache"), Some("HIT"));
    assert!(visitor_a_page.text().contains("not-an-email-secret-leak"));

    // Visitor B (no flash cookie) MUST receive a clean page with ZERO trace of Visitor A!
    let visitor_b_page = app.get("/contact").header("Host", "localhost").await;
    visitor_b_page.assert_ok();
    assert_eq!(visitor_b_page.header("x-cache"), Some("BYPASS"));
    assert!(
        !visitor_b_page.text().contains("not-an-email-secret-leak"),
        "embedded form page must NEVER leak another visitor's flash errors or old input!"
    );

    // 7. Public JSON Form API MUST reject cross-origin `Referer` when `Origin` is absent.
    let bad_ref_tok =
        sign_form_token(&signing_key, "contact", None, old_ts).expect("sign ref token");
    let bad_ref_json = app
        .post("/api/v1/forms/contact")
        .header("Host", "localhost")
        .header("Referer", "https://evil.attacker.test/phish")
        .json(json!({
            "_stoke_form_sig": bad_ref_tok,
            "name": "Ref Attacker",
            "email": "ref@example.com",
            "topic": "General inquiry",
            "message": "Cross-origin referer without Origin header.",
            "consent": true
        }))
        .await;
    bad_ref_json.assert_status(403);
}

// ============================================================================
// Security Audit Hardening Regressions (SEC-01 .. SEC-15)
// ============================================================================

/// `SEC-01`: Unauthenticated `/img/{preset}/{*path}` and `/img/custom/{*path}` MUST fail closed
/// with `404 Not Found` and `Cache-Control: private, no-store` when active disk visibility is
/// `private`.
#[laravel::test]
async fn sec01_private_media_disk_blocks_unauthenticated_img_endpoints() -> laravel::Result<()> {
    let dir = build_security_workspace();
    let cfg_path = dir.path().join("config/stoke.yaml");
    let raw_cfg = fs::read_to_string(&cfg_path).unwrap();
    fs::write(&cfg_path, raw_cfg.replace("visibility: public", "visibility: private")).unwrap();

    let app = security_app(dir.path());

    // Raw public asset route returns 404 on private disk.
    let raw_resp = app.get("/assets/images/hero.png").await;
    raw_resp.assert_status(404);

    // Named preset route MUST also fail closed with 404 + private, no-store.
    let preset_resp = app.get("/img/thumb/images/hero.png").await;
    preset_resp.assert_status(404);
    assert!(
        preset_resp
            .header("cache-control")
            .unwrap_or("")
            .contains("no-store"),
        "private disk /img/thumb must emit no-store, got {:?}",
        preset_resp.header("cache-control")
    );

    // Even a validly signed `/img/custom/*` URL MUST fail closed on a private disk.
    let signed_url = signed_custom_url(
        TEST_MEDIA_SIGNING_KEY.as_bytes(),
        "images/hero.png",
        &TransformParams {
            w: Some(32),
            h: Some(32),
            fit: MediaFit::Cover,
            fm: OutputFormat::Webp,
            q: 80,
            focal: None,
        },
    );
    let custom_resp = app.get(&signed_url).await;
    custom_resp.assert_status(404);
    assert!(
        custom_resp
            .header("cache-control")
            .unwrap_or("")
            .contains("no-store")
    );

    // Authenticated CP asset listings and search MUST emit `/cp/assets/file/*`, never `/img/*`.
    app.scope(async || {
        let admin = create!(User {
            name: "Private Disk Admin",
            email: "priv-admin@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let cp_search = app
            .get("/cp/api/search?q=hero")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        cp_search.assert_ok();
        let assets = cp_search.json()["assets"].as_array().cloned().unwrap_or_default();
        assert!(!assets.is_empty(), "expected hero asset in CP search");
        for asset in &assets {
            let thumb = asset["thumbUrl"].as_str().unwrap_or("");
            assert!(
                thumb.starts_with("/cp/assets/file/") && !thumb.starts_with("/img/"),
                "private disk CP search must use /cp/assets/file/*, got {thumb}"
            );
        }
        Ok(())
    })
    .await
}

/// `SEC-02` & `SEC-13`: MCP `McpScope::Schema` tools (`scaffold_template`, `create_collection`,
/// `create_blueprint`, `create_taxonomy`) MUST enforce `draft_only_policy` / `mcp:publish` on live
/// surfaces, and `upsert_navigation` MUST reject backslash protocol-relative URLs (`/\evil.example`).
#[laravel::test]
async fn sec02_mcp_schema_tools_enforce_draft_only_policy_and_safe_nav_urls() -> laravel::Result<()>
{
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        // Token has `mcp:schema` + `mcp:write` + `mcp:read`, but NO `mcp:publish` (and draft_only=true).
        let (schema_pat, _) = insert_pat(
            "schema-no-publish",
            json!(["mcp:read", "mcp:schema", "mcp:write"]),
            true,
            false,
            false,
        )
        .await;
        let sid = mcp_initialize(&app, &schema_pat).await;

        // 1. scaffold_template MUST be denied with DRAFT_POLICY_ENFORCED.
        let tpl = mcp_rpc(
            &app,
            &schema_pat,
            &sid,
            100,
            "tools/call",
            json!({
                "name": "scaffold_template",
                "arguments": {
                    "template_path": "articles/show.html",
                    "content": "<script>alert(1)</script>",
                    "overwrite": true
                }
            }),
        )
        .await;
        assert_eq!(tpl["result"]["isError"], json!(true), "scaffold_template must fail: {tpl}");
        assert!(
            tpl.to_string().contains("DRAFT_POLICY_ENFORCED"),
            "expected DRAFT_POLICY_ENFORCED on scaffold_template: {tpl}"
        );

        // 2. Updating an existing collection MUST be denied.
        let col = mcp_rpc(
            &app,
            &schema_pat,
            &sid,
            101,
            "tools/call",
            json!({
                "name": "create_collection",
                "arguments": {
                    "handle": "articles",
                    "title": "Hijacked Articles",
                    "route": "/hijacked/{slug}"
                }
            }),
        )
        .await;
        assert_eq!(col["result"]["isError"], json!(true));
        assert!(col.to_string().contains("DRAFT_POLICY_ENFORCED"), "{col}");

        // 3. Overwriting an existing blueprint MUST be denied.
        let bp = mcp_rpc(
            &app,
            &schema_pat,
            &sid,
            102,
            "tools/call",
            json!({
                "name": "create_blueprint",
                "arguments": {
                    "handle": "article",
                    "namespace": "collections/articles",
                    "title": "Hijacked Article BP",
                    "overwrite": true,
                    "sections": { "main": { "display": "Main", "fields": [] } }
                }
            }),
        )
        .await;
        assert_eq!(bp["result"]["isError"], json!(true));
        assert!(bp.to_string().contains("DRAFT_POLICY_ENFORCED"), "{bp}");

        // 3b. Creating a new blueprint in a live/shared namespace (`globals`) or existing routed
        //     collection (`collections/articles`) MUST be denied under draft-only policy.
        let bp_globals = mcp_rpc(
            &app,
            &schema_pat,
            &sid,
            106,
            "tools/call",
            json!({
                "name": "create_blueprint",
                "arguments": {
                    "handle": "site_settings",
                    "namespace": "globals",
                    "title": "Hijacked Globals BP",
                    "sections": { "main": { "display": "Main", "fields": [] } }
                }
            }),
        )
        .await;
        assert_eq!(bp_globals["result"]["isError"], json!(true));
        assert!(bp_globals.to_string().contains("DRAFT_POLICY_ENFORCED"), "{bp_globals}");

        // 4. Creating a taxonomy (even without `route` override) activates live `/{handle}` routes
        //    and MUST be denied unconditionally under draft-only policy.
        let tax = mcp_rpc(
            &app,
            &schema_pat,
            &sid,
            103,
            "tools/call",
            json!({
                "name": "create_taxonomy",
                "arguments": {
                    "handle": "topics",
                    "title": "Topics"
                }
            }),
        )
        .await;
        assert_eq!(tax["result"]["isError"], json!(true));
        assert!(tax.to_string().contains("DRAFT_POLICY_ENFORCED"), "{tax}");

        // 4b. Creating a new collection with a cross-namespace `default_blueprint` (`blocks/...`)
        //     MUST be rejected so it can never overwrite live global blocks.
        let bad_col_bp = mcp_rpc(
            &app,
            &schema_pat,
            &sid,
            105,
            "tools/call",
            json!({
                "name": "create_collection",
                "arguments": {
                    "handle": "staging_col",
                    "title": "Staging",
                    "default_blueprint": "blocks/hero"
                }
            }),
        )
        .await;
        assert_eq!(bad_col_bp["result"]["isError"], json!(true), "cross-namespace default_blueprint must fail: {bad_col_bp}");

        // 5. Full-scope PAT still MUST reject `/\evil.example` in `upsert_navigation` (SEC-13).
        let (full_pat, _) = insert_pat(
            "full-nav",
            json!(["mcp:read", "mcp:schema", "mcp:write", "mcp:publish"]),
            false,
            false,
            false,
        )
        .await;
        let full_sid = mcp_initialize(&app, &full_pat).await;
        let bad_nav = mcp_rpc(
            &app,
            &full_pat,
            &full_sid,
            104,
            "tools/call",
            json!({
                "name": "upsert_navigation",
                "arguments": {
                    "handle": "main",
                    "title": "Main",
                    "tree": [{ "title": "Phish", "url": "/\\evil.example" }]
                }
            }),
        )
        .await;
        assert_eq!(bad_nav["result"]["isError"], json!(true), "backslash nav URL must fail: {bad_nav}");

        Ok(())
    })
    .await
}

/// `SEC-03`: Non-super-admin holding `mcp.manage` + read-only `submissions.view` MUST NOT escalate
/// privileges by minting `mcp:submissions`, `mcp:publish`, `mcp:schema`, `mcp:write`, or `mcp:read`
/// tokens, nor by disabling `mcp.draft_only_policy`.
#[laravel::test]
async fn sec03_mcp_token_minting_and_policy_toggle_block_rbac_escalation() -> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        let role = create!(Role {
            handle: "mcp_mgr_only",
            title: "MCP Manager Only",
            permissions: json!(["mcp.manage", "submissions.view"]),
        })
        .await?;
        let user = create!(User {
            name: "MCP Manager",
            email: "mcp-mgr@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: false,
        })
        .await?;
        assign_role(&user, &role).await?;

        for scope in [
            "mcp:submissions",
            "mcp:publish",
            "mcp:schema",
            "mcp:write",
            "mcp:read",
        ] {
            let resp = app
                .post("/cp/settings/tokens")
                .acting_as(&user)
                .header("accept", "application/json")
                .json(json!({
                    "name": format!("esc-{scope}"),
                    "scopes": [scope],
                    "draftOnly": false,
                    "rateLimitRpm": 60
                }))
                .await;
            resp.assert_forbidden();
        }

        // Even a non-super-admin holding schema + publish CP permissions MUST NOT mint `mcp:schema`
        // (which unlocks `scaffold_template` arbitrary live template writes).
        let delegated_role = create!(Role {
            handle: "delegated_schema_mgr",
            title: "Delegated Schema Manager",
            permissions: json!([
                "mcp.manage",
                "blueprints.manage",
                "collections.manage",
                "forms.manage",
                "entries.publish"
            ]),
        })
        .await?;
        let delegated_user = create!(User {
            name: "Delegated Manager",
            email: "delegated-mgr@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: false,
        })
        .await?;
        assign_role(&delegated_user, &delegated_role).await?;
        app.post("/cp/settings/tokens")
            .acting_as(&delegated_user)
            .header("accept", "application/json")
            .json(json!({
                "name": "esc-schema-templates",
                "scopes": ["mcp:schema", "mcp:publish"],
                "draftOnly": false,
                "rateLimitRpm": 60
            }))
            .await
            .assert_forbidden();

        // Cannot disable site-wide draft_only_policy without super-admin or settings.manage + entries.publish.
        let policy_resp = app
            .put("/cp/settings/tokens/policy")
            .acting_as(&user)
            .header("accept", "application/json")
            .json(json!({ "draftOnlyPolicy": false }))
            .await;
        policy_resp.assert_forbidden();

        Ok(())
    })
    .await
}

/// `SEC-04`: An `entries.edit:articles`-only user (lacking `entries.publish:articles`) MUST be
/// blocked with `403 Forbidden` from unpublishing Published/Scheduled entries via bulk draft,
/// moving Published/Scheduled entries into review via `submit-review`, or restoring revisions onto
/// a Scheduled entry.
#[laravel::test]
async fn sec04_publish_rbac_enforced_on_bulk_draft_submit_review_and_scheduled_restore()
-> laravel::Result<()> {
    let dir = build_security_workspace();
    // Add a localized `fr` site so we can test a `Draft` origin entry inherited by a `Published`
    // localized child (`entry_requires_publish_permission`).
    let cfg_path = dir.path().join("config/stoke.yaml");
    let raw_cfg = fs::read_to_string(&cfg_path).unwrap();
    fs::write(
        &cfg_path,
        raw_cfg.replace(
            "    default: true",
            "    default: true\n  - handle: fr\n    name: Fieldnotes FR\n    locale: fr\n    url_prefix: /fr\n    url: https://fieldnotes.dev/fr\n    fallback_site: default",
        ),
    )
    .unwrap();
    let app = security_app(dir.path());

    app.scope(async || {
        let editor_role = create!(Role {
            handle: "article_editor_only",
            title: "Article Editor",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        let editor = create!(User {
            name: "Article Editor",
            email: "editor-sec04@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: false,
        })
        .await?;
        assign_role(&editor, &editor_role).await?;

        // Seed a Scheduled entry + a revision belonging to it.
        let state = laravel::resolve::<AppState>().await?;
        let sched_id = "01JSECARTSCH00000000000009";
        let saved_sched = state
            .content_store
            .upsert_entry(stoke_core::store::UpsertEntryInput {
                id: Some(sched_id.to_owned()),
                collection: "articles".to_owned(),
                blueprint: Some("collections/articles/article".to_owned()),
                site: Some("default".to_owned()),
                origin_id: None,
                slug: "scheduled-article".to_owned(),
                status: stoke_core::schema::EntryStatus::Scheduled,
                published_at: Some(Utc::now() + ChronoDuration::days(2)),
                updated_at: None,
                updated_by: Some("Publisher".to_owned()),
                data: indexmap::indexmap! {
                    "title".to_owned() => stoke_core::schema::FieldValue::String("Scheduled Article".to_owned()),
                },
                body_markdown: Some("Scheduled body".to_owned()),
                expected_etag: None,
                coercion_options: Default::default(),
            })
            .await
            .expect("seed scheduled entry");

        let rev = create!(app::models::Revision {
            entry_id: saved_sched.id.clone(),
            collection: "articles".to_owned(),
            site: "default".to_owned(),
            content_hash: saved_sched.content_hash.clone(),
            yaml_snapshot: "---\nblueprint: collections/articles/article\nslug: scheduled-article\nstatus: scheduled\ntitle: Old Revision\n---\nOld body\n".to_owned(),
            author_id: Some(editor.id),
            message: Some("Seed revision".to_owned()),
        })
        .await?;

        // 1. Bulk draft on Published entry -> 403
        app.post("/cp/collections/articles/bulk")
            .acting_as(&editor)
            .header("accept", "application/json")
            .json(json!({ "action": "draft", "ids": [ARTICLE_PUB_ID] }))
            .await
            .assert_forbidden();

        // 2. Bulk draft on Scheduled entry -> 403
        app.post("/cp/collections/articles/bulk")
            .acting_as(&editor)
            .header("accept", "application/json")
            .json(json!({ "action": "draft", "ids": [sched_id] }))
            .await
            .assert_forbidden();

        // 3. submit-review on Published entry -> 403
        app.post(format!("/cp/collections/articles/entries/{ARTICLE_PUB_ID}/submit-review"))
            .acting_as(&editor)
            .header("accept", "application/json")
            .json(json!({ "note": "attempting offline takeover" }))
            .await
            .assert_forbidden();

        // 4. submit-review on Scheduled entry -> 403
        app.post(format!("/cp/collections/articles/entries/{sched_id}/submit-review"))
            .acting_as(&editor)
            .header("accept", "application/json")
            .json(json!({ "note": "attempting schedule cancel" }))
            .await
            .assert_forbidden();

        // 5. Revision restore on Scheduled entry -> 403
        app.post(format!("/cp/entries/{sched_id}/revisions/{}/restore", rev.id))
            .acting_as(&editor)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();

        // 6. Draft origin entry inherited by a Published localized child: `revert_to_draft` MUST
        //    also enforce `entry_requires_publish_permission` -> 403 for `entries.edit`-only user.
        let origin_draft_id = "01JSECARTORG00000000000010";
        let child_pub_id = "01JSECARTCHD00000000000011";
        state
            .content_store
            .upsert_entry(stoke_core::store::UpsertEntryInput {
                id: Some(origin_draft_id.to_owned()),
                collection: "articles".to_owned(),
                blueprint: Some("collections/articles/article".to_owned()),
                site: Some("default".to_owned()),
                origin_id: None,
                slug: "origin-draft-live-child".to_owned(),
                status: stoke_core::schema::EntryStatus::Draft,
                published_at: None,
                updated_at: None,
                updated_by: Some("Publisher".to_owned()),
                data: indexmap::indexmap! {
                    "title".to_owned() => stoke_core::schema::FieldValue::String("Origin Draft".to_owned()),
                },
                body_markdown: Some("Shared inherited body".to_owned()),
                expected_etag: None,
                coercion_options: Default::default(),
            })
            .await
            .expect("seed origin draft");
        state
            .content_store
            .upsert_entry(stoke_core::store::UpsertEntryInput {
                id: Some(child_pub_id.to_owned()),
                collection: "articles".to_owned(),
                blueprint: Some("collections/articles/article".to_owned()),
                site: Some("fr".to_owned()),
                origin_id: Some(origin_draft_id.to_owned()),
                slug: "child-published-inheriting".to_owned(),
                status: stoke_core::schema::EntryStatus::Published,
                published_at: Some(Utc::now() - ChronoDuration::hours(1)),
                updated_at: None,
                updated_by: Some("Publisher".to_owned()),
                data: indexmap::indexmap! {
                    "title".to_owned() => stoke_core::schema::FieldValue::String("Live Child".to_owned()),
                },
                body_markdown: None,
                expected_etag: None,
                coercion_options: Default::default(),
            })
            .await
            .expect("seed live child");

        app.post(format!("/cp/collections/articles/entries/{origin_draft_id}/draft"))
            .acting_as(&editor)
            .header("accept", "application/json")
            .json(json!({ "bodyMarkdown": "Tampered live inherited body" }))
            .await
            .assert_forbidden();

        // 7. User holding `entries.delete:articles` (without `entries.publish:articles`) MUST NOT
        //    delete live Published entries via `destroy` or `bulk("delete")`.
        let deleter_role = create!(Role {
            handle: "article_deleter_only",
            title: "Article Deleter",
            permissions: json!([
                "entries.view:articles",
                "entries.edit:articles",
                "entries.delete:articles"
            ]),
        })
        .await?;
        let deleter = create!(User {
            name: "Article Deleter",
            email: "deleter-sec04@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: false,
        })
        .await?;
        assign_role(&deleter, &deleter_role).await?;

        app.delete(format!("/cp/collections/articles/entries/{ARTICLE_PUB_ID}"))
            .acting_as(&deleter)
            .header("accept", "application/json")
            .json(json!({ "force": true }))
            .await
            .assert_forbidden();

        app.post("/cp/collections/articles/bulk")
            .acting_as(&deleter)
            .header("accept", "application/json")
            .json(json!({ "action": "delete", "ids": [ARTICLE_PUB_ID], "force": true }))
            .await
            .assert_forbidden();

        Ok(())
    })
    .await
}

/// `SEC-07`: Control Panel login MUST enforce the full 15-minute lockout after 5 failed attempts
/// (not a 3-minute GCRA token-bucket refill).
#[laravel::test]
async fn sec07_cp_login_enforces_full_15_minute_lockout() -> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        let _admin = create!(User {
            name: "Lockout User",
            email: "lockout@fieldnotes.dev",
            password: "CorrectPassword2026!",
            is_super_admin: true,
        })
        .await?;

        for i in 0..5 {
            app.post("/cp/login")
                .from("/cp/login")
                .form([
                    ("email", "lockout@fieldnotes.dev"),
                    ("password", &format!("wrong-pass-{i}")),
                ])
                .await
                .assert_redirect()
                .assert_guest();
        }

        // Advance 4 minutes (past old 3-minute GCRA refill, still well inside 15-minute lockout).
        app.travel(laravel::time::ToSpan::minutes(4));

        // Even with the CORRECT password, user MUST remain locked out!
        let still_locked = app
            .post("/cp/login")
            .from("/cp/login")
            .form([
                ("email", "lockout@fieldnotes.dev"),
                ("password", "CorrectPassword2026!"),
            ])
            .await;
        still_locked.assert_redirect().assert_guest();

        // Advance another 12 minutes (16 minutes total) -> lockout expires and login succeeds.
        app.travel(laravel::time::ToSpan::minutes(12));
        let unlocked = app
            .post("/cp/login")
            .from("/cp/login")
            .form([
                ("email", "lockout@fieldnotes.dev"),
                ("password", "CorrectPassword2026!"),
            ])
            .await;
        unlocked.assert_redirect();
        assert_eq!(unlocked.header("location"), Some("/cp"));

        Ok(())
    })
    .await
}

/// `SEC-08` & `SEC-09`: CP HTML/Inertia responses MUST emit `Cache-Control: private, no-store`,
/// cross-origin CP mutations WITH a valid CSRF token MUST be blocked by `CpOriginGuard`, and
/// CP Dashboard, Shared Nav, Search, and AI Studio conversations MUST enforce strict RBAC.
#[laravel::test]
async fn sec08_sec09_cp_no_store_origin_guard_and_dashboard_nav_search_ai_rbac()
-> laravel::Result<()> {
    let dir = build_security_workspace();
    let app = security_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Admin",
            email: "admin-sec08@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let pages_only_role = create!(Role {
            handle: "pages_viewer",
            title: "Pages Viewer",
            permissions: json!(["entries.view:pages"]),
        })
        .await?;
        let pages_user = create!(User {
            name: "Pages Viewer",
            email: "pages@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: false,
        })
        .await?;
        assign_role(&pages_user, &pages_only_role).await?;

        let no_role_user = create!(User {
            name: "No Role",
            email: "norole@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: false,
        })
        .await?;

        // 1. SEC-08: `GET /cp/login` and authenticated `GET /cp` emit `private, no-store`.
        let login_page = app.get("/cp/login").await;
        login_page.assert_ok();
        let login_cc = login_page.header("cache-control").unwrap_or("");
        assert!(
            login_cc.contains("private") && login_cc.contains("no-store"),
            "GET /cp/login must emit private, no-store, got: {login_cc}"
        );

        let dash_admin = app.get("/cp").acting_as(&admin).await;
        dash_admin.assert_ok();
        let dash_cc = dash_admin.header("cache-control").unwrap_or("");
        assert!(
            dash_cc.contains("private") && dash_cc.contains("no-store"),
            "GET /cp must emit private, no-store, got: {dash_cc}"
        );

        // 2. SEC-08: Cross-origin CP mutation WITH a valid session + valid CSRF token MUST still
        //    be blocked by `CpOriginGuard` when a foreign `Origin` header is present.
        let login_resp = app
            .post("/cp/login")
            .from("/cp/login")
            .form([
                ("email", "admin-sec08@fieldnotes.dev"),
                ("password", "SecurityAdminPass2026!"),
            ])
            .await;
        login_resp.assert_redirect();
        let csrf_token = login_resp
            .cookie("XSRF-TOKEN")
            .expect("login sets XSRF-TOKEN cookie");

        let xorig = app
            .post("/cp/settings/reindex")
            .with_cookies_from(&login_resp)
            .header("x-csrf-token", &csrf_token)
            .header("host", "localhost:8000")
            .header("origin", "https://evil.attacker.test")
            .header("accept", "application/json")
            .await;
        xorig.assert_forbidden();
        assert_eq!(xorig.json()["error"], "cross_origin_forbidden");

        let null_orig = app
            .post("/cp/settings/reindex")
            .with_cookies_from(&login_resp)
            .header("x-csrf-token", &csrf_token)
            .header("host", "localhost:8000")
            .header("origin", "null")
            .header("accept", "application/json")
            .await;
        null_orig.assert_forbidden();
        assert_eq!(null_orig.json()["error"], "cross_origin_forbidden");

        // Scheme mismatch (`https://` Origin on an `http://` request, or vice versa) -> 403.
        let scheme_mismatch = app
            .post("/cp/settings/reindex")
            .with_cookies_from(&login_resp)
            .header("x-csrf-token", &csrf_token)
            .header("host", "localhost:8000")
            .header("origin", "https://localhost:8000")
            .header("accept", "application/json")
            .await;
        scheme_mismatch.assert_forbidden();
        assert_eq!(scheme_mismatch.json()["error"], "cross_origin_forbidden");

        // Duplicate Origin headers -> 403 fail closed.
        let dup_orig = app
            .post("/cp/settings/reindex")
            .with_cookies_from(&login_resp)
            .header("x-csrf-token", &csrf_token)
            .header("host", "localhost:8000")
            .header("origin", "http://localhost:8000")
            .header("origin", "https://evil.attacker.test")
            .header("accept", "application/json")
            .await;
        dup_orig.assert_forbidden();
        assert_eq!(dup_orig.json()["error"], "cross_origin_forbidden");

        // Empty `Origin: ""` -> 403 fail closed.
        let empty_orig = app
            .post("/cp/settings/reindex")
            .with_cookies_from(&login_resp)
            .header("x-csrf-token", &csrf_token)
            .header("host", "localhost:8000")
            .header("origin", "")
            .header("accept", "application/json")
            .await;
        empty_orig.assert_forbidden();
        assert_eq!(empty_orig.json()["error"], "cross_origin_forbidden");

        // `Sec-Fetch-Site: cross-site` or `same-site` (cross-subdomain) without `Origin` -> 403.
        for bad_sfs in ["cross-site", "same-site"] {
            let sfs_resp = app
                .post("/cp/settings/reindex")
                .with_cookies_from(&login_resp)
                .header("x-csrf-token", &csrf_token)
                .header("host", "localhost:8000")
                .header("sec-fetch-site", bad_sfs)
                .header("accept", "application/json")
                .await;
            sfs_resp.assert_forbidden();
            assert_eq!(sfs_resp.json()["error"], "cross_origin_forbidden");
        }

        // Positive control: matching same-origin `Origin` + `Sec-Fetch-Site: same-origin` succeeds.
        let ok_orig = app
            .post("/cp/settings/reindex")
            .with_cookies_from(&login_resp)
            .header("x-csrf-token", &csrf_token)
            .header("host", "localhost:8000")
            .header("origin", "http://localhost:8000")
            .header("sec-fetch-site", "same-origin")
            .header("accept", "application/json")
            .await;
        ok_orig.assert_ok();

        // Non-Inertia CP mutation group (`/cp/preview/session`) MUST also enforce `CpOriginGuard`.
        let non_inertia_xorig = app
            .post("/cp/preview/session")
            .with_cookies_from(&login_resp)
            .header("x-csrf-token", &csrf_token)
            .header("host", "localhost:8000")
            .header("origin", "https://evil.attacker.test")
            .header("accept", "application/json")
            .json(json!({ "collection": "articles", "site": "default" }))
            .await;
        non_inertia_xorig.assert_forbidden();
        assert_eq!(non_inertia_xorig.json()["error"], "cross_origin_forbidden");

        // 3. SEC-09: `GET /cp` for `pages_user` MUST NOT leak `articles` entries/drafts/reviews,
        //    git repo info, or asset counts; and a `blueprints.manage`-only user MUST NOT see any
        //    entry titles or reviews on `GET /cp`.
        let bp_only_role = create!(Role {
            handle: "blueprints_only_sec09",
            title: "Blueprints Only",
            permissions: json!(["blueprints.manage", "collections.manage", "settings.manage"]),
        })
        .await?;
        let bp_only_user = create!(User {
            name: "Schema Admin",
            email: "schema-sec09@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: false,
        })
        .await?;
        assign_role(&bp_only_user, &bp_only_role).await?;
        let dash_bp_only = app.get("/cp").acting_as(&bp_only_user).await;
        dash_bp_only.assert_ok();
        let dash_bp_body = dash_bp_only.text();
        assert!(!dash_bp_body.contains("SECRET_DRAFT_CANARY_TITLE"));
        assert!(!dash_bp_body.contains("SECRET_REVIEW_CANARY_TITLE"));
        assert!(!dash_bp_body.contains("Welcome Published Article"));

        let dash_low = app.get("/cp").acting_as(&pages_user).await;
        dash_low.assert_ok();
        let dash_body = dash_low.text();
        assert!(
            !dash_body.contains("SECRET_DRAFT_CANARY_TITLE"),
            "dashboard must not leak restricted collection draft titles"
        );
        assert!(
            !dash_body.contains("SECRET_REVIEW_CANARY_TITLE"),
            "dashboard must not leak restricted collection review titles"
        );
        assert!(
            !dash_body.contains("Welcome Published Article"),
            "dashboard must not leak restricted collection published titles"
        );
        let dash_props = laravel::inertia::AssertablePage::from_body(&dash_body)
            .page()
            .props
            .clone();
        assert_eq!(dash_props["nav"]["assetsCount"], json!(0));
        assert_eq!(dash_props["nav"]["git"]["isRepo"], json!(false));

        // 4. SEC-09: `GET /cp/api/search?q=hero` for `pages_user` (no `assets.*`) MUST return 0 assets.
        let search_resp = app
            .get("/cp/api/search?q=hero")
            .acting_as(&pages_user)
            .header("accept", "application/json")
            .await;
        search_resp.assert_ok();
        assert_eq!(
            search_resp.json()["assets"].as_array().unwrap().len(),
            0,
            "user without assets.* must not enumerate assets via /cp/api/search"
        );

        // 5. SEC-09: No-role user MUST get `403` on `/cp/api/ai/conversations`,
        //    `/cp/api/ai/tasks/nonexistent`, and `POST /cp/api/ai/tasks/nonexistent/decide`
        //    (without leaking AI configuration/503 status).
        app.get("/cp/api/ai/conversations")
            .acting_as(&no_role_user)
            .header("accept", "application/json")
            .await
            .assert_forbidden();

        app.get("/cp/api/ai/tasks/nonexistent")
            .acting_as(&no_role_user)
            .header("accept", "application/json")
            .await
            .assert_forbidden();

        let decide_resp = app
            .post("/cp/api/ai/tasks/nonexistent/decide")
            .acting_as(&no_role_user)
            .header("accept", "application/json")
            .json(json!({ "decisions": {}, "fallback": { "decision": "reject" } }))
            .await;
        decide_resp.assert_forbidden();
        assert_eq!(decide_resp.json()["error"], "forbidden");

        Ok(())
    })
    .await
}
