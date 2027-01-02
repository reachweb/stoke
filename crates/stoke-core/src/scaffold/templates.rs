//! Starter workspace file generators for `stoke init` (`T3.7`).
//!
//! Produces deterministic, YAML 1.2 compliant starter projects across all three presets
//! (`minimal`, `editorial`, `agency`) and both frontend modes (`vite` with Vite+ and Tailwind CSS
//! v4 plus progressive vanilla JS, or `none` with standalone static CSS) that pass
//! `stoke validate --strict` with zero errors and zero warnings out of the box.

use crate::scaffold::{ScaffoldDeployTarget, ScaffoldFrontend, ScaffoldPreset};

/// A single generated file ready to be written into a Stoke workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldFile {
    /// Workspace-relative POSIX path.
    pub rel_path: String,
    /// Full UTF-8 LF-normalized file contents.
    pub content: String,
}

impl ScaffoldFile {
    fn new(rel_path: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            rel_path: rel_path.into(),
            content: content.into(),
        }
    }
}

/// Deterministic starter ULIDs for initial seeded entries so collection trees and nav menus
/// stay cleanly linked across fresh workspaces.
const HOME_ENTRY_ID: &str = "01JFA000000000000000000001";
const ABOUT_ENTRY_ID: &str = "01JFA000000000000000000002";
const ARTICLE_WELCOME_ID: &str = "01JFA000000000000000000010";

/// Builds the complete ordered list of starter project files (excluding `.agents/skills/*`,
/// which are written from [`crate::scaffold::skills::EMBEDDED_SKILLS`]), using the default
/// deployment target ([`ScaffoldDeployTarget::LaravelCloud`]).
#[must_use]
pub fn build_starter_files(
    site_name: &str,
    preset: ScaffoldPreset,
    frontend: ScaffoldFrontend,
) -> Vec<ScaffoldFile> {
    build_starter_files_with_deploy(
        site_name,
        preset,
        frontend,
        ScaffoldDeployTarget::default(),
    )
}

/// Builds only the Laravel Cloud deployment helper files (`scripts/install-stoke.sh`,
/// `docs/LARAVEL_CLOUD.md`, root `package.json`, zero-dependency `package-lock.json` for
/// `--frontend none`, and `.gitignore`) for surgical addition to an existing Stoke workspace.
#[must_use]
pub fn build_laravel_cloud_deploy_files(
    site_name: &str,
    frontend: ScaffoldFrontend,
) -> Vec<ScaffoldFile> {
    let clean_name = sanitize_display_name(site_name);
    let mut files = vec![
        ScaffoldFile::new(".gitignore", STARTER_GITIGNORE_LARAVEL_CLOUD),
        ScaffoldFile::new("scripts/install-stoke.sh", INSTALL_STOKE_SH),
        ScaffoldFile::new(
            "docs/LARAVEL_CLOUD.md",
            render_laravel_cloud_guide(&clean_name, frontend),
        ),
    ];
    match frontend {
        ScaffoldFrontend::Vite => {
            files.push(ScaffoldFile::new(
                "package.json",
                render_cloud_package_json_vite(&clean_name),
            ));
        }
        ScaffoldFrontend::None => {
            files.push(ScaffoldFile::new(
                "package.json",
                render_cloud_package_json_none(&clean_name),
            ));
            files.push(ScaffoldFile::new(
                "package-lock.json",
                render_cloud_package_lock_none(&clean_name),
            ));
        }
    }
    files
}

/// Builds starter project files with optional platform deployment helpers (e.g.
/// [`ScaffoldDeployTarget::LaravelCloud`]).
#[must_use]
pub fn build_starter_files_with_deploy(
    site_name: &str,
    preset: ScaffoldPreset,
    frontend: ScaffoldFrontend,
    deploy: ScaffoldDeployTarget,
) -> Vec<ScaffoldFile> {
    let clean_name = sanitize_display_name(site_name);
    let quoted_name = yaml_quote(&clean_name);

    let has_tags = matches!(preset, ScaffoldPreset::Editorial | ScaffoldPreset::Agency);
    let has_agency = matches!(preset, ScaffoldPreset::Agency);

    let mut files = vec![
        // 1. Core CMS config
        ScaffoldFile::new("config/stoke.yaml", render_stoke_config(&quoted_name)),
        // 2. Reusable Fieldsets & Global Blocks
        ScaffoldFile::new("fieldsets/seo.yaml", SEO_FIELDSET_YAML),
        ScaffoldFile::new("blocks/hero.yaml", HERO_BLOCK_YAML),
        ScaffoldFile::new("blocks/callout.yaml", CALLOUT_BLOCK_YAML),
    ];

    if has_agency {
        files.push(ScaffoldFile::new(
            "blocks/feature_grid.yaml",
            FEATURE_GRID_BLOCK_YAML,
        ));
    }

    // 3. Blueprints
    files.push(ScaffoldFile::new(
        "blueprints/globals/site.yaml",
        GLOBAL_SITE_BLUEPRINT_YAML,
    ));
    files.push(ScaffoldFile::new(
        "blueprints/collections/pages/page.yaml",
        render_page_blueprint(has_agency),
    ));
    files.push(ScaffoldFile::new(
        "blueprints/collections/articles/article.yaml",
        render_article_blueprint(has_tags),
    ));

    if has_tags {
        files.push(ScaffoldFile::new(
            "blueprints/taxonomies/tags/tag.yaml",
            TAG_BLUEPRINT_YAML,
        ));
    }

    if has_agency {
        files.push(ScaffoldFile::new(
            "blueprints/collections/case_studies/case_study.yaml",
            CASE_STUDY_BLUEPRINT_YAML,
        ));
    }

    // 4. Sample Content — Collections, Taxonomies, Globals, Trees
    files.push(ScaffoldFile::new(
        "content/globals/site.yaml",
        render_site_global(&clean_name, &quoted_name, preset),
    ));

    // Root homepage collection (`route: /`)
    files.push(ScaffoldFile::new(
        "content/collections/home/collection.yaml",
        HOME_COLLECTION_YAML,
    ));
    files.push(ScaffoldFile::new(
        "content/collections/home/home.md",
        render_home_entry(&clean_name, &quoted_name, preset),
    ));

    // Structured inner pages collection (`route: /{parent_uri}/{slug}`)
    files.push(ScaffoldFile::new(
        "content/collections/pages/collection.yaml",
        PAGES_COLLECTION_YAML,
    ));
    files.push(ScaffoldFile::new(
        "content/collections/pages/about.md",
        render_about_entry(&clean_name, &quoted_name),
    ));
    files.push(ScaffoldFile::new(
        "content/trees/collections/pages.yaml",
        render_pages_tree(),
    ));

    // Dated articles collection
    files.push(ScaffoldFile::new(
        "content/collections/articles/collection.yaml",
        render_articles_collection(has_tags),
    ));
    files.push(ScaffoldFile::new(
        "content/collections/articles/2025-01-15.welcome-to-stoke.md",
        render_welcome_article(&clean_name, has_tags),
    ));

    if has_tags {
        files.push(ScaffoldFile::new(
            "content/collections/articles/2025-02-01.modeling-content-with-blueprints.md",
            ARTICLE_BLUEPRINTS_MD,
        ));
        files.push(ScaffoldFile::new(
            "content/taxonomies/tags/taxonomy.yaml",
            TAGS_TAXONOMY_YAML,
        ));
        files.push(ScaffoldFile::new(
            "content/taxonomies/tags/guides.yaml",
            TAG_GUIDES_YAML,
        ));
        files.push(ScaffoldFile::new(
            "content/taxonomies/tags/architecture.yaml",
            TAG_ARCHITECTURE_YAML,
        ));
    }

    if has_agency {
        files.push(ScaffoldFile::new(
            "content/collections/case_studies/collection.yaml",
            CASE_STUDIES_COLLECTION_YAML,
        ));
        files.push(ScaffoldFile::new(
            "content/collections/case_studies/northstar-relaunch.md",
            CASE_STUDY_NORTHSTAR_MD,
        ));
    }

    files.push(ScaffoldFile::new(
        "content/trees/navigations/main.yaml",
        render_main_nav(has_agency),
    ));

    // 5. Public MiniJinja Templates & Frontend Kickstart Assets
    let is_laravel_cloud = deploy == ScaffoldDeployTarget::LaravelCloud;
    files.push(ScaffoldFile::new(
        ".gitignore",
        if is_laravel_cloud {
            STARTER_GITIGNORE_LARAVEL_CLOUD
        } else {
            STARTER_GITIGNORE
        },
    ));
    files.push(ScaffoldFile::new("public/favicon.svg", STARTER_FAVICON_SVG));

    match frontend {
        ScaffoldFrontend::Vite => {
            files.push(ScaffoldFile::new(
                "package.json",
                if is_laravel_cloud {
                    render_cloud_package_json_vite(&clean_name)
                } else {
                    STARTER_PACKAGE_JSON.to_owned()
                },
            ));
            files.push(ScaffoldFile::new("vite.config.js", STARTER_VITE_CONFIG_JS));
            files.push(ScaffoldFile::new("resources/css/site.css", STARTER_SITE_CSS));
            files.push(ScaffoldFile::new("resources/js/site.js", STARTER_SITE_JS));
            files.push(ScaffoldFile::new(
                "public/build/manifest.json",
                STARTER_PREBUILT_MANIFEST_JSON,
            ));
            files.push(ScaffoldFile::new(
                "public/build/assets/site-starter.css",
                STARTER_PREBUILT_CSS,
            ));
            files.push(ScaffoldFile::new(
                "public/build/assets/site-starter.js",
                STARTER_SITE_JS,
            ));
            files.push(ScaffoldFile::new(
                "templates/layouts/base.html",
                BASE_LAYOUT_VITE_HTML,
            ));
        }
        ScaffoldFrontend::None => {
            if is_laravel_cloud {
                files.push(ScaffoldFile::new(
                    "package.json",
                    render_cloud_package_json_none(&clean_name),
                ));
                files.push(ScaffoldFile::new(
                    "package-lock.json",
                    render_cloud_package_lock_none(&clean_name),
                ));
            }
            files.push(ScaffoldFile::new("public/css/site.css", STARTER_PREBUILT_CSS));
            files.push(ScaffoldFile::new(
                "templates/layouts/base.html",
                BASE_LAYOUT_STATIC_HTML,
            ));
        }
    }

    if is_laravel_cloud {
        files.push(ScaffoldFile::new(
            "scripts/install-stoke.sh",
            INSTALL_STOKE_SH,
        ));
        files.push(ScaffoldFile::new(
            "docs/LARAVEL_CLOUD.md",
            render_laravel_cloud_guide(&clean_name, frontend),
        ));
    }

    files.push(ScaffoldFile::new(
        "templates/pages/home.html",
        render_home_template(has_agency),
    ));
    files.push(ScaffoldFile::new("templates/pages/show.html", PAGE_SHOW_HTML));
    files.push(ScaffoldFile::new(
        "templates/articles/index.html",
        ARTICLES_INDEX_HTML,
    ));
    files.push(ScaffoldFile::new(
        "templates/articles/show.html",
        render_article_show_template(has_tags),
    ));
    files.push(ScaffoldFile::new(
        "templates/blocks/hero.html",
        BLOCK_HERO_HTML,
    ));
    files.push(ScaffoldFile::new(
        "templates/blocks/callout.html",
        BLOCK_CALLOUT_HTML,
    ));
    files.push(ScaffoldFile::new("templates/errors/404.html", ERROR_404_HTML));

    if has_tags {
        files.push(ScaffoldFile::new("templates/tags/index.html", TAGS_INDEX_HTML));
        files.push(ScaffoldFile::new("templates/tags/term.html", TAGS_TERM_HTML));
    }

    if has_agency {
        files.push(ScaffoldFile::new(
            "templates/blocks/feature_grid.html",
            BLOCK_FEATURE_GRID_HTML,
        ));
        files.push(ScaffoldFile::new(
            "templates/case_studies/index.html",
            CASE_STUDIES_INDEX_HTML,
        ));
        files.push(ScaffoldFile::new(
            "templates/case_studies/show.html",
            CASE_STUDIES_SHOW_HTML,
        ));
    }

    // 6. Cross-Agent AI Workspace, Environment Example & Local Server Files (`R3.1 §5.3–5.4`)
    files.push(ScaffoldFile::new(
        "README.md",
        render_starter_readme(&clean_name, preset, frontend),
    ));
    files.extend(build_editable_scaffold_files(&clean_name, preset, frontend));

    files
}

/// Builds the 5 editable Stoke workspace companion files (`AGENTS.md`, `CLAUDE.md`, `.mcp.json`,
/// `herd.yml`, `.env.example`) checked for drift by `stoke upgrade` and refreshed when
/// `--sync-scaffold` is passed.
///
/// Never includes `.env`, `config/stoke.yaml`, `blueprints/`, `content/`, `templates/`, or
/// `resources/` so user configuration, secrets, schemas, and content are never overwritten.
#[must_use]
pub fn build_editable_scaffold_files(
    site_name: &str,
    preset: ScaffoldPreset,
    frontend: ScaffoldFrontend,
) -> Vec<ScaffoldFile> {
    let clean_name = sanitize_display_name(site_name);
    vec![
        ScaffoldFile::new(".env.example", render_env_example(&clean_name)),
        ScaffoldFile::new(".mcp.json", MCP_JSON),
        ScaffoldFile::new("herd.yml", HERD_YML),
        ScaffoldFile::new("AGENTS.md", render_agents_md(&clean_name, preset, frontend)),
        ScaffoldFile::new("CLAUDE.md", CLAUDE_MD),
    ]
}

/// Renders a committed `.env.example` template with blank `APP_KEY=` suitable for fresh clones.
#[must_use]
pub fn render_env_example(site_name: &str) -> String {
    render_local_env(site_name, "")
}

/// Renders a local `.env` file configured for SQLite and `APP_ENV=local` with `app_key`.
#[must_use]
pub fn render_local_env(site_name: &str, app_key: &str) -> String {
    let clean_name = sanitize_display_name(site_name);
    let quoted_name = dotenv_quote(&clean_name);
    format!(
        r#"# Stoke Application Configuration
APP_NAME={quoted_name}
APP_ENV=local
APP_DEBUG=true
APP_KEY={app_key}
APP_URL=http://127.0.0.1:8000
APP_LOCALE=en
APP_FALLBACK_LOCALE=en

# Operational Database (SQLite default; PostgreSQL supported in production)
DB_CONNECTION=sqlite
DB_DATABASE=storage/stoke.sqlite

# Session, Cache & Queue
SESSION_DRIVER=database
CACHE_STORE=database
QUEUE_CONNECTION=database
BROADCAST_CONNECTION=discard
"#
    )
}

fn dotenv_quote(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '$' => escaped.push_str("\\$"),
            '\n' | '\r' => {}
            other => escaped.push(other),
        }
    }
    escaped.push('"');
    escaped
}

fn render_starter_readme(
    clean_name: &str,
    preset: ScaffoldPreset,
    frontend: ScaffoldFrontend,
) -> String {
    let clone_steps = match frontend {
        ScaffoldFrontend::Vite => {
            r#"## Fresh Clone Setup

Compiled frontend assets (`public/build/`) and local secrets (`.env`) are intentionally excluded from Git. After cloning this repository:

```bash
cp .env.example .env
stoke key:generate
npm install
npm run build
stoke migrate --force
stoke serve
```

For local development with live Tailwind CSS v4 + Vite+ HMR, run `stoke dev` instead of `npm run build && stoke serve`.
"#
        }
        ScaffoldFrontend::None => {
            r#"## Fresh Clone Setup

Local secrets (`.env`) are intentionally excluded from Git. After cloning this repository:

```bash
cp .env.example .env
stoke key:generate
stoke migrate --force
stoke serve
```
"#
        }
    };
    let dev_section = match frontend {
        ScaffoldFrontend::Vite => {
            r#"## Local Development

```bash
# Run operational SQLite migrations (first time only)
stoke migrate --force

# Serve immediately using the prebuilt starter bundle
stoke serve

# Or install Node dependencies and run Stoke + Vite+ HMR together
npm install
stoke dev
```
"#
        }
        ScaffoldFrontend::None => {
            r#"## Local Development

```bash
# Run operational SQLite migrations (first time only)
stoke migrate --force

# Start the local Stoke HTTP server
stoke serve
```
"#
        }
    };

    format!(
        r#"# {clean_name}

> Powered by Stoke CMS (`preset: {preset}`, `frontend: {frontend}`).

{dev_section}
{clone_steps}
## Verification & Static Export

```bash
stoke validate --strict
stoke build --static --clean --out dist
```
"#
    )
}

/// Sanitizes a site display name into a valid lowercase ASCII npm package name (`[a-z0-9-]`),
/// falling back to `"stoke-site"` when no ASCII alphanumeric characters are present.
#[must_use]
pub fn sanitize_npm_package_name(raw: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    let capped = if trimmed.len() > 64 {
        trimmed[..64].trim_end_matches('-')
    } else {
        trimmed
    };
    if capped.is_empty() {
        "stoke-site".to_owned()
    } else {
        capped.to_owned()
    }
}

fn sanitize_display_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .to_owned();
    if cleaned.is_empty() {
        "My Stoke Site".to_owned()
    } else {
        cleaned
    }
}

fn yaml_quote(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"My Stoke Site\"".to_owned())
}

fn render_stoke_config(quoted_name: &str) -> String {
    format!(
        r##"brand:
  name: {quoted_name}
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: default
    name: {quoted_name}
    locale: en
    url_prefix: /
    url: "${{APP_URL:-http://127.0.0.1:8000}}"
    default: true
storage:
  default_disk: public
  asset_root: storage/app/public/assets
  image_cache_dir: storage/cache/images
  html_cache_dir: storage/cache/html
media:
  max_width: 4096
  max_height: 4096
  presets:
    thumb:
      width: 320
      height: 240
      fit: cover
      quality: 80
    card:
      width: 800
      height: 500
      fit: cover
      quality: 82
      format: webp
    hero:
      width: 1600
      height: 900
      fit: cover
      quality: 84
      format: webp
    og:
      width: 1200
      height: 630
      fit: cover
      quality: 85
      format: jpeg
git:
  enabled: false
  auto_commit: false
  track_media: true
  branch: main
  commit_template: "content({{collection}}): {{action}} {{slug}}"
cache:
  enabled: false
  ttl_seconds: 3600
mcp:
  enabled: true
  http_path: /mcp
  allowed_origins:
    - "${{APP_URL:-http://127.0.0.1:8000}}"
    - http://127.0.0.1:8000
    - http://localhost:8000
  draft_only_policy: false
  rate_limit_rpm: 120
"##
    )
}

const SEO_FIELDSET_YAML: &str = r#"handle: seo
title: SEO Settings
description: Search metadata and Open Graph overrides consumed by seo_head().
fields:
  - handle: title
    display: SEO Title
    type: text
    localizable: true
    validate:
      - rule: max_length
        value: 60
  - handle: description
    display: Meta Description
    type: textarea
    localizable: true
    validate:
      - rule: max_length
        value: 160
  - handle: noindex
    display: Exclude from Search Engines
    type: toggle
    default: false
  - handle: canonical
    display: Canonical URL Override
    type: text
    show_when:
      equals:
        field: noindex
        value: false
    validate:
      - rule: url
  - handle: image
    display: Social Share Image
    type: asset
    show_when:
      equals:
        field: noindex
        value: false
    config:
      disk: public
    validate:
      - rule: allowed_mime_types
        types:
          - image/*
"#;

const HERO_BLOCK_YAML: &str = r#"handle: hero
namespace: blocks
title: Hero Banner
icon: sparkles
sections:
  main:
    display: Hero Content
    fields:
      - handle: heading
        display: Heading
        type: text
        required: true
      - handle: lead
        display: Lead Copy
        type: textarea
        required: true
      - handle: cta_label
        display: Call-to-Action Label
        type: text
        width: 50
      - handle: cta_url
        display: Call-to-Action URL
        type: text
        width: 50
        show_when:
          truthy:
            field: cta_label
        validate:
          - rule: url
"#;

const CALLOUT_BLOCK_YAML: &str = r#"handle: callout
namespace: blocks
title: Callout
icon: info
sections:
  main:
    display: Callout Content
    fields:
      - handle: title
        display: Heading
        type: text
        required: true
      - handle: body
        display: Body
        type: markdown
        required: true
      - handle: tone
        display: Visual Tone
        type: select
        default: info
        config:
          options:
            info: Info
            tip: Tip
            warning: Warning
"#;

const FEATURE_GRID_BLOCK_YAML: &str = r#"handle: feature_grid
namespace: blocks
title: Feature Grid
icon: layout-grid
sections:
  main:
    display: Capabilities
    fields:
      - handle: heading
        display: Section Heading
        type: text
        required: true
      - handle: summary
        display: Summary
        type: textarea
        required: true
      - handle: highlights
        display: Highlights (Markdown List)
        type: markdown
        required: true
"#;

const GLOBAL_SITE_BLUEPRINT_YAML: &str = r#"handle: site
title: Site Settings
icon: globe
sections:
  main:
    display: Identity
    fields:
      - handle: site_name
        display: Site Name
        type: text
        required: true
        localizable: true
      - handle: tagline
        display: Tagline
        type: textarea
        required: true
        localizable: true
      - handle: footer_note
        display: Footer Note
        type: text
        localizable: true
"#;

fn render_page_blueprint(has_agency: bool) -> String {
    let blocks_list = if has_agency {
        "          - hero\n          - callout\n          - feature_grid"
    } else {
        "          - hero\n          - callout"
    };
    format!(
        r#"handle: page
title: Page
icon: file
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
        required: true
        localizable: true
      - handle: blocks
        display: Page Blocks
        type: replicator
        config:
          blocks:
{blocks_list}
  sidebar:
    display: SEO
    placement: sidebar
    fields:
      - import: seo
        prefix: seo_
"#
    )
}

fn render_article_blueprint(has_tags: bool) -> String {
    let tags_field = if has_tags {
        r#"      - handle: tags
        display: Tags
        type: terms
        config:
          taxonomies:
            - tags
"#
    } else {
        ""
    };
    format!(
        r#"handle: article
title: Article
icon: file-text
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
        validate:
          - rule: max_length
            value: 140
      - handle: excerpt
        display: Excerpt
        type: textarea
        required: true
        localizable: true
        validate:
          - rule: max_length
            value: 220
  sidebar:
    display: Metadata & SEO
    placement: sidebar
    fields:
{tags_field}      - import: seo
        prefix: seo_
"#
    )
}

const TAG_BLUEPRINT_YAML: &str = r#"handle: tag
title: Tag
icon: tag
sections:
  main:
    display: Details
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: description
        display: Description
        type: textarea
        required: true
"#;

const CASE_STUDY_BLUEPRINT_YAML: &str = r#"handle: case_study
title: Case Study
icon: briefcase
sections:
  main:
    display: Project Story
    placement: main
    fields:
      - handle: title
        display: Project Title
        type: text
        required: true
      - handle: client
        display: Client Name
        type: text
        required: true
        width: 50
      - handle: outcome
        display: Headline Outcome
        type: text
        required: true
        width: 50
      - handle: summary
        display: Summary
        type: textarea
        required: true
      - handle: blocks
        display: Project Highlights
        type: replicator
        config:
          blocks:
            - hero
            - callout
            - feature_grid
  sidebar:
    display: Taxonomy & SEO
    placement: sidebar
    fields:
      - handle: tags
        display: Tags
        type: terms
        config:
          taxonomies:
            - tags
      - import: seo
        prefix: seo_
"#;

fn render_site_global(clean_name: &str, quoted_name: &str, preset: ScaffoldPreset) -> String {
    let tagline = match preset {
        ScaffoldPreset::Minimal => "Fast, Git-native flat-file publishing.",
        ScaffoldPreset::Editorial => {
            "Independent editorial publishing on flat files, strict Blueprints, and Zero-JS HTML."
        }
        ScaffoldPreset::Agency => {
            "Design-forward digital studio sites modeled with reusable blocks and AI-native schemas."
        }
    };
    let footer_note = yaml_quote(&format!("© {clean_name}."));
    format!(
        r#"blueprint: globals/site
site_name: {quoted_name}
tagline: "{tagline}"
footer_note: {footer_note}
"#
    )
}

const HOME_COLLECTION_YAML: &str = r#"title: Home
route: /
template: pages/home.html
layout: layouts/base.html
default_blueprint: collections/pages/page
"#;

fn render_home_entry(clean_name: &str, quoted_name: &str, preset: ScaffoldPreset) -> String {
    let (cta_label, cta_url) = match preset {
        ScaffoldPreset::Agency => ("Explore Case Studies", "/work"),
        ScaffoldPreset::Minimal | ScaffoldPreset::Editorial => ("Read Latest Articles", "/articles"),
    };
    let extra_block = if matches!(preset, ScaffoldPreset::Agency) {
        r#"  - id: 01JFA000000000000000000103
    type: feature_grid
    enabled: true
    heading: Built for Studios and Editorial Teams
    summary: Combine deterministic YAML schemas, reusable blocks, and sub-millisecond Rust delivery.
    highlights: |
      - **Zero-JS public pages:** Pure MiniJinja HTML with built-in SEO and responsive images.
      - **AI-native MCP loop:** Introspect schemas, author drafts, validate, and preview routes safely.
      - **Git-native content:** Deterministic frontmatter with clean zero-noise diffs.
"#
    } else {
        ""
    };

    let summary = yaml_quote(&format!("Welcome to {clean_name}."));
    let hero_heading = yaml_quote(&format!("Welcome to {clean_name}"));

    format!(
        r#"---
id: {HOME_ENTRY_ID}
blueprint: collections/pages/page
title: {quoted_name}
slug: home
status: published
published_at: "2025-01-10T09:00:00Z"
summary: {summary}
blocks:
  - id: 01JFA000000000000000000101
    type: hero
    enabled: true
    heading: {hero_heading}
    lead: Structured flat-file content, strict YAML Blueprints, Zero-JS MiniJinja templates, and an embedded Rust MCP server.
    cta_label: {cta_label}
    cta_url: {cta_url}
  - id: 01JFA000000000000000000102
    type: callout
    enabled: true
    title: Ready for Humans and AI Agents
    body: Run `stoke validate --strict` or connect any MCP client via `.mcp.json` to inspect blueprints, author content, and preview rendered routes.
    tone: tip
{extra_block}seo_title: {quoted_name}
seo_description: Structured flat-file publishing on Git and Zero-JS HTML.
seo_noindex: false
---

Edit this homepage in `content/collections/home/home.md` or update its schema in `blueprints/collections/pages/page.yaml`.
"#
    )
}

const PAGES_COLLECTION_YAML: &str = r#"title: Pages
route: /{parent_uri}/{slug}
template: pages/show.html
layout: layouts/base.html
structured: true
default_blueprint: collections/pages/page
"#;

fn render_about_entry(clean_name: &str, quoted_name: &str) -> String {
    let summary = yaml_quote(&format!(
        "Learn how {clean_name} structures content, blueprints, and templates with Stoke CMS."
    ));
    let seo_description = yaml_quote(&format!(
        "About {clean_name} and its Stoke CMS architecture."
    ));
    format!(
        r#"---
id: {ABOUT_ENTRY_ID}
blueprint: collections/pages/page
title: About
slug: about
status: published
published_at: "2025-01-11T09:00:00Z"
summary: {summary}
blocks:
  - id: 01JFA000000000000000000110
    type: callout
    enabled: true
    title: Flat-File Simplicity at Rust Speed
    body: Every page, article, blueprint, and template lives in Git as clean YAML, Markdown, and MiniJinja HTML.
    tone: info
seo_title: "About"
seo_description: {seo_description}
seo_noindex: false
---

{quoted_name} is built on Stoke CMS, separating Git-friendly flat-file content from SQL operational state.
"#
    )
}

fn render_pages_tree() -> String {
    format!(
        r#"tree:
  - entry: {ABOUT_ENTRY_ID}
    children: []
"#
    )
}

fn render_articles_collection(has_tags: bool) -> String {
    let taxonomies = if has_tags {
        "taxonomies:\n  - tags\n"
    } else {
        ""
    };
    format!(
        r#"title: Articles
route: /articles/{{slug}}
template: articles/show.html
layout: layouts/base.html
dated: true
sort_field: published_at
sort_dir: desc
default_blueprint: collections/articles/article
{taxonomies}"#
    )
}

fn render_welcome_article(clean_name: &str, has_tags: bool) -> String {
    let tags_yaml = if has_tags {
        "tags:\n  - guides\n"
    } else {
        ""
    };
    let excerpt = yaml_quote(&format!(
        "Get started with {clean_name}, deterministic YAML Blueprints, and Zero-JS MiniJinja delivery."
    ));
    format!(
        r#"---
id: {ARTICLE_WELCOME_ID}
blueprint: collections/articles/article
title: Welcome to Stoke CMS
slug: welcome-to-stoke
status: published
published_at: "2025-01-15T09:00:00Z"
excerpt: {excerpt}
{tags_yaml}seo_title: Welcome to Stoke CMS
seo_description: Quickstart guide to flat-file publishing and AI-native MCP workflows in Stoke CMS.
seo_noindex: false
---

Your Stoke workspace is initialized and validated.

## Next Steps

1. Inspect `blueprints/` to customize your fields and validation rules.
2. Edit templates under `templates/` for instant hot-reloaded HTML output.
3. Run `stoke validate --strict` in CI to verify schemas, templates, and internal links.
"#
    )
}

const ARTICLE_BLUEPRINTS_MD: &str = r#"---
id: 01JFA000000000000000000011
blueprint: collections/articles/article
title: Modeling Content with YAML Blueprints
slug: modeling-content-with-blueprints
status: published
published_at: "2025-02-01T09:00:00Z"
excerpt: How reusable fieldsets, global blocks, and JSON Schema compilation keep content consistent.
tags:
  - architecture
  - guides
seo_title: Modeling Content with YAML Blueprints
seo_description: Learn how Stoke Blueprints compile to JSON Schema Draft 2020-12 for humans and MCP agents.
seo_noindex: false
---

Every Stoke Blueprint compiles at runtime into a strict Draft 2020-12 JSON Schema.

- Share common metadata like SEO across collections with `fieldsets/*.yaml`.
- Compose modular landing pages using reusable schemas in `blocks/*.yaml`.
- Let coding agents query `get_blueprint_json_schema` before writing entries.
"#;

const TAGS_TAXONOMY_YAML: &str = r#"title: Tags
route: /tags/{slug}
template: tags/term.html
layout: layouts/base.html
default_blueprint: taxonomies/tags/tag
"#;

const TAG_GUIDES_YAML: &str = r#"id: 01JFA000000000000000000030
blueprint: taxonomies/tags/tag
title: Guides
description: Practical walkthroughs for modeling, authoring, and shipping Stoke sites.
"#;

const TAG_ARCHITECTURE_YAML: &str = r#"id: 01JFA000000000000000000031
blueprint: taxonomies/tags/tag
title: Architecture
description: Deep dives into flat-file storage, Blueprints, and Zero-JS rendering.
"#;

const CASE_STUDIES_COLLECTION_YAML: &str = r#"title: Case Studies
route: /work/{slug}
template: case_studies/show.html
layout: layouts/base.html
sort_field: title
sort_dir: asc
default_blueprint: collections/case_studies/case_study
taxonomies:
  - tags
"#;

const CASE_STUDY_NORTHSTAR_MD: &str = r#"---
id: 01JFA000000000000000000020
blueprint: collections/case_studies/case_study
title: Northstar Editorial Platform Relaunch
slug: northstar-relaunch
status: published
published_at: "2025-02-10T09:00:00Z"
client: Northstar Media
outcome: 98 Lighthouse performance and 4x faster editorial publishing
summary: Migrated a legacy database CMS to Git-native Stoke flat files with Zero-JS HTML delivery.
blocks:
  - id: 01JFA000000000000000000120
    type: callout
    enabled: true
    title: Measurable Speed
    body: Sub-millisecond reads from `ArcSwap<ContentGraph>` eliminated cache warmups across deploys.
    tone: tip
tags:
  - architecture
seo_title: Northstar Editorial Relaunch
seo_description: Case study detailing Northstar Media's migration to Stoke CMS.
seo_noindex: false
---

Northstar replaced brittle templates and ad-hoc plugins with typed Blueprints, modular blocks, and built-in SEO.
"#;

fn render_main_nav(has_agency: bool) -> String {
    let work_item = if has_agency {
        "  - title: Work\n    url: /work\n"
    } else {
        ""
    };
    format!(
        r#"title: Main Navigation
max_depth: 2
tree:
  - title: Home
    entry_id: {HOME_ENTRY_ID}
{work_item}  - title: Articles
    url: /articles
  - title: About
    entry_id: {ABOUT_ENTRY_ID}
"#
    )
}

const STARTER_GITIGNORE: &str = r#"# Environment & Local Secrets
.env
.env.local
.env.*.local

# Node / Vite+ / Frontend Build Output
/node_modules/
/public/build/
/public/hot
/dist/

# Operational Runtime State
/storage/stoke.sqlite
/storage/stoke.sqlite-shm
/storage/stoke.sqlite-wal
/storage/backups/
/storage/cache/
/storage/logs/*
!/storage/logs/.gitkeep
/storage/app/private/*
!/storage/app/private/.gitkeep

# OS & Editors
.DS_Store
Thumbs.db
.claude/settings.local.json
"#;

const STARTER_FAVICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" fill="none">
  <rect width="32" height="32" rx="8" fill="#1B1B1F"/>
  <path d="M9 21.5L16 9.5L23 21.5H9Z" fill="#FAFAFB"/>
  <circle cx="16" cy="18.5" r="2.5" fill="#FF5A4D"/>
</svg>
"##;

const STARTER_GITIGNORE_LARAVEL_CLOUD: &str = r#"# Environment & Local Secrets
.env
.env.local
.env.*.local

# Prebuilt Stoke Binary (installed during cloud build via scripts/install-stoke.sh)
/bin/stoke

# Node / Vite+ / Frontend Build Output
/node_modules/
/public/build/
/public/hot
/dist/

# Operational Runtime State
/storage/stoke.sqlite
/storage/stoke.sqlite-shm
/storage/stoke.sqlite-wal
/storage/backups/
/storage/cache/
/storage/logs/*
!/storage/logs/.gitkeep
/storage/app/private/*
!/storage/app/private/.gitkeep

# OS & Editors
.DS_Store
Thumbs.db
.claude/settings.local.json
"#;

/// Renders a Laravel-Cloud-ready `package.json` for Vite+ starter sites.
#[must_use]
pub fn render_cloud_package_json_vite(site_name: &str) -> String {
    let pkg_name = sanitize_npm_package_name(site_name);
    format!(
        r#"{{
  "name": "{pkg_name}",
  "private": true,
  "type": "module",
  "engines": {{
    "node": "^22.18.0 || ^24.11.0 || >=26.0.0"
  }},
  "scripts": {{
    "dev": "vp dev",
    "build": "vp build",
    "build:cloud": "sh scripts/install-stoke.sh && npm run build",
    "start": "./bin/stoke serve --worker",
    "check": "vp check",
    "check:fix": "vp check --fix"
  }},
  "devDependencies": {{
    "@tailwindcss/typography": "^0.5.19",
    "@tailwindcss/vite": "^4.3.5",
    "laravel-vite-plugin": "^3.2.1",
    "tailwindcss": "^4.3.5",
    "vite": "npm:@voidzero-dev/vite-plus-core@^8.4.4001",
    "vite-plus": "^1.11.1"
  }},
  "overrides": {{
    "vite": "npm:@voidzero-dev/vite-plus-core@^8.4.4001"
  }}
}}
"#
    )
}

/// Renders a zero-dependency root `package.json` for `--frontend none` sites so Laravel Cloud
/// automatically detects `/` as a JavaScript/Node application without prompting for a custom
/// application directory.
#[must_use]
pub fn render_cloud_package_json_none(site_name: &str) -> String {
    let pkg_name = sanitize_npm_package_name(site_name);
    format!(
        r#"{{
  "name": "{pkg_name}",
  "private": true,
  "scripts": {{
    "build": "sh scripts/install-stoke.sh",
    "build:cloud": "sh scripts/install-stoke.sh",
    "start": "./bin/stoke serve --worker"
  }}
}}
"#
    )
}

/// Renders a matching zero-dependency npm v3 `package-lock.json` for `--frontend none` sites so
/// Laravel Cloud's default `npm ci --audit false` step succeeds immediately with zero packages.
#[must_use]
pub fn render_cloud_package_lock_none(site_name: &str) -> String {
    let pkg_name = sanitize_npm_package_name(site_name);
    format!(
        r#"{{
  "name": "{pkg_name}",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {{
    "": {{
      "name": "{pkg_name}"
    }}
  }}
}}
"#
    )
}

/// Canonical POSIX shell installer that fetches and SHA-256-verifies the pinned prebuilt
/// `stoke` binary matching `stoke.lock` into `./bin/stoke` for fast Laravel Cloud deploys (`T12.11`).
pub const INSTALL_STOKE_SH: &str = r#"#!/bin/sh
# Installs the pinned Stoke CMS binary matching `stoke.lock` into `./bin/stoke`
# with mandatory SHA-256 checksum verification (`SHA256SUMS.txt`).
#
# Environment overrides:
#   STOKE_LOCK_FILE         Path to stoke.lock (default: ./stoke.lock)
#   STOKE_BIN_DIR           Destination directory for `stoke` (default: ./bin)
#   STOKE_RELEASE_BASE_URL  Base URL hosting tarball + SHA256SUMS.txt
#                           (default: https://github.com/reachweb/stoke/releases/download/v<VERSION>)
#   STOKE_TARGET            Target triple override (auto-detected from uname)

set -eu

LOCK_FILE="${STOKE_LOCK_FILE:-./stoke.lock}"
BIN_DIR="${STOKE_BIN_DIR:-./bin}"
BIN_PATH="${BIN_DIR}/stoke"

fail() {
  printf 'install-stoke: error: %s\n' "$1" >&2
  exit 1
}

[ -f "$LOCK_FILE" ] || fail "missing lockfile at '$LOCK_FILE'"

VERSION="$(
  awk '
    /^[A-Za-z0-9_-]+:/ {
      in_stoke = ($0 ~ /^stoke:[[:space:]]*$/)
      next
    }
    in_stoke && /^[[:space:]]+version:[[:space:]]*/ {
      line = $0
      sub(/^[[:space:]]+version:[[:space:]]*/, "", line)
      sub(/[[:space:]]+#.*$/, "", line)
      gsub(/["'\'']/, "", line)
      gsub(/^[[:space:]]+|[[:space:]]+$/, "", line)
      print line
      exit
    }
  ' "$LOCK_FILE"
)"

[ -n "$VERSION" ] || fail "could not find 'stoke.version' in '$LOCK_FILE'"

case "$VERSION" in
  *[!0-9A-Za-z.-]*) fail "invalid semver '$VERSION' in '$LOCK_FILE'" ;;
esac
printf '%s\n' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$' \
  || fail "invalid semver '$VERSION' in '$LOCK_FILE'"

ESCAPED_VERSION="$(printf '%s' "$VERSION" | sed 's/\./\\./g')"

if [ -n "${STOKE_TARGET:-}" ]; then
  TARGET="$STOKE_TARGET"
  case "$TARGET" in
    ''|-*|*..*|*[!0-9A-Za-z._-]*)
      fail "invalid STOKE_TARGET '${TARGET}' (expected a safe Rust target triple)"
      ;;
  esac
else
  OS="$(uname -s)"
  ARCH="$(uname -m)"
  case "${OS}:${ARCH}" in
    Linux:aarch64|Linux:arm64) TARGET="aarch64-unknown-linux-gnu" ;;
    Linux:x86_64|Linux:amd64) TARGET="x86_64-unknown-linux-gnu" ;;
    Darwin:arm64|Darwin:aarch64) TARGET="aarch64-apple-darwin" ;;
    *) fail "unsupported platform '${OS}/${ARCH}'; set STOKE_TARGET explicitly or build from source" ;;
  esac
fi

if [ -d "$BIN_PATH" ]; then
  fail "destination '${BIN_PATH}' is a directory"
fi

if [ -f "$BIN_PATH" ] && [ -x "$BIN_PATH" ]; then
  INSTALLED_VER="$("$BIN_PATH" --version 2>/dev/null || true)"
  if printf '%s\n' "$INSTALLED_VER" | grep -Eq "(^|[[:space:]])[Ss]toke[[:space:]]+${ESCAPED_VERSION}($|[[:space:]])"; then
    printf 'install-stoke: cache hit — %s already matches v%s\n' "$BIN_PATH" "$VERSION"
    exit 0
  fi
fi

command -v curl >/dev/null 2>&1 || fail "'curl' is required to download Stoke releases"
command -v tar >/dev/null 2>&1 || fail "'tar' is required to extract Stoke releases"

PKG_NAME="stoke-v${VERSION}-${TARGET}"
TARBALL="${PKG_NAME}.tar.gz"
BASE_URL="${STOKE_RELEASE_BASE_URL:-https://github.com/reachweb/stoke/releases/download/v${VERSION}}"
BASE_URL="${BASE_URL%/}"

case "$BASE_URL" in
  https://*) CURL_PROTO_MODE="https" ;;
  file://*) CURL_PROTO_MODE="file" ;;
  *) fail "refusing insecure release base URL '${BASE_URL}' (only https:// or file:// is permitted)" ;;
esac

download_release_file() {
  src_url="$1"
  dest_path="$2"
  if [ "$CURL_PROTO_MODE" = "https" ]; then
    curl -fsSL --connect-timeout 15 --max-time 180 --retry 3 --retry-delay 2 --proto '=https' --proto-redir '=https' --tlsv1.2 -o "$dest_path" -- "$src_url"
  else
    curl -fsS --proto '=file' -o "$dest_path" -- "$src_url"
  fi
}

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/stoke-install.XXXXXX")"
STAGE_BIN=""
cleanup() {
  rm -rf "$TMP_DIR"
  if [ -n "${STAGE_BIN:-}" ]; then
    rm -f "$STAGE_BIN"
  fi
}
trap cleanup EXIT
trap 'cleanup; exit 130' INT
trap 'cleanup; exit 143' TERM

printf 'install-stoke: downloading %s...\n' "$TARBALL"
download_release_file "${BASE_URL}/${TARBALL}" "${TMP_DIR}/${TARBALL}" \
  || fail "failed to download ${BASE_URL}/${TARBALL}"
download_release_file "${BASE_URL}/SHA256SUMS.txt" "${TMP_DIR}/SHA256SUMS.txt" \
  || fail "failed to download ${BASE_URL}/SHA256SUMS.txt"

EXPECTED_SHA="$(
  awk -v file="$TARBALL" '
    NF == 2 {
      name = $2
      sub(/\r$/, "", name)
      sub(/^\*/, "", name)
      sub(/^\.\//, "", name)
      if (name == file) {
        print tolower($1)
        exit
      }
    }
  ' "${TMP_DIR}/SHA256SUMS.txt"
)"

[ -n "$EXPECTED_SHA" ] || fail "missing checksum entry for '${TARBALL}' in SHA256SUMS.txt"
printf '%s\n' "$EXPECTED_SHA" | grep -Eq '^[0-9a-f]{64}$' \
  || fail "malformed SHA-256 checksum for '${TARBALL}' in SHA256SUMS.txt"

if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL_SHA="$(sha256sum "${TMP_DIR}/${TARBALL}" | awk '{print tolower($1)}')"
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL_SHA="$(shasum -a 256 "${TMP_DIR}/${TARBALL}" | awk '{print tolower($1)}')"
else
  fail "neither 'sha256sum' nor 'shasum' is available to verify tarball integrity"
fi

[ "$ACTUAL_SHA" = "$EXPECTED_SHA" ] \
  || fail "SHA-256 mismatch for ${TARBALL} (expected ${EXPECTED_SHA}, got ${ACTUAL_SHA})"

tar -xzf "${TMP_DIR}/${TARBALL}" -C "$TMP_DIR" "${PKG_NAME}/stoke" \
  || fail "archive '${TARBALL}' missing expected member '${PKG_NAME}/stoke'"

[ ! -L "${TMP_DIR}/${PKG_NAME}" ] && [ -d "${TMP_DIR}/${PKG_NAME}" ] \
  || fail "extracted directory '${PKG_NAME}' is not a regular directory"
[ ! -L "${TMP_DIR}/${PKG_NAME}/stoke" ] && [ -f "${TMP_DIR}/${PKG_NAME}/stoke" ] \
  || fail "extracted '${PKG_NAME}/stoke' is not a regular file"

mkdir -p "$BIN_DIR"
STAGE_BIN="$(mktemp "${BIN_DIR}/.stoke.tmp.XXXXXX")"
cp "${TMP_DIR}/${PKG_NAME}/stoke" "$STAGE_BIN"
chmod 755 "$STAGE_BIN"

SMOKE_OUT="$("$STAGE_BIN" --version 2>&1)" || fail "'${STAGE_BIN} --version' smoke check failed"
printf '%s\n' "$SMOKE_OUT" | grep -Eq "(^|[[:space:]])[Ss]toke[[:space:]]+${ESCAPED_VERSION}($|[[:space:]])" \
  || fail "downloaded binary version '${SMOKE_OUT}' does not match pinned v${VERSION}"

mv -f "$STAGE_BIN" "$BIN_PATH"
STAGE_BIN=""

printf 'install-stoke: installed %s (%s)\n' "$BIN_PATH" "$SMOKE_OUT"
"#;

fn render_laravel_cloud_guide(clean_name: &str, frontend: ScaffoldFrontend) -> String {
    let (build_cmd, lockfile_note) = match frontend {
        ScaffoldFrontend::Vite => (
            "npm ci && npm run build:cloud",
            "\n> **Prerequisite (`package-lock.json`):** Run `npm install` locally and commit `package-lock.json` before your first deploy so `npm ci` succeeds on Laravel Cloud (or use `npm install && npm run build:cloud` if you prefer not to commit a lockfile).\n",
        ),
        ScaffoldFrontend::None => (
            "npm run build:cloud",
            "\n> **Why `package.json` and `package-lock.json` exist:** Laravel Cloud detects the repository root from `package.json` (JavaScript runtime) so you never hit the \"We couldn't find a supported framework at the root\" prompt, and the zero-dependency `package-lock.json` lets Laravel Cloud's default `npm ci --audit false && npm run build` succeed immediately.\n",
        ),
    };
    format!(
        r#"# Deploying {clean_name} on Laravel Cloud

This project is pre-configured out of the box for **One-Click Deployment on Laravel Cloud** using the pinned prebuilt `stoke` binary (`scripts/install-stoke.sh`), **Laravel Serverless Postgres**, **Laravel Cloud Object Storage**, and pure-HTTPS **GitHub API** content sync.

## 1. Laravel Cloud Application Commands

Connect your GitHub repository in Laravel Cloud (root `/` is detected automatically via `package.json`) and configure these four commands:

| Setting | Value |
| :--- | :--- |
| **Build Command** | `{build_cmd}` |
| **Deploy Command** | `./bin/stoke migrate --force` |
| **Start Command** | `./bin/stoke serve --worker` |
| **Health Check Path** | `/up` |
{lockfile_note}
> **Important (IPv6-only pods):** Do **not** pass `--host 0.0.0.0` on Laravel Cloud. When `LARAVEL_CLOUD=1` is injected by the platform, Stoke automatically binds IPv6 `::` on `$PORT`, trusts Laravel Cloud proxy headers, and skips unneeded worker RAM overhead.

## 2. Resources on the Laravel Cloud Canvas

1. **Laravel Serverless Postgres** *(Required)* — Automatically scales compute to `$0` when idle. Laravel Cloud injects database credentials (`DATABASE_URL` or `DB_HOST`/`DB_PORT`/`DB_DATABASE`/`DB_USERNAME`/`DB_PASSWORD`) and Stoke auto-wires TLS (`sslmode=require`).
2. **Laravel Cloud Object Storage** *(Recommended)*:
   - Attach a **Public bucket** for CMS media assets (auto-detected via `LARAVEL_CLOUD_DISK_CONFIG`, automatically added to Control Panel CSP `img-src`/`media-src`).
   - If you collect private visitor form file uploads (`storage_mode: private`), attach a separate **Private bucket** and set `STOKE_FORMS_UPLOAD_DISK=<private-disk-name>`. Stoke refuses to write private visitor uploads to a public bucket.
3. **Optional Scale-Out Resources**:
   - **Laravel Cloud Managed Reverb** — Enables live preview & co-editor presence (`BROADCAST_CONNECTION=reverb`).
   - **Laravel Cloud Managed Queues** — Set `QUEUE_CONNECTION=cloud` (or keep `QUEUE_CONNECTION=database` on a single Starter container with `./bin/stoke serve --worker`).
   - **Valkey / Redis** — Set `CACHE_STORE=redis` when running `>= 2` web replicas for shared Live Preview snapshots and distributed static HTML cache invalidation.

## 3. Environment Variables

```env
APP_ENV=production
APP_DEBUG=false
APP_KEY=base64:...            # generate locally with `stoke key:generate --show`
APP_URL=https://your-domain.example

# Operational drivers (Serverless Postgres)
SESSION_DRIVER=database
CACHE_STORE=database
QUEUE_CONNECTION=database

# Pure-HTTPS GitHub API Content Sync (no local .git or SSH binary required)
STOKE_GIT_ENABLED=true
STOKE_GIT_TRANSPORT=github_api
STOKE_GIT_REPOSITORY=owner/repo
STOKE_GIT_BRANCH=main
STOKE_GIT_AUTO_COMMIT=true
STOKE_GIT_AUTO_PUSH=true
STOKE_GIT_PUSH_MODE=direct    # or `pull_request` (recommended if `main` requires signed commits)
STOKE_GIT_AUTH_METHOD=github_app
STOKE_GIT_GITHUB_APP_ID=...
STOKE_GIT_GITHUB_INSTALLATION_ID=...
STOKE_GIT_GITHUB_APP_PRIVATE_KEY="-----BEGIN RSA PRIVATE KEY-----\n...\n-----END RSA PRIVATE KEY-----"
# Or use a fine-grained PAT (`Contents: Read and write` + `Pull requests: Read and write`):
# STOKE_GIT_AUTH_METHOD=pat
# STOKE_GIT_TOKEN=github_pat_...
```

> **Signed commits note:** GitHub's Git Data REST API creates unsigned commits when custom author metadata is supplied. If your repository enforces *"Require signed commits"* on `main`, set `STOKE_GIT_PUSH_MODE=pull_request` and squash-merge from GitHub.
"#
    )
}

const STARTER_PACKAGE_JSON: &str = r#"{
  "private": true,
  "type": "module",
  "engines": {
    "node": "^22.18.0 || ^24.11.0 || >=26.0.0"
  },
  "scripts": {
    "dev": "vp dev",
    "build": "vp build",
    "check": "vp check",
    "check:fix": "vp check --fix"
  },
  "devDependencies": {
    "@tailwindcss/typography": "^0.5.19",
    "@tailwindcss/vite": "^4.3.5",
    "laravel-vite-plugin": "^3.2.1",
    "tailwindcss": "^4.3.5",
    "vite": "npm:@voidzero-dev/vite-plus-core@^8.4.4001",
    "vite-plus": "^1.11.1"
  },
  "overrides": {
    "vite": "npm:@voidzero-dev/vite-plus-core@^8.4.4001"
  }
}
"#;

const STARTER_VITE_CONFIG_JS: &str = r#"import { defineConfig } from 'vite-plus';
import laravel from 'laravel-vite-plugin';
import tailwindcss from '@tailwindcss/vite';

export default defineConfig({
  plugins: [
    laravel({
      input: ['resources/css/site.css', 'resources/js/site.js'],
      refresh: ['templates/**', 'content/**'],
    }),
    tailwindcss(),
  ],
  fmt: {
    singleQuote: true,
    ignorePatterns: [
      'content/**',
      'blueprints/**',
      'fieldsets/**',
      'blocks/**',
      'config/**',
      'templates/**',
      '.agents/**',
      '.claude/**',
      'AGENTS.md',
      'CLAUDE.md',
      'herd.yml',
      'stoke.lock',
      'public/build/**',
      'dist/**',
      'storage/**',
    ],
  },
  lint: {
    ignorePatterns: ['.agents/**', '.claude/**', 'public/build/**', 'dist/**', 'storage/**'],
  },
});
"#;

const STARTER_SITE_CSS: &str = r##"@import 'tailwindcss';
@plugin "@tailwindcss/typography";

@source "../../templates/**/*.html";
@source "../../templates/**/*.jinja";
@source "../js/**/*.js";

@theme {
  --color-canvas: #fafafb;
  --color-surface: #ffffff;
  --color-ink: #1b1b1f;
  --color-muted: #56565f;
  --color-line: #e4e4e8;
  --color-accent: #1b1b1f;
  --color-signal: #ff5a4d;
  --font-sans: ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif;
  --font-mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
}

@layer base {
  html {
    color: var(--color-ink);
    background-color: var(--color-canvas);
    font-family: var(--font-sans);
    -webkit-font-smoothing: antialiased;
  }

  a {
    text-underline-offset: 3px;
  }
}
"##;

const STARTER_SITE_JS: &str = r#"// Stoke public site entry point (compiled by Vite+).
// Add vanilla ES modules here, or install progressive tools like Alpine.js or HTMX.

function initMobileNav() {
  const toggle = document.querySelector('[data-nav-toggle]');
  const menu = document.querySelector('[data-nav-menu]');
  if (!toggle || !menu) {
    return;
  }

  const setOpen = (open) => {
    toggle.setAttribute('aria-expanded', String(open));
    menu.classList.toggle('hidden', !open);
  };

  toggle.addEventListener('click', () => {
    const expanded = toggle.getAttribute('aria-expanded') === 'true';
    setOpen(!expanded);
  });

  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && toggle.getAttribute('aria-expanded') === 'true') {
      setOpen(false);
      toggle.focus();
    }
  });
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', initMobileNav, { once: true });
} else {
  initMobileNav();
}
"#;

const STARTER_PREBUILT_MANIFEST_JSON: &str = r#"{
  "resources/css/site.css": {
    "file": "assets/site-starter.css",
    "src": "resources/css/site.css",
    "isEntry": true
  },
  "resources/js/site.js": {
    "file": "assets/site-starter.js",
    "src": "resources/js/site.js",
    "isEntry": true
  }
}
"#;

/// Pre-compiled starter stylesheet covering every utility class and prose rule used by the
/// default templates so `stoke init && stoke serve` renders styled HTML before `npm install`.
const STARTER_PREBUILT_CSS: &str = r##"/* Pre-compiled starter stylesheet (replaced automatically by `npm run build` / `vp build`). */
:root {
  --color-canvas: #fafafb;
  --color-surface: #ffffff;
  --color-ink: #1b1b1f;
  --color-muted: #56565f;
  --color-line: #e4e4e8;
  --color-accent: #1b1b1f;
  --color-signal: #ff5a4d;
  --font-sans: ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  --font-mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
}
*, *::before, *::after { box-sizing: border-box; }
html { color: var(--color-ink); background-color: var(--color-canvas); font-family: var(--font-sans); line-height: 1.65; -webkit-font-smoothing: antialiased; }
body { margin: 0; min-height: 100vh; display: flex; flex-direction: column; }
a { color: inherit; text-underline-offset: 3px; }
.hidden { display: none; }
.flex { display: flex; }
.inline-flex { display: inline-flex; }
.grid { display: grid; }
.flex-1 { flex: 1 1 0%; }
.flex-col { flex-direction: column; }
.flex-wrap { flex-wrap: wrap; }
.items-center { align-items: center; }
.justify-between { justify-content: space-between; }
.justify-center { justify-content: center; }
.gap-2 { gap: 0.5rem; }
.gap-3 { gap: 0.75rem; }
.gap-4 { gap: 1rem; }
.gap-6 { gap: 1.5rem; }
.space-y-3 > :not(:first-child) { margin-top: 0.75rem; }
.space-y-4 > :not(:first-child) { margin-top: 1rem; }
.space-y-6 > :not(:first-child) { margin-top: 1.5rem; }
.space-y-8 > :not(:first-child) { margin-top: 2rem; }
.space-y-10 > :not(:first-child) { margin-top: 2.5rem; }
.mx-auto { margin-left: auto; margin-right: auto; }
.mt-1 { margin-top: 0.25rem; }
.mt-2 { margin-top: 0.5rem; }
.mt-3 { margin-top: 0.75rem; }
.mt-4 { margin-top: 1rem; }
.mt-6 { margin-top: 1.5rem; }
.mt-8 { margin-top: 2rem; }
.mb-0 { margin-bottom: 0; }
.w-full { width: 100%; }
.max-w-5xl { max-width: 64rem; }
.max-w-2xl { max-width: 42rem; }
.max-w-\[68ch\] { max-width: 68ch; }
.px-3 { padding-left: 0.75rem; padding-right: 0.75rem; }
.px-5 { padding-left: 1.25rem; padding-right: 1.25rem; }
.px-6 { padding-left: 1.5rem; padding-right: 1.5rem; }
.py-1\.5 { padding-top: 0.375rem; padding-bottom: 0.375rem; }
.py-2\.5 { padding-top: 0.625rem; padding-bottom: 0.625rem; }
.py-4 { padding-top: 1rem; padding-bottom: 1rem; }
.py-8 { padding-top: 2rem; padding-bottom: 2rem; }
.py-12 { padding-top: 3rem; padding-bottom: 3rem; }
.p-6 { padding: 1.5rem; }
.p-8 { padding: 2rem; }
.bg-canvas { background-color: var(--color-canvas); }
.bg-surface { background-color: var(--color-surface); }
.bg-accent { background-color: var(--color-accent); }
.text-ink { color: var(--color-ink); }
.text-muted { color: var(--color-muted); }
.text-white { color: #ffffff; }
.text-xs { font-size: 0.75rem; line-height: 1rem; }
.text-sm { font-size: 0.875rem; line-height: 1.25rem; }
.text-base { font-size: 1rem; line-height: 1.6rem; }
.text-lg { font-size: 1.125rem; line-height: 1.75rem; }
.text-xl { font-size: 1.25rem; line-height: 1.75rem; }
.text-2xl { font-size: 1.5rem; line-height: 2rem; }
.text-3xl { font-size: 1.875rem; line-height: 2.25rem; }
.text-4xl { font-size: 2.25rem; line-height: 2.5rem; }
.font-medium { font-weight: 500; }
.font-semibold { font-weight: 600; }
.font-bold { font-weight: 700; }
.tracking-tight { letter-spacing: -0.025em; }
.no-underline { text-decoration: none; }
.underline { text-decoration: underline; }
.border { border: 1px solid var(--color-line); }
.border-b { border-bottom: 1px solid var(--color-line); }
.border-t { border-top: 1px solid var(--color-line); }
.border-l-4 { border-left: 4px solid var(--color-accent); }
.border-line { border-color: var(--color-line); }
.border-signal { border-color: var(--color-signal); }
.rounded-lg { border-radius: 0.5rem; }
.rounded-xl { border-radius: 0.75rem; }
.rounded-2xl { border-radius: 1rem; }
.rounded-full { border-radius: 9999px; }
.shadow-xs { box-shadow: 0 1px 2px rgb(0 0 0 / 0.04); }
.transition-colors { transition: color 150ms ease, background-color 150ms ease, border-color 150ms ease; }
.hover\:text-ink:hover { color: var(--color-ink); }
.hover\:underline:hover { text-decoration: underline; }
.hover\:opacity-90:hover { opacity: 0.9; }
nav a[aria-current="page"] { color: var(--color-ink); font-weight: 600; }
.prose { max-width: 68ch; color: var(--color-ink); }
.prose h1, .prose h2, .prose h3 { letter-spacing: -0.02em; line-height: 1.25; margin-top: 1.75em; margin-bottom: 0.5em; }
.prose p, .prose ul, .prose ol { margin-top: 0; margin-bottom: 1rem; }
.prose ul, .prose ol { padding-left: 1.35rem; }
.prose code { font-family: var(--font-mono); font-size: 0.875em; background: #f2f2f5; padding: 0.15em 0.35em; border-radius: 0.25rem; }
.prose a { text-decoration: underline; }
@media (min-width: 640px) {
  .sm\:flex { display: flex; }
  .sm\:hidden { display: none; }
  .sm\:py-16 { padding-top: 4rem; padding-bottom: 4rem; }
  .sm\:p-10 { padding: 2.5rem; }
  .sm\:text-4xl { font-size: 2.25rem; line-height: 2.5rem; }
}
"##;

const BASE_LAYOUT_VITE_HTML: &str = r#"<!doctype html>
<html lang="{{ site.locale | default('en') }}">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <link rel="icon" type="image/svg+xml" href="{{ asset('favicon.svg') }}">
  {{ seo_head() }}
  {{ vite('resources/css/site.css', 'resources/js/site.js') }}
</head>
<body class="min-h-screen flex flex-col bg-canvas text-ink">
  <header class="border-b border-line bg-surface">
    <div class="mx-auto max-w-5xl px-6 py-4 flex items-center justify-between gap-4">
      <a class="font-bold tracking-tight text-ink no-underline" href="/">{{ globals.site.site_name | default(site.name) }}</a>
      <nav class="hidden sm:flex items-center gap-6" aria-label="Primary">
        {% for item in nav('main') %}
          <a class="text-sm font-medium text-muted hover:text-ink no-underline transition-colors" href="{{ item.url }}"{% if item.is_current %} aria-current="page"{% endif %}>{{ item.title }}</a>
        {% endfor %}
      </nav>
      <button
        type="button"
        class="sm:hidden inline-flex items-center justify-center rounded-lg border border-line bg-surface px-3 py-1.5 text-sm font-medium text-ink"
        data-nav-toggle
        aria-expanded="false"
        aria-controls="mobile-nav"
      >Menu</button>
    </div>
    <nav id="mobile-nav" class="hidden sm:hidden border-t border-line bg-surface px-6 py-4" data-nav-menu aria-label="Mobile">
      <div class="flex flex-col gap-3">
        {% for item in nav('main') %}
          <a class="text-sm font-medium text-muted hover:text-ink no-underline" href="{{ item.url }}"{% if item.is_current %} aria-current="page"{% endif %}>{{ item.title }}</a>
        {% endfor %}
      </div>
    </nav>
  </header>
  <main class="flex-1 w-full mx-auto max-w-5xl px-6 py-12 sm:py-16">
    {% block content %}{% endblock %}
  </main>
  <footer class="border-t border-line py-8 text-sm text-muted">
    <div class="mx-auto max-w-5xl px-6 space-y-3">
      {% if globals.site.tagline %}<p class="mb-0">{{ globals.site.tagline }}</p>{% endif %}
      {% if globals.site.footer_note %}<p class="mb-0">{{ globals.site.footer_note }}</p>{% endif %}
    </div>
  </footer>
</body>
</html>
"#;

const BASE_LAYOUT_STATIC_HTML: &str = r#"<!doctype html>
<html lang="{{ site.locale | default('en') }}">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <link rel="icon" type="image/svg+xml" href="{{ asset('favicon.svg') }}">
  {{ seo_head() }}
  <link rel="stylesheet" href="{{ asset('css/site.css') }}">
</head>
<body class="min-h-screen flex flex-col bg-canvas text-ink">
  <header class="border-b border-line bg-surface">
    <div class="mx-auto max-w-5xl px-6 py-4 flex flex-wrap items-center justify-between gap-4">
      <a class="font-bold tracking-tight text-ink no-underline" href="/">{{ globals.site.site_name | default(site.name) }}</a>
      <nav class="flex flex-wrap items-center gap-6" aria-label="Primary">
        {% for item in nav('main') %}
          <a class="text-sm font-medium text-muted hover:text-ink no-underline transition-colors" href="{{ item.url }}"{% if item.is_current %} aria-current="page"{% endif %}>{{ item.title }}</a>
        {% endfor %}
      </nav>
    </div>
  </header>
  <main class="flex-1 w-full mx-auto max-w-5xl px-6 py-12 sm:py-16">
    {% block content %}{% endblock %}
  </main>
  <footer class="border-t border-line py-8 text-sm text-muted">
    <div class="mx-auto max-w-5xl px-6 space-y-3">
      {% if globals.site.tagline %}<p class="mb-0">{{ globals.site.tagline }}</p>{% endif %}
      {% if globals.site.footer_note %}<p class="mb-0">{{ globals.site.footer_note }}</p>{% endif %}
    </div>
  </footer>
</body>
</html>
"#;

fn render_home_template(has_agency: bool) -> String {
    let work_section = if has_agency {
        r#"
  {% set projects = collection('case_studies', sort='title:asc', limit=3) %}
  {% if projects %}
  <section class="space-y-4" aria-labelledby="featured-work">
    <h2 id="featured-work" class="text-2xl font-semibold tracking-tight text-ink">Featured Work</h2>
    <div class="grid gap-4">
      {% for project in projects %}
        <article class="rounded-xl border border-line bg-surface p-6 shadow-xs" {{ stoke_entry(project) }}>
          <h3 class="text-lg font-semibold tracking-tight"><a class="no-underline hover:underline" href="{{ project.uri }}">{{ project.title }}</a></h3>
          <p class="mt-2 text-sm text-muted mb-0">{{ project.summary }}</p>
        </article>
      {% endfor %}
    </div>
  </section>
  {% endif %}
"#
    } else {
        ""
    };
    format!(
        r#"{{% extends "layouts/base.html" %}}

{{% block content %}}
<div class="space-y-10">
  <div class="space-y-6">
    {{{{ render_blocks(entry.blocks) }}}}
  </div>
  {{% if entry.summary %}}
  <p class="prose max-w-[68ch] text-base text-muted" {{{{ stoke_field('summary') }}}}>{{{{ entry.summary }}}}</p>
  {{% endif %}}
{work_section}
  {{% set recent = collection('articles', sort='published_at:desc', limit=3) %}}
  {{% if recent %}}
  <section class="space-y-4" aria-labelledby="latest-articles">
    <h2 id="latest-articles" class="text-2xl font-semibold tracking-tight text-ink">Latest Articles</h2>
    <div class="grid gap-4">
      {{% for post in recent %}}
        <article class="rounded-xl border border-line bg-surface p-6 shadow-xs" {{{{ stoke_entry(post) }}}}>
          <h3 class="text-lg font-semibold tracking-tight"><a class="no-underline hover:underline" href="{{{{ post.uri }}}}">{{{{ post.title | widont }}}}</a></h3>
          {{% if post.excerpt %}}<p class="mt-2 text-sm text-muted mb-0">{{{{ post.excerpt }}}}</p>{{% endif %}}
        </article>
      {{% endfor %}}
    </div>
  </section>
  {{% endif %}}
</div>
{{% endblock %}}
"#
    )
}

const PAGE_SHOW_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<article class="space-y-8">
  <header class="space-y-3">
    <h1 class="text-3xl sm:text-4xl font-bold tracking-tight text-ink" {{ stoke_field('title') }}>{{ entry.title | widont }}</h1>
    {% if entry.summary %}<p class="text-lg text-muted max-w-2xl mb-0" {{ stoke_field('summary') }}>{{ entry.summary }}</p>{% endif %}
  </header>
  {% if entry.blocks %}
    <div class="space-y-6">
      {{ render_blocks(entry.blocks) }}
    </div>
  {% endif %}
  {% if entry.body and entry.body.html %}
    <div class="prose max-w-[68ch]" {{ stoke_field('body') }}>
      {{ entry.body.html | safe }}
    </div>
  {% elif entry.body_html %}
    <div class="prose max-w-[68ch]" {{ stoke_field('body') }}>
      {{ entry.body_html | safe }}
    </div>
  {% endif %}
</article>
{% endblock %}
"#;

const ARTICLES_INDEX_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<section class="space-y-6">
  <h1 class="text-3xl sm:text-4xl font-bold tracking-tight text-ink">{{ collection.title }}</h1>
  {% set posts = collection('articles', sort='published_at:desc', limit=20) %}
  <div class="grid gap-4">
    {% for post in posts %}
      <article class="rounded-xl border border-line bg-surface p-6 shadow-xs">
        <h2 class="text-xl font-semibold tracking-tight"><a class="no-underline hover:underline" href="{{ post.uri }}">{{ post.title | widont }}</a></h2>
        {% if post.published_at %}
          <p class="mt-1 text-xs text-muted"><time datetime="{{ post.published_at }}">{{ post.published_at | date_format("%B %-d, %Y") }}</time></p>
        {% endif %}
        {% if post.excerpt %}<p class="mt-3 text-sm text-muted mb-0">{{ post.excerpt }}</p>{% endif %}
      </article>
    {% endfor %}
  </div>
</section>
{% endblock %}
"#;

fn render_article_show_template(has_tags: bool) -> String {
    let tags_block = if has_tags {
        r#"    {% if entry.tags %}
      <p class="flex flex-wrap gap-2 text-sm text-muted" {{ stoke_field('tags') }}>
        {% for tag in entry.tags %}
          <a class="rounded-full border border-line bg-surface px-3 py-1.5 text-xs font-medium no-underline hover:text-ink" href="{{ tag.uri }}">#{{ tag.title }}</a>
        {% endfor %}
      </p>
    {% endif %}
"#
    } else {
        ""
    };
    format!(
        r#"{{% extends "layouts/base.html" %}}

{{% block content %}}
<article class="prose max-w-[68ch] space-y-6">
  <header class="space-y-3">
    <h1 class="text-3xl sm:text-4xl font-bold tracking-tight text-ink" {{{{ stoke_field('title') }}}}>{{{{ entry.title | widont }}}}</h1>
    {{% if entry.published_at %}}
      <p class="text-sm text-muted"><time datetime="{{{{ entry.published_at }}}}" {{{{ stoke_field('published_at') }}}}>{{{{ entry.published_at | date_format("%B %-d, %Y") }}}}</time></p>
    {{% endif %}}
    {{% if entry.excerpt %}}<p class="text-lg text-muted" {{{{ stoke_field('excerpt') }}}}>{{{{ entry.excerpt }}}}</p>{{% endif %}}
{tags_block}  </header>
  {{% if entry.body and entry.body.html %}}
  <div {{{{ stoke_field('body') }}}}>
    {{{{ entry.body.html | safe }}}}
  </div>
  {{% elif entry.body_html %}}
  <div {{{{ stoke_field('body') }}}}>
    {{{{ entry.body_html | safe }}}}
  </div>
  {{% endif %}}
  <p class="mt-8 text-sm"><a class="underline" href="/articles">Back to all articles</a></p>
</article>
{{% endblock %}}
"#
    )
}

const BLOCK_HERO_HTML: &str = r#"<section class="rounded-2xl border border-line bg-surface p-8 sm:p-10 shadow-xs block-hero" data-block-id="{{ block.id }}">
  <h1 class="text-3xl sm:text-4xl font-bold tracking-tight text-ink">{{ values.heading | widont }}</h1>
  {% if values.lead %}<p class="mt-3 text-lg text-muted max-w-2xl">{{ values.lead }}</p>{% endif %}
  {% if values.cta_label and values.cta_url %}
    <p class="mt-6 mb-0"><a class="inline-flex items-center rounded-lg bg-accent px-5 py-2.5 text-sm font-semibold text-white no-underline hover:opacity-90 transition-colors" href="{{ values.cta_url }}">{{ values.cta_label }}</a></p>
  {% endif %}
</section>
"#;

const BLOCK_CALLOUT_HTML: &str = r#"<aside class="rounded-xl border border-line border-l-4 border-signal bg-surface p-6 shadow-xs block-callout" data-block-id="{{ block.id }}" data-tone="{{ values.tone | default('info') }}">
  <h2 class="text-lg font-semibold tracking-tight text-ink">{{ values.title }}</h2>
  <div class="mt-2 prose max-w-[68ch] text-sm text-muted">{% if values.body is mapping %}{{ values.body.html | safe }}{% elif values.body %}{{ values.body | markdown }}{% endif %}</div>
</aside>
"#;

const BLOCK_FEATURE_GRID_HTML: &str = r#"<section class="rounded-xl border border-line bg-surface p-6 shadow-xs block-feature-grid" data-block-id="{{ block.id }}">
  <h2 class="text-xl font-semibold tracking-tight text-ink">{{ values.heading | widont }}</h2>
  {% if values.summary %}<p class="mt-2 text-sm text-muted">{{ values.summary }}</p>{% endif %}
  <div class="mt-4 prose max-w-[68ch] text-sm">{% if values.highlights is mapping %}{{ values.highlights.html | safe }}{% elif values.highlights %}{{ values.highlights | markdown }}{% endif %}</div>
</section>
"#;

const TAGS_INDEX_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<section class="space-y-6">
  <h1 class="text-3xl sm:text-4xl font-bold tracking-tight text-ink">{{ taxonomy.title }}</h1>
  <ul class="flex flex-wrap gap-3">
    {% for item in taxonomy('tags') %}
      <li><a class="inline-flex rounded-full border border-line bg-surface px-3 py-1.5 text-sm font-medium no-underline hover:underline" href="{{ item.uri }}">{{ item.title }}</a></li>
    {% endfor %}
  </ul>
</section>
{% endblock %}
"#;

const TAGS_TERM_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<section class="space-y-6">
  <header class="space-y-2">
    <h1 class="text-3xl sm:text-4xl font-bold tracking-tight text-ink">{{ term.title }}</h1>
    {% if term.description %}<p class="text-base text-muted mb-0">{{ term.description }}</p>{% endif %}
  </header>
  {% set tagged = collection('articles', taxonomy='tags', term=term.slug, sort='published_at:desc') %}
  <div class="grid gap-4">
    {% for post in tagged %}
      <article class="rounded-xl border border-line bg-surface p-6 shadow-xs">
        <h2 class="text-xl font-semibold tracking-tight"><a class="no-underline hover:underline" href="{{ post.uri }}">{{ post.title }}</a></h2>
        {% if post.excerpt %}<p class="mt-2 text-sm text-muted mb-0">{{ post.excerpt }}</p>{% endif %}
      </article>
    {% endfor %}
  </div>
  <p class="text-sm"><a class="underline" href="/tags">All tags</a></p>
</section>
{% endblock %}
"#;

const CASE_STUDIES_INDEX_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<section class="space-y-6">
  <h1 class="text-3xl sm:text-4xl font-bold tracking-tight text-ink">{{ collection.title }}</h1>
  {% set items = collection('case_studies', sort='title:asc', limit=20) %}
  <div class="grid gap-4">
    {% for item in items %}
      <article class="rounded-xl border border-line bg-surface p-6 shadow-xs">
        <h2 class="text-xl font-semibold tracking-tight"><a class="no-underline hover:underline" href="{{ item.uri }}">{{ item.title | widont }}</a></h2>
        <p class="mt-1 text-sm text-ink"><strong>{{ item.client }}</strong> — {{ item.outcome }}</p>
        <p class="mt-2 text-sm text-muted mb-0">{{ item.summary }}</p>
      </article>
    {% endfor %}
  </div>
</section>
{% endblock %}
"#;

const CASE_STUDIES_SHOW_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<article class="space-y-8">
  <header class="space-y-3">
    <h1 class="text-3xl sm:text-4xl font-bold tracking-tight text-ink" {{ stoke_field('title') }}>{{ entry.title | widont }}</h1>
    <p class="text-sm text-ink"><strong {{ stoke_field('client') }}>{{ entry.client }}</strong> — <span {{ stoke_field('outcome') }}>{{ entry.outcome }}</span></p>
    <p class="text-lg text-muted max-w-2xl mb-0" {{ stoke_field('summary') }}>{{ entry.summary }}</p>
  </header>
  {% if entry.blocks %}
    <div class="space-y-6">
      {{ render_blocks(entry.blocks) }}
    </div>
  {% endif %}
  {% if entry.body and entry.body.html %}
  <div class="prose max-w-[68ch]" {{ stoke_field('body') }}>
    {{ entry.body.html | safe }}
  </div>
  {% elif entry.body_html %}
  <div class="prose max-w-[68ch]" {{ stoke_field('body') }}>
    {{ entry.body_html | safe }}
  </div>
  {% endif %}
  <p class="text-sm"><a class="underline" href="/work">Back to Case Studies</a></p>
</article>
{% endblock %}
"#;

const ERROR_404_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<section class="prose max-w-[68ch] space-y-4">
  <h1 class="text-3xl font-bold tracking-tight text-ink">Page Not Found</h1>
  <p class="text-base text-muted">The page you requested could not be found.</p>
  <p class="text-sm"><a class="underline" href="/">Return home</a></p>
</section>
{% endblock %}
"#;

const MCP_JSON: &str = r#"{
  "mcpServers": {
    "stoke": {
      "command": "stoke",
      "args": ["mcp"]
    }
  }
}
"#;

const HERD_YML: &str = r#"app_server:
  command: stoke serve --port {{port}}
"#;

fn render_agents_md(
    clean_name: &str,
    preset: ScaffoldPreset,
    frontend: ScaffoldFrontend,
) -> String {
    let frontend_row = match frontend {
        ScaffoldFrontend::Vite => {
            "| `resources/css/site.css`, `resources/js/site.js` | Public site Tailwind CSS v4 & progressive JS entries compiled by Vite+ (`vite.config.js`). |\n| `public/` | Static site files (`favicon.svg`) and compiled Vite+ output (`public/build/`, gitignored). |"
        }
        ScaffoldFrontend::None => {
            "| `public/css/site.css`, `public/` | Static site stylesheet and public assets served directly without a Node build step. |"
        }
    };
    let dev_cmd = match frontend {
        ScaffoldFrontend::Vite => {
            "- `stoke dev` — Run `stoke serve` and Vite+ (`npm run dev` / `vp dev`) together with HMR.\n- `npm run build` / `npm run check` — Build production Tailwind v4 + JS assets (`public/build/`) or lint/format with Vite+."
        }
        ScaffoldFrontend::None => "- `stoke serve` — Start the local Stoke HTTP server with live content/template reload.",
    };
    format!(
        r#"# {clean_name} — Stoke CMS Agent Guide

> Initialized with `stoke init --preset {preset} --frontend {frontend}`. Keep this file concise; load domain skills from `.agents/skills/` on demand.

## Directory Map

| Path | Role |
| :--- | :--- |
| `config/stoke.yaml` | Brand, sites, media presets, storage, git, cache, and MCP security settings. |
| `stoke.lock` | Pinned Stoke CMS version and locked addons (commit to Git). |
| `blueprints/` | YAML 1.2 schemas for collections, taxonomies, and globals (compiled to JSON Schema 2020-12). |
| `fieldsets/` | Reusable field groups imported via `import:` (e.g. `fieldsets/seo.yaml`). |
| `blocks/` | Global Replicator and Aesop block schemas (e.g. `blocks/hero.yaml`). |
| `content/` | Flat-file Markdown entries, taxonomy terms, globals, and navigation/page trees. |
| `templates/` | Server-rendered MiniJinja HTML layouts, pages, and `blocks/*.html` partials. |
{frontend_row}
| `storage/app/public/assets/` | Uploaded media files and `.meta/<filename>.yaml` sidecars. |

## Essential CLI Commands

{dev_cmd}
- `stoke validate --strict` — Validate YAML syntax, Blueprints, content, templates, static assets, and internal links.
- `stoke build --static --clean --out dist` — Export static HTML, SEO feeds, `/img/*` derivatives, and `public/` assets.
- `stoke mcp` (or `--draft-only` / `--read-only`) — Start the embedded `stdio` MCP server (`.mcp.json`).
- `stoke token:create --name "<agent>" --scopes "mcp:read,mcp:write" --draft-only` — Mint a scoped HTTP `/mcp` PAT.
- `stoke version [--json] [--check]` — Show installed binary version, site `stoke.lock` version, and locked addons.
- `stoke upgrade [--dry-run] [--site-only] [--sync-scaffold]` — Upgrade the `stoke` binary and site workspace (migrations, Agent Skills, `stoke.lock`, search index, validation).
- `stoke skills:sync` — Refresh `.agents/skills/stoke-*/SKILL.md` after upgrading Stoke.

## Mandatory MCP Workflow

Prefer Stoke's embedded MCP tools over manual file edits so Blueprint validation, atomic writes, graph reloads, and audit logs run automatically:

1. **Discover:** Call `get_site_map` and `list_blueprints` before editing schemas or content.
2. **Schema-first authoring:** Call `get_blueprint_json_schema` before calling `upsert_entry`, `upsert_global`, or `upsert_navigation`.
3. **Templates:** Use `scaffold_template` so templates compile-check before writing.
4. **Always verify before finishing:** Run `validate_project(scope="all")`, `render_route_preview(uri=...)`, and `check_broken_links()` (or `stoke validate --strict`).

## Skill Routing Table (Load on Demand)

Read only the skill matching your current task before making edits:

| Task Scope | Skill File |
| :--- | :--- |
| Workspace layout, `config/stoke.yaml`, routing, CLI, MCP transports | `.agents/skills/stoke-architecture/SKILL.md` |
| Blueprints, fieldsets, global blocks, 20 fieldtypes, `show_when`, validation | `.agents/skills/stoke-blueprints/SKILL.md` |
| MiniJinja templates, Data Cascade, filters, global functions, `vite()`/`asset()`, `stoke_field()`/`stoke_block()` | `.agents/skills/stoke-templating/SKILL.md` |
| Collections, taxonomies, globals, navs, structured trees, multi-site entries | `.agents/skills/stoke-content-modeling/SKILL.md` |
| Media assets, `.meta/*.yaml`, focal points, `/img/*`, `seo_head()`, sitemaps | `.agents/skills/stoke-media-seo/SKILL.md` |
| Control Panel React/Inertia, 3-layer design tokens, Reverb, Durable Workflows | `.agents/skills/stoke-control-panel/SKILL.md` |

## Safety Invariants

- Never edit `storage/stoke.sqlite` directly; use CLI commands, CP routes, or MCP tools.
- Never use YAML anchors/aliases (`&`/`*`) or merge keys (`<<`) in schemas or frontmatter.
- Never inject Control Panel React/Inertia bundles into public `templates/layouts/base.html`; load site assets with `vite()` or `asset()`.
"#
    )
}

const CLAUDE_MD: &str = r#"@AGENTS.md

## Critical Safety Invariants

- Read the matching `.agents/skills/<name>/SKILL.md` file before editing Blueprints, templates, content, media/SEO, or Control Panel code.
- Never edit `storage/stoke.sqlite` manually; operational tables are managed strictly by Stoke runtime and CLI commands.
- Never bypass Blueprint or template validation: prefer MCP tools (`upsert_entry`, `create_blueprint`, `scaffold_template`) and always run `validate_project` + `render_route_preview` (or `stoke validate --strict`) before finishing.
- Never print non-JSON-RPC output to `stdout` when running `stoke mcp`.
"#;
