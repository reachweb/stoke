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

    assert!(!workspace.path().join("package.json").exists());
    assert!(!workspace.path().join("vite.config.js").exists());
    assert!(!workspace.path().join("public/build/manifest.json").exists());
    assert!(workspace.path().join("public/css/site.css").is_file());
    assert!(workspace.path().join("public/favicon.svg").is_file());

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
