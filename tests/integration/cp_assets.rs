//! Control Panel Asset Manager, Upload Validation, Focal Point Metadata, Backlink Guard &
//! `/img/thumb/...` Transform Integration Tests (`T4.10`).

use std::fs;

use app::models::{Role, User};
use laravel::Application;
use laravel::db;
use laravel::http::Method;
use laravel::http::client::Attachment;
use laravel::inertia::AssertablePage;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use tempfile::TempDir;

const ARTICLE_ID: &str = "01JAST00000000000000000001";

/// Pure-Rust valid RGB PNG builder (matches `src/http/handlers/media.rs`).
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

/// Minimal header-only PNG claiming massive dimensions (for decompression-bomb rejection test).
fn build_oversized_header_png(width: u32, height: u32) -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_png_chunk(&mut png, b"IHDR", &ihdr);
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

fn build_assets_workspace(allow_svg: bool) -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("blueprints/globals")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles")).unwrap();
    fs::create_dir_all(root.join("content/globals")).unwrap();
    fs::create_dir_all(root.join("content/trees/navigations")).unwrap();
    fs::create_dir_all(root.join("storage/app/public/assets")).unwrap();
    fs::create_dir_all(root.join("templates")).unwrap();

    let svg_line = if allow_svg {
        "    - image/svg+xml\n"
    } else {
        ""
    };

    fs::write(
        root.join("config/stoke.yaml"),
        format!(
            r##"
brand:
  name: Stoke
  accent_hex: "#1B1B1F"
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
  max_width: 4096
  max_height: 4096
  max_upload_bytes: 5242880
  allowed_mime_types:
    - image/png
    - image/jpeg
    - image/webp
    - application/pdf
{svg_line}  presets:
    thumb:
      width: 320
      height: 320
      fit: cover
      quality: 80
      format: webp
    hero:
      width: 1920
      height: 1080
      fit: cover
      quality: 85
      format: webp
"##
        ),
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
      - handle: cover
        display: Cover
        type: asset
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        r#"
title: Articles
route: /articles/{slug}
default_blueprint: collections/articles/article
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/hello-assets.md"),
        format!(
            r#"---
id: {ARTICLE_ID}
blueprint: collections/articles/article
slug: hello-assets
status: published
updated_at: 2026-12-18T10:00:00Z
title: Hello Assets
cover: images/2026/studio-desk.png
---
"#
        ),
    )
    .unwrap();

    dir
}

fn app_for_workspace(dir: &TempDir) -> Application {
    app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .refresh_database()
        .create()
}

async fn create_admin() -> laravel::Result<User> {
    create!(User {
        name: "Theo Brennan",
        email: "theo@fieldnotes.dev",
        password: "AdminPassword2026!",
        is_super_admin: true,
    })
    .await
}

async fn create_user_with_perms(
    name: &str,
    email: &str,
    role_handle: &str,
    perms: Value,
) -> laravel::Result<User> {
    let user = create!(User {
        name: name,
        email: email,
        password: "EditorPassword2026!",
        is_super_admin: false,
    })
    .await?;
    let role = create!(Role {
        handle: role_handle,
        title: role_handle,
        permissions: perms,
    })
    .await?;
    let uid = user.id;
    let rid = role.id;
    db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
        .insert()
        .await?;
    Ok(user)
}

#[tokio::test]
async fn upload_png_edit_focal_and_alt_writes_sidecar_and_renders_thumb_and_enforces_backlinks()
-> laravel::Result<()> {
    let dir = build_assets_workspace(true);
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;

        // 1. Create folder `images/2026` via POST /cp/assets/folders
        let folder_resp = app
            .post("/cp/assets/folders")
            .header("Accept", "application/json")
            .json(json!({ "name": "images" }))
            .acting_as(&admin)
            .await;
        folder_resp.assert_status(201);
        let folder_body: Value = folder_resp.json();
        assert_eq!(folder_body["path"], "images");
        assert_eq!(folder_body["name"], "images");

        let sub_resp = app
            .post("/cp/assets/folders")
            .header("Accept", "application/json")
            .json(json!({ "parent": "images", "name": "2026" }))
            .acting_as(&admin)
            .await;
        sub_resp.assert_status(201);

        // 2. Upload valid 160x100 PNG via multipart POST /cp/assets/upload
        let png = build_solid_png(160, 100, [200, 78, 29]);
        let upload_resp = app
            .post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(png, "studio-desk.png").mime("image/png"),
            )
            .form([("folder", "images/2026")])
            .acting_as(&admin)
            .await;
        upload_resp.assert_status(201);
        let uploaded: Value = upload_resp.json();
        assert_eq!(uploaded["ok"], true);
        assert_eq!(uploaded["path"], "images/2026/studio-desk.png");
        assert!(
            uploaded["url"]
                .as_str()
                .unwrap_or_default()
                .starts_with("/img/custom/images/2026/studio-desk.png?")
        );
        assert_eq!(
            uploaded["thumbUrl"],
            "/img/thumb/images/2026/studio-desk.png"
        );
        assert_eq!(uploaded["asset"]["width"], 160);
        assert_eq!(uploaded["asset"]["height"], 100);
        assert_eq!(uploaded["asset"]["missingAlt"], true);
        assert_eq!(uploaded["asset"]["backlinkCount"], 1);

        // 3. Edit focal point + alt + caption + credit via PUT /cp/assets/meta (clamped 0..=100)
        let meta_resp = app
            .put("/cp/assets/meta")
            .header("Accept", "application/json")
            .json(json!({
                "path": "images/2026/studio-desk.png",
                "alt": "Warm studio desk bathed in morning light",
                "caption": "Fieldnotes studio, Lisbon",
                "credit": "Photo: Mei Lin Wong",
                "focalPoint": { "x": 25.0, "y": 140.0 }
            }))
            .acting_as(&admin)
            .await;
        meta_resp.assert_ok();
        let meta_body: Value = meta_resp.json();
        assert_eq!(meta_body["ok"], true);
        assert_eq!(
            meta_body["asset"]["alt"],
            "Warm studio desk bathed in morning light"
        );
        assert_eq!(meta_body["asset"]["caption"], "Fieldnotes studio, Lisbon");
        assert_eq!(meta_body["asset"]["credit"], "Photo: Mei Lin Wong");
        assert_eq!(meta_body["asset"]["focalPoint"]["x"], 25.0);
        assert_eq!(meta_body["asset"]["focalPoint"]["y"], 100.0);
        assert_eq!(meta_body["asset"]["missingAlt"], false);

        // Verify deterministic `.meta/studio-desk.png.yaml` sidecar on disk
        let sidecar_path = dir
            .path()
            .join("storage/app/public/assets/images/2026/.meta/studio-desk.png.yaml");
        let sidecar_yaml = fs::read_to_string(&sidecar_path).expect("sidecar written");
        assert!(sidecar_yaml.contains("alt: Warm studio desk bathed in morning light"));
        assert!(sidecar_yaml.contains("caption: Fieldnotes studio, Lisbon"));
        assert!(sidecar_yaml.contains("credit: \"Photo: Mei Lin Wong\"") || sidecar_yaml.contains("credit: Photo: Mei Lin Wong"));
        assert!(sidecar_yaml.contains("width: 160"));
        assert!(sidecar_yaml.contains("height: 100"));
        assert!(sidecar_yaml.contains("mime_type: image/png"));
        let parsed = stoke_media::parse_sidecar_yaml(&sidecar_yaml).expect("valid sidecar YAML");
        assert_eq!(parsed.focal_point, [0.25, 1.0]);

        // 4. Render `/img/thumb/images/2026/studio-desk.png` directly (WebP transform)
        let thumb_resp = app.get("/img/thumb/images/2026/studio-desk.png").await;
        thumb_resp.assert_ok();
        assert_eq!(thumb_resp.header("content-type"), Some("image/webp"));

        // 5. GET /cp/assets returns Inertia `Assets/Index` AND JSON picker mode with filters
        let page_resp = app
            .get("/cp/assets?folder=images/2026")
            .acting_as(&admin)
            .await;
        page_resp.assert_ok();
        let inertia_page = AssertablePage::from_body(&page_resp.text());
        assert_eq!(inertia_page.page().component, "Assets/Index");
        inertia_page
            .has_count("assets", 1)
            .equals("assets.0.path", "images/2026/studio-desk.png")
            .equals("assets.0.backlinkCount", 1);

        let json_list = app
            .get("/cp/assets?q=morning&mime=images")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        json_list.assert_ok();
        let list_body: Value = json_list.json();
        assert_eq!(list_body["assets"].as_array().unwrap().len(), 1);
        assert_eq!(list_body["folders"].as_array().unwrap().len(), 1);

        // 6. DELETE /cp/assets without `force: true` is blocked with 409 because article references it
        let blocked_del = app
            .delete("/cp/assets")
            .header("Accept", "application/json")
            .json(json!({ "path": "images/2026/studio-desk.png" }))
            .acting_as(&admin)
            .await;
        blocked_del.assert_status(409);
        let blocked_body: Value = blocked_del.json();
        assert_eq!(blocked_body["error"], "asset_referenced");
        assert_eq!(blocked_body["backlinkCount"], 1);
        assert!(
            dir.path()
                .join("storage/app/public/assets/images/2026/studio-desk.png")
                .is_file()
        );

        // 7. DELETE /cp/assets with `force: true` removes both asset and sidecar
        let forced_del = app
            .delete("/cp/assets")
            .header("Accept", "application/json")
            .json(json!({ "path": "images/2026/studio-desk.png", "force": true }))
            .acting_as(&admin)
            .await;
        forced_del.assert_ok();
        assert!(
            !dir.path()
                .join("storage/app/public/assets/images/2026/studio-desk.png")
                .exists()
        );
        assert!(!sidecar_path.exists());

        Ok(())
    })
    .await
}

#[tokio::test]
async fn asset_security_enforces_rbac_traversal_mime_spoof_pixel_cap_and_svg_sanitization()
-> laravel::Result<()> {
    let dir = build_assets_workspace(true);
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;
        let viewer = create_user_with_perms(
            "Viewer User",
            "viewer@fieldnotes.dev",
            "asset-viewer",
            json!(["assets.view"]),
        )
        .await?;
        let outsider = create_user_with_perms(
            "No Asset Access",
            "outsider@fieldnotes.dev",
            "no-assets",
            json!(["entries.view:articles"]),
        )
        .await?;

        // 1. Unauthenticated JSON caller receives 401
        app.get("/cp/assets")
            .header("Accept", "application/json")
            .await
            .assert_status(401);

        // 2. Outsider without assets.* receives 403 on GET /cp/assets
        app.get("/cp/assets")
            .header("Accept", "application/json")
            .acting_as(&outsider)
            .await
            .assert_status(403);

        // 3. Viewer can GET /cp/assets, but receives 403 on upload / meta / delete
        app.get("/cp/assets")
            .header("Accept", "application/json")
            .acting_as(&viewer)
            .await
            .assert_ok();

        let png = build_solid_png(32, 32, [10, 20, 30]);
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(png.clone(), "blocked.png").mime("image/png"),
            )
            .acting_as(&viewer)
            .await
            .assert_status(403);

        app.put("/cp/assets/meta")
            .header("Accept", "application/json")
            .json(json!({ "path": "blocked.png", "alt": "Nope" }))
            .acting_as(&viewer)
            .await
            .assert_status(403);

        app.delete("/cp/assets")
            .header("Accept", "application/json")
            .json(json!({ "path": "blocked.png" }))
            .acting_as(&viewer)
            .await
            .assert_status(403);

        // 4. Folder traversal rejected
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(png.clone(), "ok.png").mime("image/png"),
            )
            .form([("folder", "../../etc")])
            .acting_as(&admin)
            .await
            .assert_status(400);

        // 5. MIME spoofing (HTML disguised as PNG) rejected
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(b"<html><script>alert(1)</script></html>".to_vec(), "evil.png")
                    .mime("image/png"),
            )
            .acting_as(&admin)
            .await
            .assert_status(422);

        // 6. Oversized image dimensions / decompression bomb rejected before writing
        let bomb_png = build_oversized_header_png(9600, 6000);
        let bomb_resp = app
            .post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(bomb_png, "huge-banner.png").mime("image/png"),
            )
            .acting_as(&admin)
            .await;
        bomb_resp.assert_status(422);
        let bomb_body: Value = bomb_resp.json();
        assert_eq!(bomb_body["error"], "dimensions_exceeded");

        // 7. Malicious SVG with <script> rejected; clean SVG sanitized & served with CSP sandbox
        let evil_svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script><rect width="10" height="10"/></svg>"#;
        let evil_svg_resp = app
            .post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(evil_svg.to_vec(), "evil.svg").mime("image/svg+xml"),
            )
            .acting_as(&admin)
            .await;
        evil_svg_resp.assert_status(422);
        let evil_body: Value = evil_svg_resp.json();
        assert_eq!(evil_body["error"], "unsafe_svg");

        let clean_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><!-- comment --><rect width="24" height="24" rx="4" fill="currentColor"/></svg>"#;
        let clean_svg_resp = app
            .post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(clean_svg.to_vec(), "wordmark.svg")
                    .mime("image/svg+xml"),
            )
            .acting_as(&admin)
            .await;
        clean_svg_resp.assert_status(201);
        let clean_body: Value = clean_svg_resp.json();
        assert_eq!(clean_body["asset"]["isSvg"], true);

        let served_svg = app
            .get("/cp/assets/file/wordmark.svg")
            .acting_as(&admin)
            .await;
        served_svg.assert_ok();
        assert_eq!(served_svg.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(
            served_svg.header("cache-control"),
            Some("private, max-age=60")
        );
        assert!(
            served_svg
                .header("content-security-policy")
                .unwrap_or_default()
                .contains("sandbox")
        );
        let cp_etag = served_svg
            .header("etag")
            .expect("CP serve_file must emit ETag")
            .to_owned();
        // Comment should have been stripped by allowlist SVG sanitizer
        assert!(!served_svg.text().contains("<!-- comment -->"));

        // CP serve_file stays `private` on 304 Not Modified and supports HEAD.
        let cp_304 = app
            .get("/cp/assets/file/wordmark.svg")
            .header("if-none-match", &cp_etag)
            .acting_as(&admin)
            .await;
        cp_304.assert_not_modified();
        assert_eq!(cp_304.header("cache-control"), Some("private, max-age=60"));

        let cp_head = app
            .request(Method::HEAD, "/cp/assets/file/wordmark.svg")
            .acting_as(&admin)
            .await;
        cp_head.assert_ok();
        assert!(cp_head.bytes().is_empty());
        assert_eq!(cp_head.header("cache-control"), Some("private, max-age=60"));
        assert_eq!(cp_head.header("etag"), Some(cp_etag.as_str()));

        // 8. Accessing `.meta` sidecar via `/cp/assets/file/` is blocked (404)
        app.get("/cp/assets/file/.meta/wordmark.svg.yaml")
            .acting_as(&admin)
            .await
            .assert_status(404);

        // 9. Upload-only user cannot overwrite existing asset via `replace_path` (requires `assets.edit`)
        let uploader = create_user_with_perms(
            "Upload Only",
            "uploader@fieldnotes.dev",
            "asset-uploader",
            json!(["assets.view", "assets.upload"]),
        )
        .await?;
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(png.clone(), "overwrite.png").mime("image/png"),
            )
            .form([("replace_path", "wordmark.svg")])
            .acting_as(&uploader)
            .await
            .assert_status(403);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn cp_shared_assets_count_uses_cache_and_invalidates_on_upload_and_delete()
-> laravel::Result<()> {
    let dir = build_assets_workspace(false);
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_user_with_perms(
            "Admin",
            "admin-cache@fieldnotes.dev",
            "super-admin-cache",
            json!(["*"]),
        )
        .await?;

        // 1. Initial CP request populates the cached asset count with 0.
        let initial_settings = app
            .get("/cp/settings")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        initial_settings.assert_ok();
        assert_eq!(initial_settings.json()["maintenance"]["assetsCount"], 0);

        // Confirm cached counter returns 0 cleanly.
        let state = laravel::resolve::<app::state::AppState>().await?;
        assert_eq!(state.assets_count_cached().await, 0);

        // 2. Upload an asset -> cache invalidates immediately and CP reflects count = 1.
        let png = build_solid_png(32, 32, [20, 40, 80]);
        let upload_resp = app
            .post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(png, "cached-check.png").mime("image/png"),
            )
            .acting_as(&admin)
            .await;
        upload_resp.assert_status(201);
        let uploaded_path = upload_resp.json()["path"].as_str().unwrap().to_owned();

        assert_eq!(state.assets_count_cached().await, 1);
        let after_upload = app
            .get("/cp/settings")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        after_upload.assert_ok();
        assert_eq!(after_upload.json()["maintenance"]["assetsCount"], 1);

        // 3. Delete the asset -> cache invalidates immediately and CP reflects count = 0.
        let del_resp = app
            .delete("/cp/assets")
            .header("Accept", "application/json")
            .json(json!({ "path": uploaded_path }))
            .acting_as(&admin)
            .await;
        del_resp.assert_ok();

        assert_eq!(state.assets_count_cached().await, 0);
        let after_delete = app
            .get("/cp/settings")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        after_delete.assert_ok();
        assert_eq!(after_delete.json()["maintenance"]["assetsCount"], 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn cp_assets_and_transforms_work_end_to_end_over_s3_via_storage_fake_and_stoke_disk_adapter()
-> laravel::Result<()> {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles")).unwrap();
    fs::create_dir_all(root.join("templates")).unwrap();

    fs::write(
        root.join("config/stoke.yaml"),
        r##"
brand:
  name: Stoke S3
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: default
    name: Fieldnotes S3
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
storage:
  default_disk: s3
  asset_root: storage/app/public/assets
  image_cache_dir: storage/cache/images
  html_cache_dir: storage/cache/html
  disks:
    s3:
      driver: s3
      bucket: fieldnotes-media
      region: eu-west-1
      prefix: media
      url: https://cdn.fieldnotes.dev
      connect_timeout_ms: 2000
      timeout_ms: 15000
      visibility: public
media:
  max_width: 4096
  max_height: 4096
  max_upload_bytes: 5242880
  allowed_mime_types:
    - image/png
    - image/jpeg
    - image/webp
"##,
    )
    .unwrap();
    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        "title: Articles\nhandle: articles\nroute: \"/articles/{slug}\"\ndefault_blueprint: collections/articles/article\ntemplate: pic.html\n",
    )
    .unwrap();
    fs::write(
        root.join("blueprints/collections/articles/article.yaml"),
        r##"handle: article
namespace: collections/articles
title: Article
sections:
  main:
    display: Main
    placement: main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: cover
        display: Cover
        type: asset
"##,
    )
    .unwrap();
    fs::write(
        root.join("content/collections/articles/s3-story.md"),
        r##"---
id: 01JS3VALIDASSET00000000001
blueprint: collections/articles/article
slug: s3-story
status: published
title: S3 Hosted Hero Story
cover: editorial/s3-hero.png
---
"##,
    )
    .unwrap();
    fs::write(
        root.join("templates/pic.html"),
        "{{ picture('editorial/s3-hero.png', preset='card') }}",
    )
    .unwrap();

    let app = app_for_workspace(&dir);

    app.scope(async || {
        // Fake Laravel's configured `"s3"` disk before the first asset operation.
        let fake_s3 = laravel::storage::fake("s3")?;

        let state = laravel::resolve::<app::state::AppState>().await?;
        assert_eq!(state.media_service.disk_name(), "s3");

        let admin = create_user_with_perms(
            "S3 Admin",
            "s3-admin@fieldnotes.dev",
            "s3-admin-role",
            json!(["*"]),
        )
        .await?;

        // 1. Create folder over `MediaDisk::create_directory` -> hits fake S3 (not local `asset_root`).
        let folder_resp = app
            .post("/cp/assets/folders")
            .header("Accept", "application/json")
            .json(json!({ "name": "editorial" }))
            .acting_as(&admin)
            .await;
        folder_resp.assert_status(201);
        assert!(
            !root.join("storage/app/public/assets/editorial").exists(),
            "S3 disk must NOT write folders into local storage/app/public/assets"
        );

        // 2. Upload PNG into `editorial` -> stored + sidecar written on `fake_s3`.
        let png = build_solid_png(96, 64, [30, 140, 220]);
        let upload_resp = app
            .post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(png.clone(), "s3-hero.png").mime("image/png"),
            )
            .form([("folder", "editorial"), ("alt", "Cloud hero")])
            .acting_as(&admin)
            .await;
        upload_resp.assert_status(201);
        assert_eq!(upload_resp.json()["path"], "editorial/s3-hero.png");

        fake_s3.assert_exists("editorial/s3-hero.png").await;
        fake_s3.assert_exists("editorial/.meta/s3-hero.png.yaml").await;
        assert!(
            !root.join("storage/app/public/assets/editorial/s3-hero.png").exists(),
            "S3 upload must live on Laravel storage disk, not local asset_root"
        );

        // 3. `GET /cp/assets?format=json` lists both the folder and asset from `fake_s3`.
        let list_resp = app
            .get("/cp/assets?format=json")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        list_resp.assert_ok();
        let list_json = list_resp.json();
        assert_eq!(list_json["assets"].as_array().unwrap().len(), 1);
        assert_eq!(list_json["assets"][0]["disk"], "s3");
        assert_eq!(list_json["assets"][0]["alt"], "Cloud hero");
        assert!(
            list_json["folders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["path"] == "editorial")
        );

        // 4. `GET /cp/assets/file/...` streams raw bytes directly from `fake_s3`.
        let raw_resp = app
            .get("/cp/assets/file/editorial/s3-hero.png")
            .acting_as(&admin)
            .await;
        raw_resp.assert_ok();
        assert_eq!(raw_resp.header("content-type"), Some("image/png"));

        // 5. `GET /img/thumb/...` transforms the S3-stored PNG into WebP.
        let img_resp = app.get("/img/thumb/editorial/s3-hero.png").await;
        img_resp.assert_ok();
        assert_eq!(img_resp.header("content-type"), Some("image/webp"));

        // 6. Template `picture(...)` resolves sidecar alt text through `SignedMediaUrlResolver` on S3 disk,
        //    and updating metadata invalidates any cached remote sidecar entry immediately.
        let rendered = state
            .templates
            .render_template("pic.html", json!({}))
            .expect("render picture from s3 sidecar");
        assert!(
            rendered.contains(r#"alt="Cloud hero""#),
            "expected sidecar alt resolved via MediaDisk, got: {rendered}"
        );

        app.put("/cp/assets/meta")
            .header("Accept", "application/json")
            .json(json!({
                "path": "editorial/s3-hero.png",
                "alt": "Updated cloud hero",
            }))
            .acting_as(&admin)
            .await
            .assert_ok();

        let rendered_updated = state
            .templates
            .render_template("pic.html", json!({}))
            .expect("render picture after S3 sidecar metadata update");
        assert!(
            rendered_updated.contains(r#"alt="Updated cloud hero""#),
            "expected remote sidecar cache invalidation after PUT /cp/assets/meta, got: {rendered_updated}"
        );

        // 6b. `POST /cp/settings/validate` validates referenced S3 assets against the S3 disk
        //     (never falling back to empty local `storage/app/public/assets`).
        let validate_resp = app
            .post("/cp/settings/validate")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        validate_resp.assert_ok();
        let validate_json = validate_resp.json();
        assert_eq!(
            validate_json["errorCount"], 0,
            "S3-backed validate_project must not report false missing-asset errors: {validate_json}"
        );
        assert_eq!(validate_json["valid"], true);

        // 7. Delete asset (`force: true` since `s3-story.md` references it) removes both object and sidecar from `fake_s3`.
        app.delete("/cp/assets")
            .header("Accept", "application/json")
            .json(json!({ "path": "editorial/s3-hero.png", "force": true }))
            .acting_as(&admin)
            .await
            .assert_ok();
        fake_s3.assert_missing("editorial/s3-hero.png").await;
        fake_s3.assert_missing("editorial/.meta/s3-hero.png.yaml").await;

        Ok(())
    })
    .await
}

#[laravel::test]
async fn cp_assets_upload_enforces_dynamic_limit_uploads_from_config() -> laravel::Result<()> {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("storage/app/public/assets")).unwrap();
    fs::create_dir_all(root.join("templates")).unwrap();

    // Configure a tight 2 KiB `media.max_upload_bytes` ceiling (far below the old hardcoded 32 MiB).
    fs::write(
        root.join("config/stoke.yaml"),
        r##"
brand:
  name: Stoke Upload Limit
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: default
    name: Fieldnotes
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
  max_width: 4096
  max_height: 4096
  max_upload_bytes: 2048
  allowed_mime_types:
    - image/png
"##,
    )
    .unwrap();

    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_user_with_perms(
            "Limit Admin",
            "limit-admin@fieldnotes.dev",
            "limit-admin-role",
            json!(["*"]),
        )
        .await?;

        // 1. Small valid PNG (~120 bytes <= 2048) succeeds.
        let small_png = build_solid_png(8, 8, [10, 20, 30]);
        assert!(small_png.len() < 2048);
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(small_png, "tiny.png").mime("image/png"),
            )
            .acting_as(&admin)
            .await
            .assert_status(201);

        // 2. Payload exceeding `max_upload_bytes + 64 KiB` multipart headroom is rejected early by
        //    dynamic `LimitUploads` with HTTP 413 Content Too Large.
        let huge_payload = vec![b'A'; 96 * 1024];
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(huge_payload, "oversized.png").mime("image/png"),
            )
            .acting_as(&admin)
            .await
            .assert_status(413);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn cp_assets_serve_file_returns_413_for_files_exceeding_max_bytes() -> laravel::Result<()> {
    let dir = build_assets_workspace(false);
    let oversized_path = dir
        .path()
        .join("storage/app/public/assets/oversized-preview.bin");
    // Sparse file exceeding the 64 MiB serve_file ceiling (zero real disk blocks allocated).
    let file = fs::File::create(&oversized_path)?;
    file.set_len(64 * 1024 * 1024 + 1024)?;

    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;

        let resp = app
            .get("/cp/assets/file/oversized-preview.bin")
            .acting_as(&admin)
            .await;
        resp.assert_status(413);
        let body: Value = resp.json();
        assert_eq!(body["error"], "file_too_large");

        Ok(())
    })
    .await
}

fn init_git_repo(root: &std::path::Path) {
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(root)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["-c", "user.name=Init Bot", "-c", "user.email=init@stoke.test"])
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    fs::write(
        root.join(".gitignore"),
        "/storage/stoke.sqlite\n/storage/stoke.sqlite-shm\n/storage/stoke.sqlite-wal\n/storage/cache/\n/storage/logs/*\n",
    )
    .unwrap();
    run(&["init", "-b", "main"]);
    run(&["add", "."]);
    run(&["commit", "-m", "chore: initial workspace"]);
}

fn git_cmd_stdout(root: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn git_commit_count(root: &std::path::Path) -> usize {
    git_cmd_stdout(root, &["rev-list", "--count", "HEAD"])
        .trim()
        .parse()
        .expect("commit count")
}

#[laravel::test]
async fn cp_git_tracks_commits_and_auto_commits_media_lifecycle_while_protecting_storage()
-> laravel::Result<()> {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("storage/app/public/assets")).unwrap();
    fs::create_dir_all(root.join("templates")).unwrap();
    fs::write(
        root.join("config/stoke.yaml"),
        r##"
brand:
  name: Stoke Git Media
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: default
    name: Fieldnotes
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
  max_width: 4096
  max_height: 4096
  max_upload_bytes: 5242880
  allowed_mime_types:
    - image/png
    - image/jpeg
    - image/webp
    - image/svg+xml
git:
  enabled: true
  auto_commit: true
  branch: main
  commit_template: "content({collection}): {action} {slug}"
"##,
    )
    .unwrap();
    init_git_repo(root);

    // Plant operational files under `storage/` that must NEVER appear in `/cp/git`.
    fs::write(root.join("storage/stoke.sqlite"), b"fake-db").unwrap();
    fs::create_dir_all(root.join("storage/logs")).unwrap();
    fs::write(root.join("storage/logs/app.log"), b"log-line").unwrap();

    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;
        let state = laravel::resolve::<app::state::AppState>().await?;
        let mut expected_commits = git_commit_count(root);

        // 1. Upload auto-commits both the asset and its `.meta/*.yaml` sidecar.
        let png_v1 = build_solid_png(32, 24, [10, 80, 160]);
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(png_v1, "hero.png").mime("image/png"),
            )
            .form([("folder", "home"), ("alt", "Initial alt")])
            .acting_as(&admin)
            .await
            .assert_status(201);

        expected_commits += 1;
        assert_eq!(git_commit_count(root), expected_commits);
        let upload_files = git_cmd_stdout(root, &["show", "--name-only", "--format=", "HEAD"]);
        assert!(
            upload_files.contains("storage/app/public/assets/home/hero.png")
                && upload_files.contains("storage/app/public/assets/home/.meta/hero.png.yaml"),
            "upload commit must include asset and sidecar: {upload_files}"
        );

        // 2. Replacement (`replace_path`) auto-commits updated asset and sidecar.
        let png_v2 = build_solid_png(48, 32, [200, 40, 20]);
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(png_v2, "replacement.png").mime("image/png"),
            )
            .form([("replace_path", "home/hero.png")])
            .acting_as(&admin)
            .await
            .assert_status(201);

        expected_commits += 1;
        assert_eq!(git_commit_count(root), expected_commits);
        let replace_files = git_cmd_stdout(root, &["show", "--name-only", "--format=", "HEAD"]);
        assert!(
            replace_files.contains("storage/app/public/assets/home/hero.png")
                && replace_files.contains("storage/app/public/assets/home/.meta/hero.png.yaml"),
            "replace commit must include asset and sidecar: {replace_files}"
        );

        // 3. Metadata edit auto-commits the updated `.meta/*.yaml` sidecar.
        app.put("/cp/assets/meta")
            .header("Accept", "application/json")
            .json(json!({
                "path": "home/hero.png",
                "alt": "Updated hero alt text",
                "caption": "Lisbon studio"
            }))
            .acting_as(&admin)
            .await
            .assert_ok();

        expected_commits += 1;
        assert_eq!(git_commit_count(root), expected_commits);
        let meta_files = git_cmd_stdout(root, &["show", "--name-only", "--format=", "HEAD"]);
        assert!(
            meta_files.contains("storage/app/public/assets/home/.meta/hero.png.yaml"),
            "metadata commit must include sidecar: {meta_files}"
        );

        // 4. Rename/move auto-commits removal of old asset + sidecar and addition of new ones.
        state
            .media_service
            .rename("home/hero.png", "archive/hero-moved.png", None, false)
            .await
            .expect("rename asset");
        state
            .auto_commit_media_if_enabled(
                &["home/hero.png", "archive/hero-moved.png"],
                "move",
                "archive/hero-moved.png",
                &stoke_git::GitAuthor::new(&admin.name, &admin.email),
            )
            .await;

        expected_commits += 1;
        assert_eq!(git_commit_count(root), expected_commits);
        let move_files = git_cmd_stdout(
            root,
            &["show", "--name-status", "--no-renames", "--format=", "HEAD"],
        );
        assert!(
            move_files.contains("storage/app/public/assets/home/hero.png")
                && move_files.contains("storage/app/public/assets/home/.meta/hero.png.yaml")
                && move_files.contains("storage/app/public/assets/archive/hero-moved.png")
                && move_files
                    .contains("storage/app/public/assets/archive/.meta/hero-moved.png.yaml"),
            "move commit must include old and new asset + sidecar: {move_files}"
        );

        // 5. Deletion auto-commits removal of both asset and sidecar.
        app.delete("/cp/assets")
            .header("Accept", "application/json")
            .json(json!({ "path": "archive/hero-moved.png" }))
            .acting_as(&admin)
            .await
            .assert_ok();

        expected_commits += 1;
        assert_eq!(git_commit_count(root), expected_commits);
        let del_files = git_cmd_stdout(root, &["show", "--name-status", "--format=", "HEAD"]);
        assert!(
            del_files.contains("D\tstorage/app/public/assets/archive/hero-moved.png")
                && del_files
                    .contains("D\tstorage/app/public/assets/archive/.meta/hero-moved.png.yaml"),
            "delete commit must remove both asset and sidecar: {del_files}"
        );

        // 6. Manual CP Git status, diff, and commit flow for an uncommitted media file + sidecar,
        //    while `/cp/git/diff` & `/cp/git/commit` still refuse `storage/stoke.sqlite` & logs.
        let manual_svg =
            br#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="8" height="8"/></svg>"#;
        fs::create_dir_all(root.join("storage/app/public/assets/icons/.meta")).unwrap();
        fs::write(root.join("storage/app/public/assets/icons/mark.svg"), manual_svg).unwrap();
        fs::write(
            root.join("storage/app/public/assets/icons/.meta/mark.svg.yaml"),
            "alt: Manual icon\nmime_type: image/svg+xml\n",
        )
        .unwrap();

        let git_index = app
            .get("/cp/git")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        git_index.assert_ok();
        let git_body: Value = git_index.json();
        let changed_paths: Vec<&str> = git_body["changes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["path"].as_str())
            .collect();
        assert_eq!(
            changed_paths,
            vec![
                "storage/app/public/assets/icons/.meta/mark.svg.yaml",
                "storage/app/public/assets/icons/mark.svg",
            ]
        );
        assert_eq!(git_body["changes"][0]["category"], "media");
        assert_eq!(git_body["changes"][0]["categoryLabel"], "Media");

        app.get("/cp/git/diff?path=storage/app/public/assets/icons/.meta/mark.svg.yaml")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .assert_ok();

        app.get("/cp/git/diff?path=storage/stoke.sqlite")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .assert_status(422);

        app.post("/cp/git/commit")
            .header("Accept", "application/json")
            .json(json!({
                "paths": ["storage/stoke.sqlite"],
                "message": "should fail"
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        app.post("/cp/git/commit")
            .header("Accept", "application/json")
            .json(json!({
                "paths": [
                    "storage/app/public/assets/icons/mark.svg",
                    "storage/app/public/assets/icons/.meta/mark.svg.yaml"
                ],
                "message": "media: commit mark icon"
            }))
            .acting_as(&admin)
            .await
            .assert_ok();
        expected_commits += 1;
        assert_eq!(git_commit_count(root), expected_commits);

        // 7. A Git failure (simulated via `.git/MERGE_HEAD`) must NEVER fail the media operation.
        fs::write(root.join(".git/MERGE_HEAD"), "0000000000000000000000000000000000000000\n")
            .unwrap();
        let resilient_png = build_solid_png(16, 16, [50, 150, 90]);
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(resilient_png, "still-works.png").mime("image/png"),
            )
            .acting_as(&admin)
            .await
            .assert_status(201);
        assert!(
            root.join("storage/app/public/assets/still-works.png")
                .is_file()
        );
        assert_eq!(git_commit_count(root), expected_commits);
        fs::remove_file(root.join(".git/MERGE_HEAD")).unwrap();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn cp_assets_git_respects_track_media_false_s3_custom_and_unsafe_media_roots()
-> laravel::Result<()> {
    // (a) `git.track_media: false` skips auto-commit and hides media from `/cp/git`.
    {
        let dir = TempDir::new().expect("temp workspace");
        let root = dir.path();
        fs::create_dir_all(root.join("config")).unwrap();
        fs::create_dir_all(root.join("storage/app/public/assets")).unwrap();
        fs::create_dir_all(root.join("templates")).unwrap();
        fs::write(
            root.join("config/stoke.yaml"),
            r##"
brand:
  name: Track Media Off
  cp_prefix: /cp
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
media:
  allowed_mime_types:
    - image/png
git:
  enabled: true
  auto_commit: true
  track_media: false
  branch: main
"##,
        )
        .unwrap();
        init_git_repo(root);
        let commits_before = git_commit_count(root);
        let app = app_for_workspace(&dir);

        app.scope(async || {
            let admin = create_admin().await?;
            let png = build_solid_png(16, 16, [1, 2, 3]);
            app.post("/cp/assets/upload")
                .header("Accept", "application/json")
                .attach("file", Attachment::from_data(png, "off.png").mime("image/png"))
                .acting_as(&admin)
                .await
                .assert_status(201);

            assert_eq!(git_commit_count(root), commits_before);
            let git_body = app
                .get("/cp/git")
                .header("Accept", "application/json")
                .acting_as(&admin)
                .await
                .json();
            assert!(git_body["changes"].as_array().unwrap().is_empty());
            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    // (b) Custom local media root (`media/library`) commits from the configured folder.
    {
        let dir = TempDir::new().expect("temp workspace");
        let root = dir.path();
        fs::create_dir_all(root.join("config")).unwrap();
        fs::create_dir_all(root.join("media/library")).unwrap();
        fs::create_dir_all(root.join("templates")).unwrap();
        fs::write(
            root.join("config/stoke.yaml"),
            r##"
brand:
  name: Custom Media Dir
  cp_prefix: /cp
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
storage:
  default_disk: library
  asset_root: media/library
  disks:
    library:
      driver: local
      root: media/library
      url: /media
media:
  allowed_mime_types:
    - image/png
git:
  enabled: true
  auto_commit: true
  branch: main
"##,
        )
        .unwrap();
        init_git_repo(root);
        let commits_before = git_commit_count(root);
        let app = app_for_workspace(&dir);

        app.scope(async || {
            let admin = create_admin().await?;
            let png = build_solid_png(16, 16, [4, 5, 6]);
            app.post("/cp/assets/upload")
                .header("Accept", "application/json")
                .attach("file", Attachment::from_data(png, "custom.png").mime("image/png"))
                .acting_as(&admin)
                .await
                .assert_status(201);

            assert_eq!(git_commit_count(root), commits_before + 1);
            let committed = git_cmd_stdout(root, &["show", "--name-only", "--format=", "HEAD"]);
            assert!(
                committed.contains("media/library/custom.png")
                    && committed.contains("media/library/.meta/custom.png.yaml"),
                "expected custom media folder in HEAD commit: {committed}"
            );
            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    // (c) Unsafe media folder (`storage`) is never allowed into Git.
    {
        let dir = TempDir::new().expect("temp workspace");
        let root = dir.path();
        fs::create_dir_all(root.join("config")).unwrap();
        fs::create_dir_all(root.join("storage")).unwrap();
        fs::create_dir_all(root.join("templates")).unwrap();
        fs::write(
            root.join("config/stoke.yaml"),
            r##"
brand:
  name: Unsafe Media Dir
  cp_prefix: /cp
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
storage:
  default_disk: public
  asset_root: storage
  disks:
    public:
      driver: local
      root: storage
      url: /assets
media:
  allowed_mime_types:
    - image/png
git:
  enabled: true
  auto_commit: true
  branch: main
"##,
        )
        .unwrap();
        init_git_repo(root);
        let commits_before = git_commit_count(root);
        let app = app_for_workspace(&dir);

        app.scope(async || {
            let admin = create_admin().await?;
            let png = build_solid_png(16, 16, [7, 8, 9]);
            app.post("/cp/assets/upload")
                .header("Accept", "application/json")
                .attach("file", Attachment::from_data(png, "broad.png").mime("image/png"))
                .acting_as(&admin)
                .await
                .assert_status(201);

            assert_eq!(git_commit_count(root), commits_before);
            let git_body = app
                .get("/cp/git")
                .header("Accept", "application/json")
                .acting_as(&admin)
                .await
                .json();
            assert!(git_body["changes"].as_array().unwrap().is_empty());
            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    // (d) S3 disk does nothing in Git even when `git.auto_commit: true` and `track_media: true`.
    {
        let dir = TempDir::new().expect("temp workspace");
        let root = dir.path();
        fs::create_dir_all(root.join("config")).unwrap();
        fs::create_dir_all(root.join("templates")).unwrap();
        fs::write(
            root.join("config/stoke.yaml"),
            r##"
brand:
  name: S3 Git Noop
  cp_prefix: /cp
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
storage:
  default_disk: s3
  asset_root: storage/app/public/assets
  disks:
    s3:
      driver: s3
      bucket: fieldnotes-media
      region: eu-west-1
      url: https://cdn.fieldnotes.dev
media:
  allowed_mime_types:
    - image/png
git:
  enabled: true
  auto_commit: true
  track_media: true
  branch: main
"##,
        )
        .unwrap();
        init_git_repo(root);
        let commits_before = git_commit_count(root);
        let app = app_for_workspace(&dir);

        app.scope(async || {
            let fake_s3 = laravel::storage::fake("s3")?;
            let admin = create_admin().await?;
            let png = build_solid_png(16, 16, [11, 22, 33]);
            app.post("/cp/assets/upload")
                .header("Accept", "application/json")
                .attach("file", Attachment::from_data(png, "cloud.png").mime("image/png"))
                .acting_as(&admin)
                .await
                .assert_status(201);

            fake_s3.assert_exists("cloud.png").await;
            fake_s3.assert_exists(".meta/cloud.png.yaml").await;
            assert_eq!(git_commit_count(root), commits_before);
            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
}

fn build_split_jpeg_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut img = image::RgbImage::new(width, height);
    for (x, _y, px) in img.enumerate_pixels_mut() {
        *px = if x < width / 2 {
            image::Rgb([220, 30, 30])
        } else {
            image::Rgb([30, 40, 225])
        };
    }
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95);
    enc.encode_image(&image::DynamicImage::ImageRgb8(img)).unwrap();
    out
}

fn inject_exif_orientation_6(raw_jpeg: &[u8]) -> Vec<u8> {
    let mut app1 = Vec::new();
    app1.extend_from_slice(&[0xFF, 0xE1]);
    app1.extend_from_slice(&34u16.to_be_bytes());
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(b"MM");
    app1.extend_from_slice(&42u16.to_be_bytes());
    app1.extend_from_slice(&8u32.to_be_bytes());
    app1.extend_from_slice(&1u16.to_be_bytes());
    app1.extend_from_slice(&0x0112u16.to_be_bytes());
    app1.extend_from_slice(&3u16.to_be_bytes());
    app1.extend_from_slice(&1u32.to_be_bytes());
    app1.extend_from_slice(&6u16.to_be_bytes());
    app1.extend_from_slice(&0u16.to_be_bytes());
    app1.extend_from_slice(&0u32.to_be_bytes());

    let mut out = Vec::with_capacity(raw_jpeg.len() + app1.len());
    out.extend_from_slice(&raw_jpeg[..2]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&raw_jpeg[2..]);
    out
}

fn build_rgba_png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut img = image::RgbaImage::new(width, height);
    for (x, _y, px) in img.enumerate_pixels_mut() {
        *px = if x < width / 2 {
            image::Rgba([220, 45, 35, 255])
        } else {
            image::Rgba([0, 0, 0, 0])
        };
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn build_rgba_webp_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut img = image::RgbaImage::new(width, height);
    for (x, _y, px) in img.enumerate_pixels_mut() {
        *px = if x < width / 2 {
            image::Rgba([35, 160, 75, 255])
        } else {
            image::Rgba([0, 0, 0, 0])
        };
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::WebP)
        .unwrap();
    out
}

#[tokio::test]
async fn put_meta_with_only_focal_point_preserves_alt_caption_credit_and_custom_and_shares_presets()
-> laravel::Result<()> {
    let dir = build_assets_workspace(true);
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;

        // 1. Verify configured media presets are shared across CP pages (Assets and Entry editor).
        let assets_page = AssertablePage::from_body(
            &app.get("/cp/assets").acting_as(&admin).await.text(),
        );
        assets_page.has_count("mediaPresets", 2);
        let presets = assets_page.page().props["mediaPresets"]
            .as_array()
            .expect("mediaPresets array");
        assert!(presets.iter().any(|p| p["name"] == "hero" && p["width"] == 1920 && p["height"] == 1080 && p["fit"] == "cover"));
        assert!(presets.iter().any(|p| p["name"] == "thumb" && p["width"] == 320 && p["height"] == 320 && p["fit"] == "cover"));

        let entry_page = AssertablePage::from_body(
            &app.get(format!("/cp/collections/articles/entries/{ARTICLE_ID}"))
                .acting_as(&admin)
                .await
                .text(),
        );
        entry_page.has_count("mediaPresets", 2);

        // 2. Upload an image and populate alt, caption, credit, custom metadata, and focal point.
        let png = build_solid_png(200, 120, [90, 110, 130]);
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(png, "studio.png").mime("image/png"),
            )
            .acting_as(&admin)
            .await
            .assert_status(201);

        let state = laravel::resolve::<app::state::AppState>().await?;
        let mut custom = indexmap::IndexMap::new();
        custom.insert(
            "camera".to_owned(),
            stoke_core::schema::field_value::FieldValue::String("Leica M11".to_owned()),
        );
        state
            .media_service
            .update_meta(
                "studio.png",
                stoke_media::AssetMetaUpdate::new()
                    .with_alt(Some("Initial alt".to_owned()))
                    .with_caption(Some("Initial caption".to_owned()))
                    .with_credit(Some("Mei Lin Wong".to_owned()))
                    .with_custom(custom)
                    .with_focal_point([0.5, 0.5]),
            )
            .await
            .unwrap();

        // 3. Send ONLY `{ path, focalPoint }` to PUT /cp/assets/meta (as FocalPointDialog does).
        let focal_only = app
            .put("/cp/assets/meta")
            .header("Accept", "application/json")
            .json(json!({
                "path": "studio.png",
                "focalPoint": { "x": 32.0, "y": 68.0 }
            }))
            .acting_as(&admin)
            .await;
        focal_only.assert_ok();
        let body: Value = focal_only.json();
        assert_eq!(body["asset"]["focalPoint"]["x"], 32.0);
        assert_eq!(body["asset"]["focalPoint"]["y"], 68.0);
        assert_eq!(body["asset"]["alt"], "Initial alt");
        assert_eq!(body["asset"]["caption"], "Initial caption");
        assert_eq!(body["asset"]["credit"], "Mei Lin Wong");

        // Verify custom metadata is also preserved on disk.
        let meta = state.media_service.get_meta("studio.png").await.unwrap().unwrap();
        assert_eq!(meta.alt.as_deref(), Some("Initial alt"));
        assert_eq!(meta.caption.as_deref(), Some("Initial caption"));
        assert_eq!(meta.credit.as_deref(), Some("Mei Lin Wong"));
        assert_eq!(
            meta.custom.get("camera"),
            Some(&stoke_core::schema::field_value::FieldValue::String("Leica M11".to_owned()))
        );
        assert!((meta.focal_point[0] - 0.32).abs() < 1e-6);
        assert!((meta.focal_point[1] - 0.68).abs() < 1e-6);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn cp_assets_crop_handles_formats_exif_collisions_metadata_audit_cache_and_security()
-> laravel::Result<()> {
    let dir = build_assets_workspace(true);
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;
        let viewer = create_user_with_perms(
            "Asset Viewer",
            "crop-viewer@fieldnotes.dev",
            "crop-viewer",
            json!(["assets.view"]),
        )
        .await?;
        let editor = create_user_with_perms(
            "Asset Editor Only",
            "crop-editor@fieldnotes.dev",
            "crop-editor",
            json!(["assets.view", "assets.edit"]),
        )
        .await?;
        let uploader = create_user_with_perms(
            "Asset Uploader",
            "crop-uploader@fieldnotes.dev",
            "crop-uploader",
            json!(["assets.view", "assets.upload"]),
        )
        .await?;

        // 1. Create folder `images/2026` and upload JPEG, transparent PNG, transparent WebP, and SVG.
        app.post("/cp/assets/folders")
            .header("Accept", "application/json")
            .json(json!({ "name": "images" }))
            .acting_as(&admin)
            .await
            .assert_status(201);
        app.post("/cp/assets/folders")
            .header("Accept", "application/json")
            .json(json!({ "parent": "images", "name": "2026" }))
            .acting_as(&admin)
            .await
            .assert_status(201);

        let orig_png_bytes = build_rgba_png_bytes(160, 120);
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(orig_png_bytes.clone(), "harbor.png").mime("image/png"),
            )
            .form([("folder", "images/2026")])
            .acting_as(&admin)
            .await
            .assert_status(201);

        let orig_webp_bytes = build_rgba_webp_bytes(120, 100);
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(orig_webp_bytes.clone(), "moss.webp").mime("image/webp"),
            )
            .form([("folder", "images/2026")])
            .acting_as(&admin)
            .await
            .assert_status(201);

        let clean_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24"/></svg>"#;
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(clean_svg.to_vec(), "mark.svg").mime("image/svg+xml"),
            )
            .form([("folder", "images/2026")])
            .acting_as(&admin)
            .await
            .assert_status(201);

        // Populate rich metadata + custom + transcript + focal point on `harbor.png`.
        let state = laravel::resolve::<app::state::AppState>().await?;
        let mut custom = indexmap::IndexMap::new();
        custom.insert(
            "location".to_owned(),
            stoke_core::schema::field_value::FieldValue::String("Lisbon".to_owned()),
        );
        custom.insert(
            "transcript".to_owned(),
            stoke_core::schema::field_value::FieldValue::String("Do not copy this transcript".to_owned()),
        );
        custom.insert(
            "transcript_segments".to_owned(),
            stoke_core::schema::field_value::FieldValue::List(vec![stoke_core::schema::field_value::FieldValue::String("seg-1".to_owned())]),
        );
        state
            .media_service
            .update_meta(
                "images/2026/harbor.png",
                stoke_media::AssetMetaUpdate::new()
                    .with_alt(Some("Boats in morning mist".to_owned()))
                    .with_caption(Some("Harbor at dawn".to_owned()))
                    .with_credit(Some("Theo Brennan".to_owned()))
                    .with_custom(custom)
                    .with_focal_point([0.5, 0.5]),
            )
            .await
            .unwrap();

        let count_before = state.assets_count_cached().await;
        assert_eq!(count_before, 3);

        // 2. Permissions: viewer & editor-only are denied (403); uploader is allowed (201).
        for denied_user in [&viewer, &editor] {
            app.post("/cp/assets/crop")
                .header("Accept", "application/json")
                .json(json!({
                    "path": "images/2026/harbor.png",
                    "crop": { "x": 0.0, "y": 0.0, "width": 0.5, "height": 1.0 },
                    "outputWidth": 80,
                    "outputHeight": 120,
                    "filename": "harbor-denied"
                }))
                .acting_as(denied_user)
                .await
                .assert_status(403);
        }

        // 3. Crop PNG with uploader -> 201 Created, same DTO shape as upload, alpha kept,
        // metadata copied (minus transcript), focal projected, original unchanged byte for byte.
        let crop_resp = app
            .post("/cp/assets/crop")
            .header("Accept", "application/json")
            .json(json!({
                "path": "images/2026/harbor.png",
                "crop": { "x": 0.25, "y": 0.0, "width": 0.5, "height": 1.0 },
                "outputWidth": 80,
                "outputHeight": 120,
                "filename": "harbor-80x120"
            }))
            .acting_as(&uploader)
            .await;
        crop_resp.assert_status(201);
        let cropped: Value = crop_resp.json();
        assert_eq!(cropped["ok"], true);
        assert_eq!(cropped["renamed"], false);
        assert_eq!(cropped["path"], "images/2026/harbor-80x120.png");
        assert_eq!(cropped["alt"], "Boats in morning mist");
        assert_eq!(cropped["thumbUrl"], "/img/thumb/images/2026/harbor-80x120.png");
        assert!(cropped["url"].as_str().unwrap_or_default().starts_with("/img/custom/images/2026/harbor-80x120.png?"));
        assert_eq!(cropped["asset"]["width"], 80);
        assert_eq!(cropped["asset"]["height"], 120);
        assert_eq!(cropped["asset"]["alt"], "Boats in morning mist");
        assert_eq!(cropped["asset"]["caption"], "Harbor at dawn");
        assert_eq!(cropped["asset"]["credit"], "Theo Brennan");
        // Focal point [0.5, 0.5] inside crop x=[0.25..0.75], y=[0..1] -> [0.5, 0.5] -> 50% · 50%.
        assert_eq!(cropped["asset"]["focalPoint"]["x"], 50.0);
        assert_eq!(cropped["asset"]["focalPoint"]["y"], 50.0);

        // Original file is unchanged byte for byte.
        let orig_on_disk = fs::read(dir.path().join("storage/app/public/assets/images/2026/harbor.png")).unwrap();
        assert_eq!(orig_on_disk, orig_png_bytes);

        // New PNG preserves alpha channel.
        let new_png_bytes = fs::read(dir.path().join("storage/app/public/assets/images/2026/harbor-80x120.png")).unwrap();
        let decoded_new_png = image::load_from_memory(&new_png_bytes).unwrap().into_rgba8();
        assert_eq!((decoded_new_png.width(), decoded_new_png.height()), (80, 120));
        assert_eq!(decoded_new_png.get_pixel(5, 60)[3], 255);
        assert_eq!(decoded_new_png.get_pixel(75, 60)[3], 0);

        // Sidecar copied custom fields and omitted transcript.
        let new_meta = state
            .media_service
            .get_meta("images/2026/harbor-80x120.png")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            new_meta.custom.get("location"),
            Some(&stoke_core::schema::field_value::FieldValue::String("Lisbon".to_owned()))
        );
        assert!(!new_meta.custom.contains_key("transcript"));
        assert!(!new_meta.custom.contains_key("transcript_segments"));

        // Asset count cache was invalidated and incremented immediately.
        assert_eq!(state.assets_count_cached().await, count_before + 1);

        // Audit entry `assets.crop` recorded.
        let audits = app::models::AuditLog::query().get().await?;
        let crop_audits: Vec<_> = audits
            .iter()
            .filter(|row| row.action == "assets.crop")
            .collect();
        assert_eq!(crop_audits.len(), 1);
        assert_eq!(
            crop_audits[0].target_path.as_deref(),
            Some("images/2026/harbor-80x120.png")
        );

        // 4. Name collision adds `-2`, `-3`, sets `renamed: true`, and never overwrites first file.
        let first_crop_snapshot = new_png_bytes.clone();
        let second_crop = app
            .post("/cp/assets/crop")
            .header("Accept", "application/json")
            .json(json!({
                "path": "images/2026/harbor.png",
                "crop": { "x": 0.0, "y": 0.0, "width": 0.5, "height": 1.0 },
                "outputWidth": 80,
                "outputHeight": 120,
                "filename": "harbor-80x120"
            }))
            .acting_as(&admin)
            .await;
        second_crop.assert_status(201);
        let second_body: Value = second_crop.json();
        assert_eq!(second_body["renamed"], true);
        assert_eq!(second_body["path"], "images/2026/harbor-80x120-2.png");
        // Focal [0.5, 0.5] on right boundary of crop x=[0..0.5] -> x = 1.0 (100%).
        assert_eq!(second_body["asset"]["focalPoint"]["x"], 100.0);
        // First crop file untouched!
        assert_eq!(
            fs::read(dir.path().join("storage/app/public/assets/images/2026/harbor-80x120.png")).unwrap(),
            first_crop_snapshot
        );

        let third_crop = app
            .post("/cp/assets/crop")
            .header("Accept", "application/json")
            .json(json!({
                "path": "images/2026/harbor.png",
                "crop": { "x": 0.0, "y": 0.0, "width": 0.25, "height": 1.0 },
                "outputWidth": 40,
                "outputHeight": 120,
                "filename": "harbor-80x120"
            }))
            .acting_as(&admin)
            .await;
        third_crop.assert_status(201);
        let third_body: Value = third_crop.json();
        assert_eq!(third_body["renamed"], true);
        assert_eq!(third_body["path"], "images/2026/harbor-80x120-3.png");
        // Focal [0.5, 0.5] outside crop x=[0..0.25] clamps to 100%.
        assert_eq!(third_body["asset"]["focalPoint"]["x"], 100.0);

        // 5. Transparent WebP crop keeps WebP format and alpha channel.
        let webp_crop = app
            .post("/cp/assets/crop")
            .header("Accept", "application/json")
            .json(json!({
                "path": "images/2026/moss.webp",
                "crop": { "x": 0.0, "y": 0.0, "width": 1.0, "height": 1.0 },
                "outputWidth": 60,
                "outputHeight": 50,
                "filename": "moss-60x50"
            }))
            .acting_as(&admin)
            .await;
        webp_crop.assert_status(201);
        let webp_body: Value = webp_crop.json();
        assert_eq!(webp_body["path"], "images/2026/moss-60x50.webp");
        let new_webp = fs::read(dir.path().join("storage/app/public/assets/images/2026/moss-60x50.webp")).unwrap();
        let decoded_webp = image::load_from_memory(&new_webp).unwrap().into_rgba8();
        assert_eq!(decoded_webp.get_pixel(5, 25)[3], 255);
        assert_eq!(decoded_webp.get_pixel(55, 25)[3], 0);

        // 6. EXIF-rotated phone photo with stale UNROTATED sidecar (120x60 on disk, 60x120 oriented).
        let rotated_jpg = inject_exif_orientation_6(&build_split_jpeg_bytes(120, 60));
        app.post("/cp/assets/upload")
            .header("Accept", "application/json")
            .attach(
                "file",
                Attachment::from_data(rotated_jpg.clone(), "phone-rotated.jpg").mime("image/jpeg"),
            )
            .form([("folder", "images/2026")])
            .acting_as(&admin)
            .await
            .assert_status(201);

        // Simulate legacy unrotated sidecar on disk (width: 120, height: 60 instead of 60, 120).
        let sidecar_path = dir
            .path()
            .join("storage/app/public/assets/images/2026/.meta/phone-rotated.jpg.yaml");
        let existing_yaml = fs::read_to_string(&sidecar_path).unwrap();
        let stale_yaml = existing_yaml
            .replace("width: 60", "width: 120")
            .replace("height: 120", "height: 60");
        fs::write(&sidecar_path, stale_yaml).unwrap();

        // Crop TOP half of upright 60x120 photo -> 60x60 RED square.
        let exif_crop = app
            .post("/cp/assets/crop")
            .header("Accept", "application/json")
            .json(json!({
                "path": "images/2026/phone-rotated.jpg",
                "crop": { "x": 0.0, "y": 0.0, "width": 1.0, "height": 0.5 },
                "outputWidth": 60,
                "outputHeight": 60,
                "filename": "phone-top-60x60"
            }))
            .acting_as(&admin)
            .await;
        exif_crop.assert_status(201);
        let exif_body: Value = exif_crop.json();
        assert_eq!(exif_body["asset"]["width"], 60);
        assert_eq!(exif_body["asset"]["height"], 60);
        let exif_out = fs::read(dir.path().join("storage/app/public/assets/images/2026/phone-top-60x60.jpg")).unwrap();
        let exif_rgb = image::load_from_memory(&exif_out).unwrap().into_rgb8();
        let px = exif_rgb.get_pixel(30, 30);
        assert!(px[0] > 180 && px[2] < 70, "expected EXIF-rotated top half red, got {px:?}");
        // Original rotated JPEG unchanged byte for byte.
        assert_eq!(
            fs::read(dir.path().join("storage/app/public/assets/images/2026/phone-rotated.jpg")).unwrap(),
            rotated_jpg
        );

        // 7. Validation & security rejections.
        // Unsupported type (SVG) -> 422
        app.post("/cp/assets/crop")
            .header("Accept", "application/json")
            .json(json!({
                "path": "images/2026/mark.svg",
                "crop": { "x": 0.0, "y": 0.0, "width": 1.0, "height": 1.0 },
                "outputWidth": 16,
                "outputHeight": 16,
                "filename": "mark-crop"
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        // Never enlarge -> 422
        app.post("/cp/assets/crop")
            .header("Accept", "application/json")
            .json(json!({
                "path": "images/2026/harbor.png",
                "crop": { "x": 0.0, "y": 0.0, "width": 0.5, "height": 0.5 },
                "outputWidth": 120,
                "outputHeight": 60,
                "filename": "too-big"
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        // Output exceeds max_width -> 422
        app.post("/cp/assets/crop")
            .header("Accept", "application/json")
            .json(json!({
                "path": "images/2026/harbor.png",
                "crop": { "x": 0.0, "y": 0.0, "width": 1.0, "height": 1.0 },
                "outputWidth": 9999,
                "outputHeight": 120,
                "filename": "over-max"
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        // Out-of-bounds crop rectangle -> 422
        app.post("/cp/assets/crop")
            .header("Accept", "application/json")
            .json(json!({
                "path": "images/2026/harbor.png",
                "crop": { "x": 0.8, "y": 0.0, "width": 0.5, "height": 1.0 },
                "outputWidth": 40,
                "outputHeight": 40,
                "filename": "oob"
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        // Path traversal & sidecar path -> 400
        for bad_path in ["../secret.png", "images/../../secret.png", "images/2026/.meta/harbor.png.yaml"] {
            app.post("/cp/assets/crop")
                .header("Accept", "application/json")
                .json(json!({
                    "path": bad_path,
                    "crop": { "x": 0.0, "y": 0.0, "width": 1.0, "height": 1.0 },
                    "outputWidth": 10,
                    "outputHeight": 10,
                    "filename": "ok"
                }))
                .acting_as(&admin)
                .await
                .assert_status(400);
        }

        // Empty, punctuation-only, or oversized filename stems -> 422; unsafe path-like stems -> 400
        let oversized_name = "a".repeat(200);
        for (bad_name, expected_status) in [
            ("", 422),
            ("   ", 422),
            ("---", 422),
            (oversized_name.as_str(), 422),
            ("../evil", 400),
            ("sub/name", 400),
            (".hidden", 400),
            ("a\\b", 400),
            ("bad\0null", 400),
        ] {
            app.post("/cp/assets/crop")
                .header("Accept", "application/json")
                .json(json!({
                    "path": "images/2026/harbor.png",
                    "crop": { "x": 0.0, "y": 0.0, "width": 1.0, "height": 1.0 },
                    "outputWidth": 40,
                    "outputHeight": 40,
                    "filename": bad_name
                }))
                .acting_as(&admin)
                .await
                .assert_status(expected_status);
        }

        // Oversized/punctuation-only filename fails fast with `invalid_filename` before decoding pixels.
        let fast_fail = app
            .post("/cp/assets/crop")
            .header("Accept", "application/json")
            .json(json!({
                "path": "images/2026/mark.svg",
                "crop": { "x": 0.0, "y": 0.0, "width": 1.0, "height": 1.0 },
                "outputWidth": 16,
                "outputHeight": 16,
                "filename": "---"
            }))
            .acting_as(&admin)
            .await;
        fast_fail.assert_status(422);
        let fast_fail_body: Value = fast_fail.json();
        assert_eq!(fast_fail_body["error"], "invalid_filename");

        Ok(())
    })
    .await
}
