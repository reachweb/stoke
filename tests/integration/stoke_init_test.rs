//! Integration tests for `stoke init` (`T3.7`) and `stoke skills:sync` (`T3.8`).

use std::fs;
use std::path::Path;

use app::console::ValidateCommandReport;
use laravel::Application;
use laravel::testing::prelude::*;
use stoke_core::scaffold::ScaffoldPreset;
use stoke_core::scaffold::skills::EMBEDDED_SKILLS;
use tempfile::TempDir;

fn build_cli_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("APP_URL", "http://localhost:8000"),
        ])
        .create()
}

#[tokio::test]
async fn stoke_init_all_three_presets_pass_strict_validate_with_zero_errors_and_warnings() {
    let host_dir = TempDir::new().expect("host temp dir");
    let app = build_cli_app(host_dir.path());

    for preset in ScaffoldPreset::ALL {
        let workspace = TempDir::new().expect("target workspace");
        let init_cmd = format!(
            "init --name \"Acme {} Studio\" --preset {} --path {}",
            preset,
            preset,
            workspace.path().display()
        );
        let init_res = app.command(&init_cmd).await;
        init_res
            .assert_successful()
            .assert_error_output_contains("Automatic stoke validate PASSED");

        // Run `stoke validate --strict --json` explicitly and assert exit 0, 0 errors, 0 warnings.
        let validate_cmd = format!(
            "validate --strict --json --path {}",
            workspace.path().display()
        );
        let val_res = app.command(&validate_cmd).await;
        val_res.assert_successful();

        let report: ValidateCommandReport =
            serde_json::from_str(val_res.output()).expect("valid validate --json output");
        assert!(
            report.valid,
            "preset {preset} failed strict validation: {:#?}",
            report.diagnostics
        );
        assert_eq!(report.error_count, 0, "preset {preset} errors: {:#?}", report.diagnostics);
        assert_eq!(
            report.warning_count, 0,
            "preset {preset} warnings: {:#?}",
            report.diagnostics
        );
        assert!(report.broken_links.is_empty());
        assert!(report.broken_images.is_empty());
        assert!(report.missing_alt_images.is_empty());
        assert!(
            report.checked_routes >= 4,
            "preset {preset} should render home, about, articles archive, and article show"
        );

        // Required core files from T3.7 + T3.8 must exist.
        let required_paths = [
            "config/stoke.yaml",
            "blueprints/collections/pages/page.yaml",
            "blueprints/collections/articles/article.yaml",
            "blueprints/globals/site.yaml",
            "fieldsets/seo.yaml",
            "blocks/hero.yaml",
            "blocks/callout.yaml",
            "templates/layouts/base.html",
            "templates/pages/home.html",
            "templates/articles/show.html",
            "templates/blocks/hero.html",
            "templates/blocks/callout.html",
            "package.json",
            "vite.config.js",
            "resources/css/site.css",
            "resources/js/site.js",
            "public/favicon.svg",
            "public/build/manifest.json",
            "public/build/assets/site-starter.css",
            "public/build/assets/site-starter.js",
            ".gitignore",
            ".mcp.json",
            "herd.yml",
            "stoke.lock",
            "AGENTS.md",
            "CLAUDE.md",
        ];
        for rel in required_paths {
            assert!(
                workspace.path().join(rel).is_file(),
                "preset {preset} missing required file {rel}"
            );
        }

        // Verify Laravel Herd config file.
        let herd_yml = fs::read_to_string(workspace.path().join("herd.yml")).unwrap();
        assert_eq!(herd_yml, "app_server:\n  command: stoke serve --port {{port}}\n");

        // Verify Vite+ + Tailwind CSS v4 public layout uses site vite() / asset(), responsive
        // header padding (`px-6 py-4`), and zero CP SPA bundles.
        let base_html =
            fs::read_to_string(workspace.path().join("templates/layouts/base.html")).unwrap();
        assert!(
            base_html.contains("vite('resources/css/site.css', 'resources/js/site.js')"),
            "default Vite+ preset layout must load site assets via vite()"
        );
        assert!(
            base_html.contains("asset('favicon.svg')"),
            "default layout must reference favicon via asset()"
        );
        assert!(
            !base_html.contains("/vendor/stoke-cp/")
                && !base_html.to_ascii_lowercase().contains("inertia"),
            "public layout must never inject Control Panel Inertia/React bundles"
        );
        assert!(
            !base_html.to_ascii_lowercase().contains("<script"),
            "base.html must not hardcode raw inline <script> tags"
        );

        let pkg_json: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(workspace.path().join("package.json")).unwrap(),
        )
        .expect("valid starter package.json");
        assert_eq!(pkg_json["scripts"]["dev"], "vp dev");
        assert_eq!(pkg_json["scripts"]["build"], "vp build");
        assert!(pkg_json["devDependencies"].get("vite-plus").is_some());
        assert!(pkg_json["devDependencies"].get("@tailwindcss/vite").is_some());
        assert!(pkg_json["devDependencies"].get("laravel-vite-plugin").is_some());
        assert!(base_html.contains("{{ seo_head() }}"));
        assert!(
            base_html.contains("px-6 py-4"),
            "starter header must keep non-overlapping horizontal and vertical padding"
        );
        let starter_css =
            fs::read_to_string(workspace.path().join("public/build/assets/site-starter.css"))
                .unwrap();
        assert!(starter_css.contains(".px-6 { padding-left: 1.5rem; padding-right: 1.5rem; }"));
        assert!(starter_css.contains(".py-4 { padding-top: 1rem; padding-bottom: 1rem; }"));

        // Verify starter templates retain V2.1 visual click-to-edit markers.
        let article_show_html =
            fs::read_to_string(workspace.path().join("templates/articles/show.html")).unwrap();
        assert!(article_show_html.contains("stoke_field('title')"));
        assert!(article_show_html.contains("stoke_field('body')"));
        let page_show_html =
            fs::read_to_string(workspace.path().join("templates/pages/show.html")).unwrap();
        assert!(page_show_html.contains("stoke_field('title')"));
        assert!(page_show_html.contains("stoke_field('summary')"));

        // Verify starter blueprints do not duplicate the Markdown body field.
        let article_bp = fs::read_to_string(
            workspace
                .path()
                .join("blueprints/collections/articles/article.yaml"),
        )
        .unwrap();
        assert!(
            !article_bp.contains("handle: body"),
            "starter article blueprint must not duplicate the Markdown document body"
        );
        let page_bp = fs::read_to_string(
            workspace
                .path()
                .join("blueprints/collections/pages/page.yaml"),
        )
        .unwrap();
        assert!(
            !page_bp.contains("handle: body"),
            "starter page blueprint must not duplicate the Markdown document body"
        );

        // Verify public starter site carries no Stoke branding in footer or site tagline.
        let site_global =
            fs::read_to_string(workspace.path().join("content/globals/site.yaml")).unwrap();
        assert!(
            !site_global.contains("Built with Stoke") && !site_global.contains("powered by Stoke"),
            "starter site global must not carry Stoke branding: {site_global}"
        );

        // Verify config/stoke.yaml derives canonical URL from APP_URL.
        let stoke_yaml = fs::read_to_string(workspace.path().join("config/stoke.yaml")).unwrap();
        assert!(stoke_yaml.contains("${APP_URL:-http://127.0.0.1:8000}"));

        // Verify starter .env.example includes default locale settings (`laravel-rust v0.5.0`).
        let env_example = fs::read_to_string(workspace.path().join(".env.example")).unwrap();
        assert!(env_example.contains("APP_LOCALE=en"));
        assert!(env_example.contains("APP_FALLBACK_LOCALE=en"));

        // Verify portable .mcp.json (`R3.1 §5.4`), AGENTS.md (<=150 lines), CLAUDE.md (<=30 lines).
        let mcp_json: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(workspace.path().join(".mcp.json")).unwrap(),
        )
        .expect("valid .mcp.json");
        assert_eq!(mcp_json["mcpServers"]["stoke"]["command"], "stoke");
        assert_eq!(mcp_json["mcpServers"]["stoke"]["args"][0], "mcp");
        assert!(mcp_json["mcpServers"]["stoke"].get("type").is_none());

        let agents_md = fs::read_to_string(workspace.path().join("AGENTS.md")).unwrap();
        assert!(agents_md.lines().count() <= 150);
        assert!(agents_md.contains("validate_project"));
        assert!(agents_md.contains("render_route_preview"));

        let claude_md = fs::read_to_string(workspace.path().join("CLAUDE.md")).unwrap();
        assert!(claude_md.starts_with("@AGENTS.md"));
        assert!(claude_md.lines().count() <= 30);

        for skill in EMBEDDED_SKILLS {
            assert!(
                workspace.path().join(skill.rel_path).is_file(),
                "preset {preset} missing skill {}",
                skill.rel_path
            );
        }
    }
}

#[tokio::test]
async fn stoke_init_is_non_destructive_by_default_and_overwrites_only_with_force() {
    let host_dir = TempDir::new().expect("host temp dir");
    let app = build_cli_app(host_dir.path());
    let workspace = TempDir::new().expect("target workspace");

    let sentinel = "# Custom Project AGENTS.md — Do Not Overwrite\n";
    fs::write(workspace.path().join("AGENTS.md"), sentinel).unwrap();

    // Without `--force`, existing AGENTS.md must remain intact.
    let first = app
        .command(&format!(
            "init --name \"Safe Site\" --preset minimal --path {}",
            workspace.path().display()
        ))
        .await;
    first.assert_successful();
    assert_eq!(
        fs::read_to_string(workspace.path().join("AGENTS.md")).unwrap(),
        sentinel
    );

    // With `--force`, AGENTS.md is overwritten with the generated template.
    let forced = app
        .command(&format!(
            "init --name \"Safe Site\" --preset minimal --force --path {}",
            workspace.path().display()
        ))
        .await;
    forced.assert_successful();
    let updated = fs::read_to_string(workspace.path().join("AGENTS.md")).unwrap();
    assert_ne!(updated, sentinel);
    assert!(updated.contains("Safe Site"));

    // Invalid preset fails cleanly with exit code 1.
    let bad = app
        .command(&format!(
            "init --preset invalid_preset --path {}",
            workspace.path().display()
        ))
        .await;
    bad.assert_exit_code(1);
}

#[tokio::test]
async fn skills_sync_checks_refreshes_outdated_skills_and_preserves_custom_skills() {
    let host_dir = TempDir::new().expect("host temp dir");
    let app = build_cli_app(host_dir.path());
    let workspace = TempDir::new().expect("target workspace");

    // 1. Fresh workspace: `--check` detects missing skills and exits 1.
    let check_missing = app
        .command(&format!(
            "skills:sync --check --path {}",
            workspace.path().display()
        ))
        .await;
    check_missing.assert_exit_code(1);

    // 2. Sync creates all 6 skills and preserves custom user skills.
    let custom_path = workspace.path().join(".agents/skills/my-custom/SKILL.md");
    fs::create_dir_all(custom_path.parent().unwrap()).unwrap();
    fs::write(
        &custom_path,
        "---\nname: my-custom\ndescription: Custom team skill.\n---\n# Custom\n",
    )
    .unwrap();

    let synced = app
        .command(&format!("skills:sync --path {}", workspace.path().display()))
        .await;
    synced.assert_successful();

    // 3. `--check` now exits 0.
    let check_clean = app
        .command(&format!(
            "skills:sync --check --path {}",
            workspace.path().display()
        ))
        .await;
    check_clean.assert_successful();

    // 4. Modify one Stoke skill -> `--check` exits 1, then `skills:sync` restores it.
    let target_skill = workspace.path().join(EMBEDDED_SKILLS[0].rel_path);
    fs::write(&target_skill, "outdated skill body\n").unwrap();

    let check_stale = app
        .command(&format!(
            "skills:sync --check --path {}",
            workspace.path().display()
        ))
        .await;
    check_stale.assert_exit_code(1);

    let refreshed = app
        .command(&format!("skills:sync --path {}", workspace.path().display()))
        .await;
    refreshed.assert_successful();
    assert_eq!(
        fs::read_to_string(&target_skill).unwrap(),
        EMBEDDED_SKILLS[0].content
    );
    assert!(custom_path.is_file(), "custom user skill must remain untouched");
}

#[laravel::test]
async fn starter_site_uses_app_url_for_canonical_and_og_url_tags() -> laravel::Result<()> {
    let workspace = TempDir::new().expect("target workspace");
    let opts = stoke_core::scaffold::ScaffoldOptions {
        name: "Fieldnotes".to_owned(),
        preset: ScaffoldPreset::Editorial,
        frontend: stoke_core::scaffold::ScaffoldFrontend::default(),
        force: false,
    };
    stoke_core::scaffold::init_workspace(workspace.path(), &opts).expect("init workspace");

    let app = app::app::configure_with_root(workspace.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("APP_URL", "https://fieldnotes.test"),
        ])
        .create();

    let home = app.get("/").await;
    home.assert_ok();
    let html = home.text();
    assert!(
        html.contains(r#"<link rel="canonical" href="https://fieldnotes.test/">"#),
        "expected canonical URL to reflect APP_URL, got:\n{html}"
    );
    assert!(
        html.contains(r#"<meta property="og:url" content="https://fieldnotes.test/">"#),
        "expected og:url to reflect APP_URL, got:\n{html}"
    );
    assert!(
        !html.contains("http://localhost:8000"),
        "rendered starter page must not hardcode http://localhost:8000:\n{html}"
    );
    assert!(
        !html.contains("Built with Stoke"),
        "rendered starter page must not include Stoke footer branding:\n{html}"
    );

    let article = app.get("/articles/welcome-to-stoke").await;
    article.assert_ok();
    let article_html = article.text();
    assert!(
        article_html.contains(
            r#"<link rel="canonical" href="https://fieldnotes.test/articles/welcome-to-stoke">"#
        ),
        "expected article canonical URL to reflect APP_URL, got:\n{article_html}"
    );

    Ok(())
}

#[tokio::test]
async fn stoke_init_frontend_none_scaffolds_zero_node_static_css_workspace() {
    let host_dir = TempDir::new().expect("host temp dir");
    let app = build_cli_app(host_dir.path());
    let workspace = TempDir::new().expect("static workspace");

    let init_res = app
        .command(&format!(
            "init --name \"Static Notes\" --preset editorial --frontend none --path {}",
            workspace.path().display()
        ))
        .await;
    init_res
        .assert_successful()
        .assert_error_output_contains("Automatic stoke validate PASSED");

    assert!(workspace.path().join("package.json").is_file());
    assert!(workspace.path().join("package-lock.json").is_file());
    assert!(workspace.path().join("scripts/install-stoke.sh").is_file());
    assert!(!workspace.path().join("vite.config.js").exists());
    assert!(!workspace.path().join("public/build/manifest.json").exists());
    assert!(workspace.path().join("public/css/site.css").is_file());
    assert!(workspace.path().join("public/favicon.svg").is_file());
    assert!(
        !stoke_core::scaffold::workspace_has_vite_frontend(workspace.path()),
        "default --frontend none workspace must not be misclassified as Vite"
    );

    let pkg: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(workspace.path().join("package.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(pkg["name"], "static-notes");
    assert_eq!(pkg["scripts"]["build"], "sh scripts/install-stoke.sh");
    assert_eq!(pkg["scripts"]["build:cloud"], "sh scripts/install-stoke.sh");
    assert_eq!(pkg["scripts"]["start"], "./bin/stoke serve --worker");
    assert!(pkg.get("dependencies").is_none());
    assert!(pkg.get("devDependencies").is_none());

    // Passing `--deploy none` opts out of Laravel Cloud helpers and leaves zero `package.json`.
    let bare_ws = TempDir::new().expect("bare static workspace");
    app.command(&format!(
        "init --name \"Bare Notes\" --preset minimal --frontend none --deploy none --path {}",
        bare_ws.path().display()
    ))
    .await
    .assert_successful();
    assert!(!bare_ws.path().join("package.json").exists());
    assert!(!bare_ws.path().join("package-lock.json").exists());
    assert!(!bare_ws.path().join("scripts/install-stoke.sh").exists());
    assert!(!bare_ws.path().join("docs/LARAVEL_CLOUD.md").exists());

    let base_html =
        fs::read_to_string(workspace.path().join("templates/layouts/base.html")).unwrap();
    assert!(base_html.contains("asset('css/site.css')"));
    assert!(!base_html.contains("vite("));
    assert!(!base_html.to_ascii_lowercase().contains("<script"));

    let val_res = app
        .command(&format!(
            "validate --strict --json --path {}",
            workspace.path().display()
        ))
        .await;
    val_res.assert_successful();
    let report: ValidateCommandReport =
        serde_json::from_str(val_res.output()).expect("valid validate JSON");
    assert!(report.valid);
    assert_eq!(report.error_count, 0);
    assert_eq!(report.warning_count, 0);
}

#[laravel::test]
async fn stoke_init_writes_local_env_and_env_example_without_overwriting_existing_env()
-> laravel::Result<()> {
    let workspace = TempDir::new().expect("target workspace");
    let opts = stoke_core::scaffold::ScaffoldOptions {
        name: "Fresh \"Local\" Site".to_owned(),
        preset: ScaffoldPreset::Minimal,
        frontend: stoke_core::scaffold::ScaffoldFrontend::Vite,
        force: false,
    };
    let report = stoke_core::scaffold::init_workspace(workspace.path(), &opts)
        .expect("init workspace");
    assert!(report.created.iter().any(|p| p == ".env"));
    assert!(report.created.iter().any(|p| p == ".env.example"));

    let env_raw = fs::read_to_string(workspace.path().join(".env"))
        .expect("stoke init must create a local .env");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(workspace.path().join(".env"))
            .expect("stat .env")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "scaffolded .env must be owner-only (0600)");
    }
    let example_raw = fs::read_to_string(workspace.path().join(".env.example"))
        .expect("stoke init must create .env.example");
    assert!(env_raw.contains("APP_ENV=local"));
    assert!(env_raw.contains("DB_CONNECTION=sqlite"));
    assert!(env_raw.contains("DB_DATABASE=storage/stoke.sqlite"));
    assert!(example_raw.contains("APP_KEY=\n"));

    // Parse generated `.env` pairs and verify APP_KEY is a valid 32-byte base64 key.
    let mut env_pairs: Vec<(String, String)> = Vec::new();
    for line in env_raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            env_pairs.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    let app_key = env_pairs
        .iter()
        .find(|(k, _)| k == "APP_KEY")
        .map(|(_, v)| v.as_str())
        .expect("APP_KEY present in .env");
    let key_b64 = app_key
        .strip_prefix("base64:")
        .expect("APP_KEY must have base64: prefix");
    assert!(
        !key_b64.is_empty(),
        "generated APP_KEY must not be empty"
    );

    // Boot using ONLY the scaffolded `.env` (no test fallbacks) -> migrate & public GET `/` succeed.
    let app = app::app::configure_with_root(workspace.path())
        .replace_env(laravel::config::Env::from_iter(env_pairs))
        .create();
    app.command("migrate --force").await.assert_successful();
    app.get("/").await.assert_ok();
    assert!(
        workspace.path().join("storage/stoke.sqlite").is_file(),
        "migrate must create storage/stoke.sqlite configured in .env"
    );

    // Never overwrite an existing `.env`, even when `--force` is passed.
    let sentinel = "APP_ENV=local\nAPP_KEY=base64:KEEP_MY_EXISTING_SECRET_KEY_1234567890=\n";
    fs::write(workspace.path().join(".env"), sentinel).unwrap();
    let forced = stoke_core::scaffold::init_workspace(
        workspace.path(),
        &stoke_core::scaffold::ScaffoldOptions {
            force: true,
            ..opts
        },
    )
    .expect("forced init");
    assert!(forced.skipped.iter().any(|p| p == ".env"));
    assert!(!forced.overwritten.iter().any(|p| p == ".env"));
    assert_eq!(
        fs::read_to_string(workspace.path().join(".env")).unwrap(),
        sentinel,
        "stoke init --force must never overwrite an existing .env"
    );

    // Production without APP_KEY / STOKE_MEDIA_SIGNING_KEY remains strictly fail-closed.
    let prod_app = app::app::configure_with_root(workspace.path())
        .replace_env(laravel::config::Env::from_iter([
            ("APP_ENV", "production"),
            ("APP_DEBUG", "false"),
        ]))
        .create();
    assert!(
        prod_app.boot().await.is_err(),
        "production boot without APP_KEY must remain fail-closed"
    );

    Ok(())
}

#[laravel::test]
async fn cloned_starter_without_vite_manifest_shows_local_diagnostic_and_generic_500_in_prod()
-> laravel::Result<()> {
    let workspace = TempDir::new().expect("target workspace");
    let opts = stoke_core::scaffold::ScaffoldOptions {
        name: "Cloned Starter".to_owned(),
        preset: ScaffoldPreset::Minimal,
        frontend: stoke_core::scaffold::ScaffoldFrontend::Vite,
        force: false,
    };
    stoke_core::scaffold::init_workspace(workspace.path(), &opts).expect("init workspace");

    // Starter README.md documents fresh-clone setup (`npm install && npm run build`).
    let readme = fs::read_to_string(workspace.path().join("README.md"))
        .expect("starter site must include README.md");
    assert!(readme.contains("npm install"));
    assert!(readme.contains("npm run build"));

    // Starter package.json declares the required Node.js engine range for Vite+.
    let pkg: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(workspace.path().join("package.json")).expect("read package.json"),
    )
    .expect("valid starter package.json");
    assert_eq!(
        pkg["engines"]["node"],
        "^22.18.0 || ^24.11.0 || >=26.0.0"
    );

    // Starter vite.config.js ignores `.claude/**` (and `.agents/**`) for both fmt and lint,
    // and `.gitignore` ignores `.claude/settings.local.json`.
    let vite_cfg =
        fs::read_to_string(workspace.path().join("vite.config.js")).expect("read vite.config.js");
    assert_eq!(
        vite_cfg.matches("'.claude/**'").count(),
        2,
        "vite.config.js must ignore .claude/** in both fmt and lint"
    );
    let gitignore =
        fs::read_to_string(workspace.path().join(".gitignore")).expect("read .gitignore");
    assert!(gitignore.contains(".claude/settings.local.json"));

    // Starter AGENTS.md fieldtype count stays in sync with `FieldType::ALL.len()` (20).
    let agents_md =
        fs::read_to_string(workspace.path().join("AGENTS.md")).expect("read AGENTS.md");
    let expected_ft_count = format!("{} fieldtypes", stoke_core::schema::FieldType::ALL.len());
    assert!(
        agents_md.contains(&expected_ft_count),
        "starter AGENTS.md must mention '{expected_ft_count}', got:\n{agents_md}"
    );
    assert!(!agents_md.contains("18 fieldtypes"));

    // Simulate a fresh `git clone` where gitignored `public/build/` is absent.
    fs::remove_dir_all(workspace.path().join("public/build")).expect("remove public/build");

    // Local mode: clear styled diagnostic page explaining how to build or run Vite+.
    let local_app = app::app::configure_with_root(workspace.path())
        .replace_env(laravel::config::Env::from_iter([
            ("APP_ENV", "local"),
            ("APP_DEBUG", "true"),
            ("APP_URL", "http://127.0.0.1:8000"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CACHE_STORE", "memory"),
            ("SESSION_DRIVER", "cookie"),
        ]))
        .create();
    let local_resp = local_app.get("/").await;
    local_resp.assert_status(500);
    let local_body = local_resp.text();
    assert!(
        local_body.contains("Frontend assets haven't been built yet"),
        "local missing-Vite response must show actionable diagnostic page, got:\n{local_body}"
    );
    assert!(local_body.contains("npm install"));
    assert!(local_body.contains("npm run build"));
    assert!(local_body.contains("stoke dev"));

    // Production mode: generic 500 fallback with zero internal Vite/build hint leakage.
    let prod_app = app::app::configure_with_root(workspace.path())
        .replace_env(laravel::config::Env::from_iter([
            ("APP_ENV", "production"),
            ("APP_DEBUG", "false"),
            ("APP_URL", "https://example.com"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CACHE_STORE", "memory"),
            ("SESSION_DRIVER", "cookie"),
        ]))
        .create();
    let prod_resp = prod_app.get("/").await;
    prod_resp.assert_status(500);
    let prod_body = prod_resp.text();
    assert!(prod_body.contains("Something went wrong while rendering this page."));
    assert!(
        !prod_body.contains("npm run build") && !prod_body.contains("manifest.json"),
        "production 500 must never leak local Vite/build diagnostics:\n{prod_body}"
    );

    Ok(())
}

#[laravel::test]
async fn starter_presets_render_callout_and_feature_grid_markdown_without_raw_json()
-> laravel::Result<()> {
    for preset in ScaffoldPreset::ALL {
        for frontend in stoke_core::scaffold::ScaffoldFrontend::ALL {
            let workspace = TempDir::new().expect("target workspace");
            let opts = stoke_core::scaffold::ScaffoldOptions {
                name: format!("Render {preset} {frontend}"),
                preset,
                frontend,
                force: false,
            };
            stoke_core::scaffold::init_workspace(workspace.path(), &opts)
                .expect("init workspace");

            let app = app::app::configure_with_root(workspace.path())
                .for_testing(env!("CARGO_MANIFEST_DIR"))
                .with_envs([
                    ("DB_CONNECTION", "sqlite"),
                    ("DATABASE_URL", "sqlite::memory:"),
                    ("APP_URL", "http://127.0.0.1:8000"),
                ])
                .create();

            let mut routes = vec!["/", "/about", "/articles", "/articles/welcome-to-stoke"];
            if matches!(preset, ScaffoldPreset::Editorial | ScaffoldPreset::Agency) {
                routes.extend(["/tags", "/tags/guides"]);
            }
            if preset == ScaffoldPreset::Agency {
                routes.extend(["/work", "/work/northstar-relaunch"]);
            }

            for uri in routes {
                let resp = app.get(uri).await;
                resp.assert_ok();
                let html = resp.text();
                assert!(
                    !html.contains("\"plain_text\"")
                        && !html.contains("&quot;plain_text&quot;")
                        && !html.contains("\"html\":")
                        && !html.contains("&quot;html&quot;:"),
                    "preset {preset}/{frontend} route {uri} leaked raw augmented Markdown JSON:\n{html}"
                );

                if uri == "/" {
                    assert!(
                        html.contains("<code>stoke validate --strict</code>"),
                        "preset {preset}/{frontend} homepage callout must render Markdown HTML:\n{html}"
                    );
                    if preset == ScaffoldPreset::Agency {
                        assert!(
                            html.contains("<strong>Zero-JS public pages:</strong>"),
                            "agency homepage feature_grid must render Markdown list HTML:\n{html}"
                        );
                    }
                }
            }
        }
    }

    Ok(())
}

#[tokio::test]
async fn cli_version_and_help_report_stoke_brand_and_version() {
    let expected_banner = format!("Stoke {}", env!("CARGO_PKG_VERSION"));
    let bin = env!("CARGO_BIN_EXE_stoke");
    let scratch = TempDir::new().expect("temp dir");

    for flag in ["--version", "-V"] {
        let out = std::process::Command::new(bin)
            .arg(flag)
            .current_dir(scratch.path())
            .output()
            .expect("run stoke version");
        assert!(out.status.success(), "{flag} exited with {:?}", out.status);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            stdout.trim(),
            expected_banner,
            "stoke {flag} must print Stoke version banner, got: {stdout:?}"
        );
        assert!(!stdout.contains("Laravel for Rust"));
    }

    // Bare `stoke` and top-level `--help`/`-h` must print the branded command list cleanly
    // outside a configured site (no `.env`, no `APP_KEY`, even with `APP_ENV=production`)
    // instead of falling into `default_to_serve` and failing closed on missing signing keys.
    for args in [&[][..], &["--help"][..], &["-h"][..]] {
        let out = std::process::Command::new(bin)
            .args(args)
            .env_remove("APP_ENV")
            .env_remove("APP_KEY")
            .env_remove("STOKE_MEDIA_SIGNING_KEY")
            .current_dir(scratch.path())
            .output()
            .expect("run stoke bare/help");
        assert!(
            out.status.success(),
            "stoke {args:?} failed with {:?}: stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let first_line = stdout.lines().next().unwrap_or("");
        assert_eq!(
            first_line.trim(),
            expected_banner,
            "stoke {args:?} first line must be Stoke version banner, got: {first_line:?}"
        );
        assert!(stdout.contains("Usage: stoke [OPTIONS] <COMMAND>"));
        assert!(stdout.contains("serve"));
        assert!(stdout.contains("init"));
        assert!(stdout.contains("migrate"));
        assert!(!stdout.contains("Laravel for Rust"));
        assert!(
            out.stderr.is_empty(),
            "stoke {args:?} must not emit errors on stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Explicit `stoke serve` outside a configured site must remain strictly fail-closed.
    let serve_out = std::process::Command::new(bin)
        .arg("serve")
        .env("APP_ENV", "production")
        .env_remove("APP_KEY")
        .env_remove("STOKE_MEDIA_SIGNING_KEY")
        .current_dir(scratch.path())
        .output()
        .expect("run stoke serve without APP_KEY");
    assert!(
        !serve_out.status.success(),
        "stoke serve without APP_KEY in production must still fail closed"
    );
    let serve_stderr = String::from_utf8_lossy(&serve_out.stderr);
    assert!(
        serve_stderr.contains("STOKE_MEDIA_SIGNING_KEY or APP_KEY must be configured"),
        "expected fail-closed signing key error on stderr, got: {serve_stderr}"
    );

    let app = build_cli_app(scratch.path());
    for cmd in ["help", "list"] {
        let res = app.command(cmd).await;
        res.assert_successful();
        let output = res.output();
        let first_line = output.lines().next().unwrap_or("");
        assert_eq!(
            first_line.trim(),
            expected_banner,
            "stoke {cmd} first line must be Stoke version banner, got: {first_line:?}"
        );
        assert!(!output.contains("Laravel for Rust"));
    }

    let sub_help = app.command("help serve").await;
    sub_help.assert_successful();
    assert!(sub_help.output().contains("Serve the application"));
}

#[tokio::test]
async fn cli_fails_gracefully_on_unknown_commands_bad_flags_and_supports_verbose_errors() {
    let bin = env!("CARGO_BIN_EXE_stoke");
    let scratch = TempDir::new().expect("scratch dir");

    // 1. Unknown command outside a configured site (no `.env`, production default, no `APP_KEY`)
    //    must immediately report `unknown command` with exit code 2 — never booting
    //    `StokeCoreProvider` or dumping `Unhandled server error` / `frames=`.
    let unknown = std::process::Command::new(bin)
        .arg("something")
        .env_remove("APP_ENV")
        .env_remove("APP_KEY")
        .env_remove("STOKE_MEDIA_SIGNING_KEY")
        .env("NO_COLOR", "1")
        .current_dir(scratch.path())
        .output()
        .expect("run stoke something");
    assert_eq!(unknown.status.code(), Some(2));
    assert!(unknown.stdout.is_empty(), "unknown command must not write stdout");
    let unknown_stderr = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        unknown_stderr.contains("unknown command `something`"),
        "got: {unknown_stderr}"
    );
    assert!(
        unknown_stderr.contains("Usage: stoke [OPTIONS] <COMMAND>"),
        "got: {unknown_stderr}"
    );
    assert!(!unknown_stderr.contains("StokeCoreProvider"));
    assert!(!unknown_stderr.contains("Unhandled server error"));
    assert!(!unknown_stderr.contains("frames="));
    assert!(!unknown_stderr.contains("did you mean"));

    // 2. Close typos suggest the matching command without booting providers.
    for (typo, expected) in [
        ("serv", "serve"),
        ("valdiate", "validate"),
        ("ai:stauts", "ai:status"),
    ] {
        let out = std::process::Command::new(bin)
            .arg(typo)
            .env_remove("APP_ENV")
            .env_remove("APP_KEY")
            .env_remove("STOKE_MEDIA_SIGNING_KEY")
            .env("NO_COLOR", "1")
            .current_dir(scratch.path())
            .output()
            .expect("run stoke typo");
        assert_eq!(out.status.code(), Some(2));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&format!("unknown command `{typo}` (did you mean `{expected}`?)")),
            "typo {typo} expected suggestion {expected}, got: {stderr}"
        );
    }

    // 3. Unknown top-level flags, subcommand flags, `--`, and `-q`/`-v` conflicts fail cleanly
    //    with exit code 2 and branded `Usage: stoke ...` (never `Usage: app ...`).
    for (args, expected_err, expected_usage) in [
        (
            &["--unknown-flag"][..],
            "unexpected argument `--unknown-flag`",
            "Usage: stoke [OPTIONS] <COMMAND>",
        ),
        (
            &["--unknown", "serve"][..],
            "unexpected argument `--unknown`",
            "Usage: stoke [OPTIONS] <COMMAND>",
        ),
        (
            &["bogus", "serve"][..],
            "unknown command `bogus`",
            "Usage: stoke [OPTIONS] <COMMAND>",
        ),
        (
            &["bogus", "serve", "--help"][..],
            "unknown command `bogus`",
            "Usage: stoke [OPTIONS] <COMMAND>",
        ),
        (
            &["serve", "--bogus"][..],
            "unexpected argument `--bogus`",
            "Usage: stoke serve [OPTIONS]",
        ),
        (
            &["-q", "-v", "serve"][..],
            "argument `--quiet` can't be used with `--verbose`",
            "Usage: stoke [OPTIONS] <COMMAND>",
        ),
        (
            &["-q", "serve", "-v"][..],
            "argument `--quiet` can't be used with `--verbose`",
            "Usage: stoke serve [OPTIONS]",
        ),
        (
            &["--"][..],
            "a command is required",
            "Usage: stoke [OPTIONS] <COMMAND>",
        ),
    ] {
        let out = std::process::Command::new(bin)
            .args(args)
            .env_remove("APP_ENV")
            .env_remove("APP_KEY")
            .env_remove("STOKE_MEDIA_SIGNING_KEY")
            .env("NO_COLOR", "1")
            .current_dir(scratch.path())
            .output()
            .expect("run invalid cli invocation");
        assert_eq!(
            out.status.code(),
            Some(2),
            "args {args:?} stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(expected_err),
            "args {args:?} expected {expected_err:?}, got: {stderr}"
        );
        assert!(
            stderr.contains(expected_usage),
            "args {args:?} expected {expected_usage:?}, got: {stderr}"
        );
        assert!(
            !stderr.contains("Usage: app ") && !stderr.contains("StokeCoreProvider"),
            "args {args:?} leaked internal text: {stderr}"
        );
    }

    // 4. Subcommand `--help`, `help <cmd>`, and `help <typo>` work cleanly outside a site
    //    (even when `config/stoke.yaml` is broken!).
    let broken_dir = TempDir::new().expect("broken dir");
    fs::create_dir_all(broken_dir.path().join("config")).unwrap();
    fs::write(
        broken_dir.path().join("config/stoke.yaml"),
        "not: [valid: yaml",
    )
    .unwrap();
    for args in [&["serve", "--help"][..], &["help", "serve"][..]] {
        let out = std::process::Command::new(bin)
            .args(args)
            .env_remove("APP_ENV")
            .env_remove("APP_KEY")
            .env_remove("STOKE_MEDIA_SIGNING_KEY")
            .current_dir(broken_dir.path())
            .output()
            .expect("run subcommand help");
        assert!(out.status.success(), "args {args:?} failed");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("Usage: stoke serve [OPTIONS]"), "got: {stdout}");
    }
    let help_typo = std::process::Command::new(bin)
        .args(["help", "serv"])
        .env("NO_COLOR", "1")
        .current_dir(broken_dir.path())
        .output()
        .expect("run stoke help serv");
    assert_eq!(help_typo.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&help_typo.stderr)
            .contains("unknown command `serv` (did you mean `serve`?)")
    );

    // 5. Fail-closed `stoke serve` outside a site reports a clean error + hint (no stack trace
    //    or provider wrapper), and `-v` / `--verbose` reveals diagnostic `Details:`.
    let serve_default = std::process::Command::new(bin)
        .arg("serve")
        .env_remove("APP_ENV")
        .env_remove("APP_KEY")
        .env_remove("STOKE_MEDIA_SIGNING_KEY")
        .env("NO_COLOR", "1")
        .current_dir(scratch.path())
        .output()
        .expect("run stoke serve default");
    assert_eq!(serve_default.status.code(), Some(1));
    let serve_default_stderr = String::from_utf8_lossy(&serve_default.stderr);
    assert!(serve_default_stderr.contains("STOKE_MEDIA_SIGNING_KEY or APP_KEY must be configured"));
    assert!(serve_default_stderr.contains("does not look like a Stoke site"));
    assert!(!serve_default_stderr.contains("StokeCoreProvider"));
    assert!(!serve_default_stderr.contains("Unhandled server error"));
    assert!(!serve_default_stderr.contains("Details:"));

    let serve_verbose = std::process::Command::new(bin)
        .args(["-v", "serve"])
        .env_remove("APP_ENV")
        .env_remove("APP_KEY")
        .env_remove("STOKE_MEDIA_SIGNING_KEY")
        .env("NO_COLOR", "1")
        .current_dir(scratch.path())
        .output()
        .expect("run stoke -v serve");
    assert_eq!(serve_verbose.status.code(), Some(1));
    let serve_verbose_stderr = String::from_utf8_lossy(&serve_verbose.stderr);
    assert!(serve_verbose_stderr.contains("Details:"));
    assert!(serve_verbose_stderr.contains("APP_ENV: production (default)"));
    assert!(serve_verbose_stderr.contains("APP_KEY: unset"));

    // `reverb:start --path /ws` passes a URL prefix (not a workspace directory override) and must
    // still fail closed in production when APP_KEY / STOKE_MEDIA_SIGNING_KEY are unset.
    let reverb_out = std::process::Command::new(bin)
        .args(["reverb:start", "--path", "/ws"])
        .env_remove("APP_ENV")
        .env_remove("APP_KEY")
        .env_remove("STOKE_MEDIA_SIGNING_KEY")
        .env("NO_COLOR", "1")
        .current_dir(scratch.path())
        .output()
        .expect("run stoke reverb:start --path /ws");
    assert_eq!(reverb_out.status.code(), Some(1));
    let reverb_stderr = String::from_utf8_lossy(&reverb_out.stderr);
    assert!(
        reverb_stderr.contains("STOKE_MEDIA_SIGNING_KEY or APP_KEY must be configured"),
        "reverb:start --path must remain fail-closed without APP_KEY, got: {reverb_stderr}"
    );

    // 6. Runtime CLI failures (`migrate:status` with unconfigured DB) stay concise by default,
    //    suppress the hint under `-q`, print `Details:` under `-v`, and include `backtrace:` under `-vv`.
    let rt_default = std::process::Command::new(bin)
        .arg("migrate:status")
        .env("APP_ENV", "local")
        .env_remove("DATABASE_URL")
        .env_remove("DB_CONNECTION")
        .env_remove("DB_DATABASE")
        .env("NO_COLOR", "1")
        .current_dir(scratch.path())
        .output()
        .expect("run stoke migrate:status default");
    assert_eq!(rt_default.status.code(), Some(1));
    let rt_default_stderr = String::from_utf8_lossy(&rt_default.stderr);
    assert!(!rt_default_stderr.contains("Unhandled server error"));
    assert!(!rt_default_stderr.contains("frames="));
    assert!(
        rt_default_stderr.contains("Run with -v for full error details"),
        "expected -v hint, got: {rt_default_stderr}"
    );

    let rt_quiet = std::process::Command::new(bin)
        .args(["-q", "migrate:status"])
        .env("APP_ENV", "local")
        .env_remove("DATABASE_URL")
        .env_remove("DB_CONNECTION")
        .env_remove("DB_DATABASE")
        .env("NO_COLOR", "1")
        .current_dir(scratch.path())
        .output()
        .expect("run stoke -q migrate:status");
    assert_eq!(rt_quiet.status.code(), Some(1));
    let rt_quiet_stderr = String::from_utf8_lossy(&rt_quiet.stderr);
    assert!(!rt_quiet_stderr.contains("Run with -v"));
    assert!(!rt_quiet_stderr.contains("Unhandled server error"));

    let rt_verbose = std::process::Command::new(bin)
        .args(["-v", "migrate:status"])
        .env("APP_ENV", "local")
        .env_remove("DATABASE_URL")
        .env_remove("DB_CONNECTION")
        .env_remove("DB_DATABASE")
        .env("NO_COLOR", "1")
        .current_dir(scratch.path())
        .output()
        .expect("run stoke -v migrate:status");
    assert_eq!(rt_verbose.status.code(), Some(1));
    let rt_verbose_stderr = String::from_utf8_lossy(&rt_verbose.stderr);
    assert!(rt_verbose_stderr.contains("Details:"), "got: {rt_verbose_stderr}");
    assert!(rt_verbose_stderr.contains("type:"), "got: {rt_verbose_stderr}");
    assert!(!rt_verbose_stderr.contains("backtrace:"));

    let rt_very_verbose = std::process::Command::new(bin)
        .args(["-vv", "migrate:status"])
        .env("APP_ENV", "local")
        .env_remove("DATABASE_URL")
        .env_remove("DB_CONNECTION")
        .env_remove("DB_DATABASE")
        .env("NO_COLOR", "1")
        .current_dir(scratch.path())
        .output()
        .expect("run stoke -vv migrate:status");
    assert_eq!(rt_very_verbose.status.code(), Some(1));
    let rt_vv_stderr = String::from_utf8_lossy(&rt_very_verbose.stderr);
    assert!(rt_vv_stderr.contains("Details:"), "got: {rt_vv_stderr}");
    assert!(rt_vv_stderr.contains("backtrace:"), "got: {rt_vv_stderr}");
}

fn parse_scaffolded_env_pairs(workspace: &Path) -> Vec<(String, String)> {
    let env_raw = fs::read_to_string(workspace.join(".env")).expect("read scaffolded .env");
    let mut pairs = Vec::new();
    for line in env_raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let val = v.trim();
            let unquoted = val
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(val);
            pairs.push((k.trim().to_owned(), unquoted.to_owned()));
        }
    }
    pairs
}

#[laravel::test]
async fn stoke_new_interactive_creates_missing_folder_explains_presets_and_seeds_admin()
-> laravel::Result<()> {
    let host_dir = TempDir::new().expect("host temp dir");
    let parent_dir = TempDir::new().expect("parent temp dir");
    let target = parent_dir.path().join("fieldnotes-journal");
    assert!(!target.exists());

    let cli_app = build_cli_app(host_dir.path());
    let target_str = target.to_string_lossy().into_owned();

    let res = cli_app
        .command_args(["new", &target_str])
        .expects_question("What is the name of your website?", "Fieldnotes Journal")
        .expects_choice(
            "Which starter preset would you like to use?",
            ScaffoldPreset::Editorial,
        )
        .expects_confirmation("Would you like to create an admin account?", true)
        .expects_question("Admin name", "Ada Lovelace")
        .expects_question("Admin email", "Ada@Fieldnotes.Test")
        .expects_password("Admin password", "StrongNewSitePass2026!")
        .await;
    res.assert_successful();

    let stderr = res.error_output();
    assert!(
        stderr.contains("Starter presets"),
        "expected preset overview note before selection, got:\n{stderr}"
    );
    for preset in ScaffoldPreset::ALL {
        assert!(
            stderr.contains(preset.title()) && stderr.contains(preset.description()),
            "expected preset {} explanation in output, got:\n{stderr}",
            preset.title()
        );
    }
    assert!(
        stderr.contains("Ada Lovelace") && stderr.contains("ada@fieldnotes.test"),
        "expected admin summary on stderr, got:\n{stderr}"
    );
    assert!(
        !stderr.contains("StrongNewSitePass2026!"),
        "plaintext admin password must never appear in CLI output:\n{stderr}"
    );

    assert!(target.join("config/stoke.yaml").is_file());
    assert!(target.join(".env").is_file());
    assert!(target.join("storage/stoke.sqlite").is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let db_mode = fs::metadata(target.join("storage/stoke.sqlite"))
            .expect("stat sqlite")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            db_mode, 0o600,
            "newly migrated storage/stoke.sqlite should be owner-only (0600)"
        );
    }

    // Boot the newly created site using ONLY its scaffolded `.env` (no test DB overrides)
    // and verify both the editorial public site and CP sign-in with the created super-admin.
    let env_pairs = parse_scaffolded_env_pairs(&target);
    let site_app = app::app::configure_with_root(&target)
        .replace_env(laravel::config::Env::from_iter(env_pairs))
        .create();

    let home = site_app.get("/").await;
    home.assert_ok();
    assert!(
        home.text().contains("Fieldnotes Journal"),
        "homepage should reflect chosen website name"
    );
    site_app.get("/tags").await.assert_ok();

    // Admin already exists, so `/cp/login` renders directly instead of redirecting to `/cp/setup`.
    site_app.get("/cp/login").await.assert_ok();

    site_app
        .post("/cp/login")
        .form([
            ("email", "ada@fieldnotes.test"),
            ("password", "StrongNewSitePass2026!"),
        ])
        .await
        .assert_redirect()
        .assert_authenticated();

    site_app
        .scope(async || -> laravel::Result<()> {
            let user = app::models::User::query()
                .filter(app::models::User::email.eq("ada@fieldnotes.test"))
                .first()
                .await?
                .expect("created admin user");
            assert_eq!(user.name, "Ada Lovelace");
            assert!(user.is_super_admin);

            let audit = app::models::AuditLog::query()
                .filter(app::models::AuditLog::action.eq("cli.user.create"))
                .first()
                .await?
                .expect("cli.user.create audit row");
            assert!(
                !audit
                    .diff_summary
                    .as_deref()
                    .unwrap_or_default()
                    .contains("StrongNewSitePass2026!")
            );
            Ok(())
        })
        .await?;

    Ok(())
}

#[laravel::test]
async fn stoke_new_uses_existing_empty_folder_and_supports_declining_admin()
-> laravel::Result<()> {
    let host_dir = TempDir::new().expect("host temp dir");
    let target = TempDir::new().expect("existing empty target dir");

    let cli_app = build_cli_app(host_dir.path());
    let target_str = target.path().to_string_lossy().into_owned();

    let res = cli_app
        .command_args(["new", &target_str])
        .expects_question("What is the name of your website?", "Northstar Studio")
        .expects_choice(
            "Which starter preset would you like to use?",
            ScaffoldPreset::Agency,
        )
        .expects_confirmation("Would you like to create an admin account?", false)
        .await;
    res.assert_successful();
    res.assert_error_output_contains("stoke user:create --super");

    let env_pairs = parse_scaffolded_env_pairs(target.path());
    let site_app = app::app::configure_with_root(target.path())
        .replace_env(laravel::config::Env::from_iter(env_pairs))
        .create();

    let home = site_app.get("/").await;
    home.assert_ok();
    assert!(home.text().contains("Northstar Studio"));
    site_app.get("/work").await.assert_ok();

    // Migrations ran even without an admin account, so `/cp/login` redirects cleanly to `/cp/setup`
    // and `/cp/setup` renders 200 OK instead of 503 migrations-required.
    let login_resp = site_app.get("/cp/login").await;
    login_resp.assert_redirect();
    assert!(
        login_resp
            .header("location")
            .is_some_and(|loc| loc.ends_with("/cp/setup")),
        "expected /cp/login to redirect to /cp/setup, got: {:?}",
        login_resp.header("location")
    );
    site_app.get("/cp/setup").await.assert_ok();

    Ok(())
}

#[tokio::test]
async fn stoke_new_aborts_on_non_empty_folder_or_file_before_prompting() {
    let host_dir = TempDir::new().expect("host temp dir");
    let cli_app = build_cli_app(host_dir.path());

    // 1. Directory containing a regular file -> aborts immediately with zero prompts.
    let non_empty = TempDir::new().expect("non-empty dir");
    let sentinel = "do not touch\n";
    fs::write(non_empty.path().join("existing.txt"), sentinel).unwrap();
    let non_empty_str = non_empty.path().to_string_lossy().into_owned();

    let res = cli_app.command_args(["new", &non_empty_str]).await;
    res.assert_exit_code(1);
    res.assert_error_output_contains("not empty");
    assert_eq!(
        fs::read_to_string(non_empty.path().join("existing.txt")).unwrap(),
        sentinel
    );
    assert!(!non_empty.path().join("config/stoke.yaml").exists());

    // 2. Directory containing only a hidden dotfile -> still treated as non-empty and aborted.
    let dot_dir = TempDir::new().expect("dotfile dir");
    fs::write(dot_dir.path().join(".gitkeep"), "").unwrap();
    let dot_str = dot_dir.path().to_string_lossy().into_owned();

    let dot_res = cli_app.command_args(["new", &dot_str]).await;
    dot_res.assert_exit_code(1);
    dot_res.assert_error_output_contains("not empty");
    assert!(!dot_dir.path().join("config/stoke.yaml").exists());

    // 3. Existing regular file at target path -> aborts immediately.
    let parent = TempDir::new().expect("parent dir");
    let file_path = parent.path().join("already-a-file");
    fs::write(&file_path, "precious data").unwrap();
    let file_str = file_path.to_string_lossy().into_owned();

    let file_res = cli_app.command_args(["new", &file_str]).await;
    file_res.assert_exit_code(1);
    file_res.assert_error_output_contains("not a directory");
    assert_eq!(fs::read_to_string(&file_path).unwrap(), "precious data");

    // 4. `..` through a non-existent segment (`ghost/..`) must abort before prompting and
    //    must neither create `ghost/` nor scaffold into the non-empty parent directory.
    let ghost_parent_str = non_empty
        .path()
        .join("ghost")
        .join("..")
        .to_string_lossy()
        .into_owned();
    let ghost_res = cli_app.command_args(["new", &ghost_parent_str]).await;
    ghost_res.assert_exit_code(1);
    ghost_res.assert_error_output_contains("non-existent");
    assert!(!non_empty.path().join("ghost").exists());
    assert!(!non_empty.path().join("config/stoke.yaml").exists());

    // 5. Broken symlink ancestor (`broken-link/my-site`) and trailing slash (`broken-link/`)
    //    must abort before prompting.
    #[cfg(unix)]
    {
        let broken = parent.path().join("broken-link");
        std::os::unix::fs::symlink(parent.path().join("does-not-exist"), &broken).unwrap();

        let under_broken = broken.join("my-site").to_string_lossy().into_owned();
        let broken_anc_res = cli_app.command_args(["new", &under_broken]).await;
        broken_anc_res.assert_exit_code(1);
        broken_anc_res.assert_error_output_contains("broken symlink");

        let broken_trailing = format!("{}/", broken.display());
        let broken_trail_res = cli_app.command_args(["new", &broken_trailing]).await;
        broken_trail_res.assert_exit_code(1);
        broken_trail_res.assert_error_output_contains("broken symlink");
    }

    // 6. Malformed `--admin-email` rejected by `/cp/login` aborts up front before prompting.
    let fresh_target = parent
        .path()
        .join("never-created")
        .to_string_lossy()
        .into_owned();
    let bad_email_res = cli_app
        .command_args(["new", &fresh_target, "--admin-email", "ada@-example.com"])
        .await;
    bad_email_res.assert_exit_code(1);
    bad_email_res.assert_error_output_contains("Invalid email address");
    assert!(!parent.path().join("never-created").exists());
}

#[tokio::test]
async fn stoke_new_prompts_for_project_directory_when_omitted() {
    let host_dir = TempDir::new().expect("host temp dir");
    let parent_dir = TempDir::new().expect("parent temp dir");
    let target = parent_dir.path().join("prompted-folder");
    let target_str = target.to_string_lossy().into_owned();

    let cli_app = build_cli_app(host_dir.path());
    let res = cli_app
        .command_args(["new"])
        .expects_question("Project directory", target_str)
        .expects_question("What is the name of your website?", "Prompted Folder Site")
        .expects_choice(
            "Which starter preset would you like to use?",
            ScaffoldPreset::Minimal,
        )
        .expects_confirmation("Would you like to create an admin account?", false)
        .await;
    res.assert_successful();
    assert!(target.join("config/stoke.yaml").is_file());
    assert!(target.join("storage/stoke.sqlite").is_file());
}

#[tokio::test]
async fn stoke_new_compiled_binary_runs_outside_workspace_with_relative_path_and_flags() {
    let bin = env!("CARGO_BIN_EXE_stoke");
    let scratch = TempDir::new().expect("scratch dir");

    // 1. `--help` lists `new` command.
    let help = std::process::Command::new(bin)
        .arg("--help")
        .env_remove("APP_ENV")
        .env_remove("APP_KEY")
        .env_remove("STOKE_MEDIA_SIGNING_KEY")
        .current_dir(scratch.path())
        .output()
        .expect("run stoke --help");
    assert!(help.status.success());
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help_stdout.contains("new"), "expected `new` in help:\n{help_stdout}");

    // 2. `stoke new my-blog --no-interaction` succeeds outside any workspace (no `.env` / `APP_KEY`),
    //    creating `my-blog/`, humanizing site name to "My Blog", and migrating SQLite.
    let created = std::process::Command::new(bin)
        .args(["new", "my-blog", "--no-interaction"])
        .env_remove("APP_ENV")
        .env_remove("APP_KEY")
        .env_remove("STOKE_MEDIA_SIGNING_KEY")
        .env("STOKE_NO_UPDATE_NOTIFIER", "1")
        .current_dir(scratch.path())
        .output()
        .expect("run stoke new my-blog --no-interaction");
    assert!(
        created.status.success(),
        "stoke new failed: stderr={}",
        String::from_utf8_lossy(&created.stderr)
    );
    let blog_dir = scratch.path().join("my-blog");
    assert!(blog_dir.join("config/stoke.yaml").is_file());
    assert!(blog_dir.join("stoke.lock").is_file());
    assert!(blog_dir.join("storage/stoke.sqlite").is_file());
    // Every `stoke new` site is Laravel Cloud-ready out of the box without extra flags.
    assert!(blog_dir.join("scripts/install-stoke.sh").is_file());
    assert!(blog_dir.join("docs/LARAVEL_CLOUD.md").is_file());
    let blog_pkg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(blog_dir.join("package.json")).unwrap()).unwrap();
    assert_eq!(blog_pkg["name"], "my-blog");
    assert_eq!(
        blog_pkg["scripts"]["build:cloud"],
        "sh scripts/install-stoke.sh && npm run build"
    );
    assert_eq!(blog_pkg["scripts"]["start"], "./bin/stoke serve --worker");
    let blog_gitignore = fs::read_to_string(blog_dir.join(".gitignore")).unwrap();
    assert!(blog_gitignore.contains("/bin/stoke"));
    let blog_lock = stoke_core::lockfile::StokeLockfile::load_from_workspace(&blog_dir)
        .expect("load stoke.lock")
        .expect("stoke new creates stoke.lock");
    assert_eq!(blog_lock.lockfile_version, 1);
    assert_eq!(blog_lock.stoke.version, env!("CARGO_PKG_VERSION"));
    assert!(blog_lock.addons.is_empty());
    let stoke_yaml = fs::read_to_string(blog_dir.join("config/stoke.yaml")).unwrap();
    assert!(
        stoke_yaml.contains("My Blog"),
        "expected humanized default site name 'My Blog', got:\n{stoke_yaml}"
    );

    // 3. Re-running `stoke new my-blog` on the now non-empty folder aborts with non-zero status.
    let second = std::process::Command::new(bin)
        .args(["new", "my-blog", "--no-interaction"])
        .env_remove("APP_ENV")
        .env_remove("APP_KEY")
        .env_remove("STOKE_MEDIA_SIGNING_KEY")
        .env("STOKE_NO_UPDATE_NOTIFIER", "1")
        .current_dir(scratch.path())
        .output()
        .expect("re-run stoke new on non-empty dir");
    assert!(!second.status.success());
    assert!(
        String::from_utf8_lossy(&second.stderr).contains("not empty"),
        "expected non-empty error, got: {}",
        String::from_utf8_lossy(&second.stderr)
    );

    // 4. `stoke new` with explicit site/preset/admin flags creates an agency site + admin cleanly.
    let with_admin = std::process::Command::new(bin)
        .args([
            "new",
            "agency-site",
            "--site-name",
            "Studio X",
            "--preset",
            "agency",
            "--admin-name",
            "Sam Studio",
            "--admin-email",
            "sam@studio.test",
            "--admin-password",
            "AgencyStrongPass2026!",
        ])
        .env_remove("APP_ENV")
        .env_remove("APP_KEY")
        .env_remove("STOKE_MEDIA_SIGNING_KEY")
        .env("STOKE_NO_UPDATE_NOTIFIER", "1")
        .current_dir(scratch.path())
        .output()
        .expect("run stoke new with explicit admin flags");
    assert!(
        with_admin.status.success(),
        "stoke new with explicit admin flags failed: stderr={}",
        String::from_utf8_lossy(&with_admin.stderr)
    );
    let agency_dir = scratch.path().join("agency-site");
    assert!(agency_dir.join("config/stoke.yaml").is_file());
    assert!(agency_dir.join("content/collections/case_studies/collection.yaml").is_file());
    assert!(agency_dir.join("storage/stoke.sqlite").is_file());
}

#[tokio::test]
async fn stoke_init_deploy_laravel_cloud_scaffolds_installer_guide_and_passes_strict_validate() {
    let host_dir = TempDir::new().expect("host temp dir");
    let app = build_cli_app(host_dir.path());

    // 1. `--deploy laravel-cloud` with default Vite frontend.
    let vite_ws = TempDir::new().expect("vite cloud workspace");
    let init_vite = format!(
        "init --name \"Cloud Studio\" --preset editorial --frontend vite --deploy laravel-cloud --path {}",
        vite_ws.path().display()
    );
    app.command(&init_vite)
        .await
        .assert_successful()
        .assert_error_output_contains("Automatic stoke validate PASSED");

    let val_vite = app
        .command(&format!(
            "validate --strict --json --path {}",
            vite_ws.path().display()
        ))
        .await;
    val_vite.assert_successful();

    assert!(vite_ws.path().join("scripts/install-stoke.sh").is_file());
    assert!(vite_ws.path().join("docs/LARAVEL_CLOUD.md").is_file());
    let pkg_vite: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(vite_ws.path().join("package.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        pkg_vite["scripts"]["build:cloud"],
        "sh scripts/install-stoke.sh && npm run build"
    );
    let guide = fs::read_to_string(vite_ws.path().join("docs/LARAVEL_CLOUD.md")).unwrap();
    assert!(guide.contains("./bin/stoke serve --worker"));
    assert!(guide.contains("./bin/stoke migrate --force"));
    assert!(guide.contains("STOKE_GIT_TRANSPORT=github_api"));
    let gitignore = fs::read_to_string(vite_ws.path().join(".gitignore")).unwrap();
    assert!(gitignore.contains("/bin/stoke"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(vite_ws.path().join("scripts/install-stoke.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "scripts/install-stoke.sh must be executable");
    }

    // 2. `--deploy laravel-cloud` with `--frontend none` still emits minimal `package.json` with `build:cloud`.
    let none_ws = TempDir::new().expect("static cloud workspace");
    let init_none = format!(
        "init --name \"Static Cloud\" --preset minimal --frontend none --deploy laravel-cloud --path {}",
        none_ws.path().display()
    );
    app.command(&init_none)
        .await
        .assert_successful()
        .assert_error_output_contains("Automatic stoke validate PASSED");

    let pkg_none: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(none_ws.path().join("package.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(pkg_none["name"], "static-cloud");
    assert_eq!(pkg_none["scripts"]["build"], "sh scripts/install-stoke.sh");
    assert_eq!(pkg_none["scripts"]["build:cloud"], "sh scripts/install-stoke.sh");
    assert_eq!(pkg_none["scripts"]["start"], "./bin/stoke serve --worker");
    let lock_none: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(none_ws.path().join("package-lock.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(lock_none["name"], "static-cloud");
    assert_eq!(lock_none["lockfileVersion"], 3);

    // Verify `--frontend none --deploy laravel-cloud` is still detected as `ScaffoldFrontend::None`
    // and emits zero `missing_frontend_build` advisories (Finding #24).
    assert!(
        !stoke_core::scaffold::upgrade::workspace_has_vite_frontend(none_ws.path()),
        "static cloud workspace must not be misclassified as a Vite frontend"
    );
    let none_cfg =
        stoke_core::config::StokeConfig::load_from_file(none_ws.path().join("config/stoke.yaml"))
            .unwrap();
    let none_advisories =
        app::console::upgrade::checks::run_compatibility_checks(none_ws.path(), &none_cfg, false);
    assert!(
        !none_advisories
            .iter()
            .any(|a| a.code == "missing_frontend_build"),
        "static cloud workspace must not emit missing_frontend_build: {none_advisories:?}"
    );

    // 3. Running `stoke init --deploy laravel-cloud` on an EXISTING Vite site surgically merges
    //    `build:cloud` and `start` into `package.json` and `/bin/stoke` into `.gitignore` without clobbering.
    let existing_ws = TempDir::new().expect("existing site");
    let init_base = format!(
        "init --name \"Existing Site\" --preset minimal --frontend vite --deploy none --path {}",
        existing_ws.path().display()
    );
    app.command(&init_base).await.assert_successful();
    let init_add_cloud = format!(
        "init --deploy laravel-cloud --path {}",
        existing_ws.path().display()
    );
    app.command(&init_add_cloud).await.assert_successful();
    let merged_pkg: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(existing_ws.path().join("package.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(merged_pkg["name"], "existing-site");
    assert_eq!(
        merged_pkg["scripts"]["build:cloud"],
        "sh scripts/install-stoke.sh && npm run build"
    );
    assert_eq!(merged_pkg["scripts"]["start"], "./bin/stoke serve --worker");
    assert_eq!(
        merged_pkg["scripts"]["build"],
        "vp build",
        "existing build script must be preserved"
    );
    let merged_ignore = fs::read_to_string(existing_ws.path().join(".gitignore")).unwrap();
    assert!(merged_ignore.contains("/bin/stoke"));

    // 3b. Running `stoke init --deploy laravel-cloud` on an EXISTING customized static-CSS site
    //     (without `--name` or `--frontend`) auto-detects static frontend, adds root `package.json`
    //     + `package-lock.json` + `scripts/install-stoke.sh`, and NEVER resurrects deleted starter
    //     files or drops Vite config into the repo!
    let existing_static = TempDir::new().expect("existing static site");
    app.command(&format!(
        "init --name \"Gale Website\" --preset minimal --frontend none --deploy none --path {}",
        existing_static.path().display()
    ))
    .await
    .assert_successful();
    fs::remove_file(existing_static.path().join("content/collections/pages/about.md")).unwrap();
    fs::write(
        existing_static.path().join("content/trees/collections/pages.yaml"),
        "tree: []\n",
    )
    .unwrap();
    fs::write(
        existing_static.path().join("content/trees/navigations/main.yaml"),
        "tree:\n  - id: 01JFA000000000000000000901\n    title: Home\n    url: /\n",
    )
    .unwrap();

    app.command(&format!(
        "init --deploy laravel-cloud --path {}",
        existing_static.path().display()
    ))
    .await
    .assert_successful();

    assert!(existing_static.path().join("scripts/install-stoke.sh").is_file());
    assert!(existing_static.path().join("docs/LARAVEL_CLOUD.md").is_file());
    assert!(existing_static.path().join("package.json").is_file());
    assert!(existing_static.path().join("package-lock.json").is_file());
    assert!(
        !existing_static.path().join("content/collections/pages/about.md").exists(),
        "must not resurrect deleted starter content"
    );
    assert!(
        !existing_static.path().join("vite.config.js").exists(),
        "must not drop Vite config into static-CSS workspace"
    );
    assert!(
        !existing_static.path().join("resources").exists(),
        "must not create Vite resources/ in static-CSS workspace"
    );
    let static_pkg: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(existing_static.path().join("package.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(static_pkg["name"], "gale-website");
    assert_eq!(static_pkg["scripts"]["build"], "sh scripts/install-stoke.sh");
    assert_eq!(static_pkg["scripts"]["build:cloud"], "sh scripts/install-stoke.sh");
    assert_eq!(static_pkg["scripts"]["start"], "./bin/stoke serve --worker");

    // 4. In-workspace symlinks (e.g. `.gitignore -> .env`) MUST be rejected fail-closed by
    //    `stoke init --deploy laravel-cloud` so `.env` can never be overwritten or chmod'd.
    #[cfg(unix)]
    {
        let symlink_ws = TempDir::new().expect("symlink trap workspace");
        fs::write(symlink_ws.path().join(".env"), "APP_KEY=secret-must-survive\n").unwrap();
        std::os::unix::fs::symlink(
            symlink_ws.path().join(".env"),
            symlink_ws.path().join(".gitignore"),
        )
        .expect("create .gitignore -> .env symlink");
        let res = stoke_core::scaffold::init_workspace_with_deploy(
            symlink_ws.path(),
            &stoke_core::scaffold::ScaffoldOptions::default(),
            stoke_core::scaffold::ScaffoldDeployTarget::LaravelCloud,
        );
        assert!(
            res.is_err(),
            "init_workspace_with_deploy must reject in-workspace symlink .gitignore -> .env"
        );
        assert_eq!(
            fs::read_to_string(symlink_ws.path().join(".env")).unwrap(),
            "APP_KEY=secret-must-survive\n"
        );
    }
}

#[cfg(unix)]
#[test]
fn install_stoke_sh_verifies_sha256_caches_version_and_fails_closed_on_tamper_or_bad_lockfile() {
    use sha2::{Digest as _, Sha256};
    use std::os::unix::fs::PermissionsExt as _;

    let scratch = TempDir::new().expect("installer scratch dir");
    let site_dir = scratch.path().join("site");
    let release_dir = scratch.path().join("releases");
    fs::create_dir_all(site_dir.join("scripts")).unwrap();
    fs::create_dir_all(&release_dir).unwrap();

    // Write the exact scaffolded installer script + a valid stoke.lock pinning `0.4.4`.
    let script_path = site_dir.join("scripts/install-stoke.sh");
    fs::write(&script_path, stoke_core::scaffold::templates::INSTALL_STOKE_SH).unwrap();
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();

    let version = "0.4.4";
    let target = "aarch64-unknown-linux-gnu";
    let pkg_name = format!("stoke-v{version}-{target}");
    let tarball_name = format!("{pkg_name}.tar.gz");

    fs::write(
        site_dir.join("stoke.lock"),
        format!("lockfile_version: 1\nstoke:\n  version: \"{version}\"\naddons: {{}}\n"),
    )
    .unwrap();

    // Build a real tar.gz fixture containing `stoke-v0.4.4-aarch64-unknown-linux-gnu/stoke`.
    let stage_dir = scratch.path().join("stage").join(&pkg_name);
    fs::create_dir_all(&stage_dir).unwrap();
    let mock_bin = stage_dir.join("stoke");
    fs::write(
        &mock_bin,
        format!("#!/bin/sh\nif [ \"${{1:-}}\" = \"--version\" ]; then echo \"Stoke {version}\"; exit 0; fi\nexit 1\n"),
    )
    .unwrap();
    fs::set_permissions(&mock_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let tarball_path = release_dir.join(&tarball_name);
    let tar_status = std::process::Command::new("tar")
        .args([
            "-C",
            scratch.path().join("stage").to_str().unwrap(),
            "-czf",
            tarball_path.to_str().unwrap(),
            &pkg_name,
        ])
        .status()
        .expect("run tar to create fixture tarball");
    assert!(tar_status.success(), "fixture tar creation failed");

    let tarball_bytes = fs::read(&tarball_path).unwrap();
    let valid_sha = hex::encode(Sha256::digest(&tarball_bytes));
    let sums_path = release_dir.join("SHA256SUMS.txt");
    fs::write(&sums_path, format!("{valid_sha}  {tarball_name}\n")).unwrap();

    let file_base_url = format!("file://{}", release_dir.display());

    // 1. Valid install downloads, verifies SHA-256, extracts `./bin/stoke`, and passes `--version`.
    let ok_out = std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .current_dir(&site_dir)
        .env("STOKE_TARGET", target)
        .env("STOKE_RELEASE_BASE_URL", &file_base_url)
        .output()
        .expect("run install-stoke.sh");
    assert!(
        ok_out.status.success(),
        "expected valid install to succeed: stdout={}, stderr={}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&ok_out.stdout).contains("installed"),
        "stdout: {}",
        String::from_utf8_lossy(&ok_out.stdout)
    );
    assert!(site_dir.join("bin/stoke").is_file());

    // 2. Repeat run hits fast version cache even when release URL is unreachable!
    let cache_out = std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .current_dir(&site_dir)
        .env("STOKE_TARGET", target)
        .env("STOKE_RELEASE_BASE_URL", "file:///nonexistent-mirror-path")
        .output()
        .expect("run cached install-stoke.sh");
    assert!(
        cache_out.status.success(),
        "expected cache hit to succeed without network: stderr={}",
        String::from_utf8_lossy(&cache_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&cache_out.stdout).contains("cache hit"),
        "expected cache hit message, got: {}",
        String::from_utf8_lossy(&cache_out.stdout)
    );

    // 3. Tampered checksum fails closed and does NOT install `./bin/stoke`.
    fs::remove_file(site_dir.join("bin/stoke")).unwrap();
    fs::write(&sums_path, format!("{}  {tarball_name}\n", "0".repeat(64))).unwrap();
    let bad_sha = std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .current_dir(&site_dir)
        .env("STOKE_TARGET", target)
        .env("STOKE_RELEASE_BASE_URL", &file_base_url)
        .output()
        .expect("run tampered install-stoke.sh");
    assert!(!bad_sha.status.success(), "tampered checksum MUST fail closed");
    assert!(
        String::from_utf8_lossy(&bad_sha.stderr).contains("SHA-256 mismatch"),
        "expected SHA-256 mismatch error, got: {}",
        String::from_utf8_lossy(&bad_sha.stderr)
    );
    assert!(
        !site_dir.join("bin/stoke").exists(),
        "tampered binary must never be placed in ./bin/stoke"
    );

    // 4. Malformed semver in `stoke.lock` fails closed before downloading anything.
    fs::write(
        site_dir.join("stoke.lock"),
        "lockfile_version: 1\nstoke:\n  version: \"0.4.4;rm -rf /\"\n",
    )
    .unwrap();
    let bad_lock = std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .current_dir(&site_dir)
        .env("STOKE_TARGET", target)
        .env("STOKE_RELEASE_BASE_URL", &file_base_url)
        .output()
        .expect("run bad-lockfile install-stoke.sh");
    assert!(!bad_lock.status.success(), "malformed semver MUST fail closed");
    assert!(
        String::from_utf8_lossy(&bad_lock.stderr).contains("invalid semver"),
        "expected invalid semver error, got: {}",
        String::from_utf8_lossy(&bad_lock.stderr)
    );

    // 5. Hardening checks (Finding #23): reject invalid STOKE_TARGET and insecure http:// URLs,
    //    and preserve existing working ./bin/stoke when a downloaded binary fails --version.
    fs::write(
        site_dir.join("stoke.lock"),
        format!("lockfile_version: 1\nstoke:\n  version: \"{version}\"\naddons: {{}}\n"),
    )
    .unwrap();
    let bad_target = std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .current_dir(&site_dir)
        .env("STOKE_TARGET", "../../evil")
        .env("STOKE_RELEASE_BASE_URL", &file_base_url)
        .output()
        .expect("run bad STOKE_TARGET");
    assert!(!bad_target.status.success(), "invalid STOKE_TARGET must fail closed");

    let bad_http = std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .current_dir(&site_dir)
        .env("STOKE_TARGET", target)
        .env("STOKE_RELEASE_BASE_URL", "http://insecure.example.com/releases")
        .output()
        .expect("run http:// base URL");
    assert!(!bad_http.status.success(), "insecure http:// URL must fail closed");

    // Place a known-good older ./bin/stoke, then serve a tarball whose binary fails `--version`:
    // the older binary must NOT be overwritten!
    fs::create_dir_all(site_dir.join("bin")).unwrap();
    let prev_sentinel = "#!/bin/sh\necho \"Stoke 0.4.3\"\n";
    fs::write(site_dir.join("bin/stoke"), prev_sentinel).unwrap();
    fs::set_permissions(site_dir.join("bin/stoke"), fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(&mock_bin, "#!/bin/sh\nexit 1\n").unwrap();
    let tar_broken = std::process::Command::new("tar")
        .args([
            "-C",
            scratch.path().join("stage").to_str().unwrap(),
            "-czf",
            tarball_path.to_str().unwrap(),
            &pkg_name,
        ])
        .status()
        .expect("repack broken tarball");
    assert!(tar_broken.success());
    let broken_sha = hex::encode(Sha256::digest(fs::read(&tarball_path).unwrap()));
    fs::write(&sums_path, format!("{broken_sha}  {tarball_name}\n")).unwrap();

    let broken_install = std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .current_dir(&site_dir)
        .env("STOKE_TARGET", target)
        .env("STOKE_RELEASE_BASE_URL", &file_base_url)
        .output()
        .expect("run broken binary smoke check");
    assert!(
        !broken_install.status.success(),
        "binary failing --version smoke check must abort before mv"
    );
    assert_eq!(
        fs::read_to_string(site_dir.join("bin/stoke")).unwrap(),
        prev_sentinel,
        "existing ./bin/stoke must remain untouched when replacement fails smoke check"
    );

    // 6. Directory at `./bin/stoke` fails closed instead of matching `[ -x ]`.
    fs::remove_file(site_dir.join("bin/stoke")).unwrap();
    fs::create_dir(site_dir.join("bin/stoke")).unwrap();
    let dir_bin = std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .current_dir(&site_dir)
        .env("STOKE_TARGET", target)
        .env("STOKE_RELEASE_BASE_URL", &file_base_url)
        .output()
        .expect("run install-stoke.sh with directory at bin/stoke");
    assert!(!dir_bin.status.success(), "directory at ./bin/stoke must fail closed");
    assert!(
        String::from_utf8_lossy(&dir_bin.stderr).contains("is a directory"),
        "expected directory error, got: {}",
        String::from_utf8_lossy(&dir_bin.stderr)
    );
}
