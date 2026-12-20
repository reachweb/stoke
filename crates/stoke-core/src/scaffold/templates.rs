//! Starter workspace file generators for `stoke init` (`T3.7`).
//!
//! Produces deterministic, YAML 1.2 compliant, Zero-JS starter projects across all three presets
//! (`minimal`, `editorial`, `agency`) that pass `stoke validate --strict` with zero errors and
//! zero warnings out of the box.

use crate::scaffold::ScaffoldPreset;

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
/// which are written from [`crate::scaffold::skills::EMBEDDED_SKILLS`]).
#[must_use]
pub fn build_starter_files(site_name: &str, preset: ScaffoldPreset) -> Vec<ScaffoldFile> {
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

    // 5. Clean Zero-JS MiniJinja Templates
    files.push(ScaffoldFile::new("templates/layouts/base.html", BASE_LAYOUT_HTML));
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

    // 6. Cross-Agent AI Workspace & Local Server Files (`R3.1 §5.3–5.4`)
    files.push(ScaffoldFile::new(".mcp.json", MCP_JSON));
    files.push(ScaffoldFile::new("herd.yml", HERD_YML));
    files.push(ScaffoldFile::new("AGENTS.md", render_agents_md(&clean_name, preset)));
    files.push(ScaffoldFile::new("CLAUDE.md", CLAUDE_MD));

    files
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

    format!(
        r#"---
id: {HOME_ENTRY_ID}
blueprint: collections/pages/page
title: {quoted_name}
slug: home
status: published
published_at: 2025-01-10T09:00:00Z
summary: Welcome to {clean_name}.
blocks:
  - id: 01JFA000000000000000000101
    type: hero
    enabled: true
    heading: Welcome to {clean_name}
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
    format!(
        r#"---
id: {ABOUT_ENTRY_ID}
blueprint: collections/pages/page
title: About
slug: about
status: published
published_at: 2025-01-11T09:00:00Z
summary: Learn how {clean_name} structures content, blueprints, and templates with Stoke CMS.
blocks:
  - id: 01JFA000000000000000000110
    type: callout
    enabled: true
    title: Flat-File Simplicity at Rust Speed
    body: Every page, article, blueprint, and template lives in Git as clean YAML, Markdown, and MiniJinja HTML.
    tone: info
seo_title: "About"
seo_description: "About {clean_name} and its Stoke CMS architecture."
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
    format!(
        r#"---
id: {ARTICLE_WELCOME_ID}
blueprint: collections/articles/article
title: Welcome to Stoke CMS
slug: welcome-to-stoke
status: published
published_at: 2025-01-15T09:00:00Z
excerpt: Get started with {clean_name}, deterministic YAML Blueprints, and Zero-JS MiniJinja delivery.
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
published_at: 2025-02-01T09:00:00Z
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
published_at: 2025-02-10T09:00:00Z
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

const BASE_LAYOUT_HTML: &str = r#"<!doctype html>
<html lang="{{ site.locale | default('en') }}">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  {{ seo_head() }}
  <style>
    :root { --bg: #FAFAFB; --surface: #FFFFFF; --ink: #1B1B1F; --muted: #56565F; --border: #E4E4E8; --accent: #1B1B1F; }
    * { box-sizing: border-box; }
    body { margin: 0; font-family: system-ui, -apple-system, sans-serif; background: var(--bg); color: var(--ink); line-height: 1.65; }
    a { color: var(--accent); text-underline-offset: 3px; }
    .container { max-width: 72rem; margin: 0 auto; padding-inline: 1.5rem; }
    header.site-header { border-bottom: 1px solid var(--border); background: var(--surface); }
    header.site-header .inner { display: flex; justify-content: space-between; align-items: center; padding-block: 1rem; gap: 1rem; }
    .brand { font-weight: 700; text-decoration: none; color: var(--ink); }
    nav.primary { display: flex; gap: 1.25rem; flex-wrap: wrap; }
    nav.primary a { text-decoration: none; color: var(--muted); font-weight: 500; }
    nav.primary a[aria-current="page"] { color: var(--ink); font-weight: 700; }
    main { padding-block: 3rem 4rem; }
    .prose { max-width: 68ch; }
    .card { border: 1px solid var(--border); background: var(--surface); border-radius: 0.75rem; padding: 1.5rem; margin-bottom: 1.25rem; }
    .cta { display: inline-block; padding: 0.65rem 1.25rem; background: var(--accent); color: #fff; border-radius: 0.5rem; text-decoration: none; font-weight: 600; }
    footer.site-footer { border-top: 1px solid var(--border); padding: 2rem 0; color: var(--muted); font-size: 0.9rem; }
  </style>
</head>
<body>
  <header class="site-header">
    <div class="container inner">
      <a class="brand" href="/">{{ globals.site.site_name | default(site.name) }}</a>
      <nav class="primary" aria-label="Primary">
        {% for item in nav('main') %}
          <a href="{{ item.url }}"{% if item.is_current %} aria-current="page"{% endif %}>{{ item.title }}</a>
        {% endfor %}
      </nav>
    </div>
  </header>
  <main class="container">
    {% block content %}{% endblock %}
  </main>
  <footer class="site-footer">
    <div class="container">
      <p>{{ globals.site.tagline | default('') }}</p>
      <p>{{ globals.site.footer_note | default('') }}</p>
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
  <section aria-labelledby="featured-work">
    <h2 id="featured-work">Featured Work</h2>
    {% for project in projects %}
      <article class="card">
        <h3><a href="{{ project.uri }}">{{ project.title }}</a></h3>
        <p>{{ project.summary }}</p>
      </article>
    {% endfor %}
  </section>
  {% endif %}
"#
    } else {
        ""
    };
    format!(
        r#"{{% extends "layouts/base.html" %}}

{{% block content %}}
  {{{{ render_blocks(entry.blocks) }}}}
  {{% if entry.summary %}}
  <p class="prose" {{{{ stoke_field('summary') }}}}>{{{{ entry.summary }}}}</p>
  {{% endif %}}
{work_section}
  {{% set recent = collection('articles', sort='published_at:desc', limit=3) %}}
  {{% if recent %}}
  <section aria-labelledby="latest-articles">
    <h2 id="latest-articles">Latest Articles</h2>
    {{% for post in recent %}}
      <article class="card">
        <h3><a href="{{{{ post.uri }}}}">{{{{ post.title | widont }}}}</a></h3>
        {{% if post.excerpt %}}<p>{{{{ post.excerpt }}}}</p>{{% endif %}}
      </article>
    {{% endfor %}}
  </section>
  {{% endif %}}
{{% endblock %}}
"#
    )
}

const PAGE_SHOW_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<article>
  <header>
    <h1 {{ stoke_field('title') }}>{{ entry.title | widont }}</h1>
    {% if entry.summary %}<p {{ stoke_field('summary') }}>{{ entry.summary }}</p>{% endif %}
  </header>
  {% if entry.blocks %}
    {{ render_blocks(entry.blocks) }}
  {% endif %}
  {% if entry.body and entry.body.html %}
    <div class="prose" {{ stoke_field('body') }}>
      {{ entry.body.html | safe }}
    </div>
  {% elif entry.body_html %}
    <div class="prose" {{ stoke_field('body') }}>
      {{ entry.body_html | safe }}
    </div>
  {% endif %}
</article>
{% endblock %}
"#;

const ARTICLES_INDEX_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<section>
  <h1>{{ collection.title }}</h1>
  {% set posts = collection('articles', sort='published_at:desc', limit=20) %}
  {% for post in posts %}
    <article class="card">
      <h2><a href="{{ post.uri }}">{{ post.title | widont }}</a></h2>
      {% if post.published_at %}
        <p><time datetime="{{ post.published_at }}">{{ post.published_at | date_format("%B %-d, %Y") }}</time></p>
      {% endif %}
      {% if post.excerpt %}<p>{{ post.excerpt }}</p>{% endif %}
    </article>
  {% endfor %}
</section>
{% endblock %}
"#;

fn render_article_show_template(has_tags: bool) -> String {
    let tags_block = if has_tags {
        r#"    {% if entry.tags %}
      <p {{ stoke_field('tags') }}>
        {% for tag in entry.tags %}
          <a href="{{ tag.uri }}">#{{ tag.title }}</a>{% if not loop.last %}, {% endif %}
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
<article class="prose">
  <header>
    <h1 {{{{ stoke_field('title') }}}}>{{{{ entry.title | widont }}}}</h1>
    {{% if entry.published_at %}}
      <p><time datetime="{{{{ entry.published_at }}}}" {{{{ stoke_field('published_at') }}}}>{{{{ entry.published_at | date_format("%B %-d, %Y") }}}}</time></p>
    {{% endif %}}
    {{% if entry.excerpt %}}<p {{{{ stoke_field('excerpt') }}}}>{{{{ entry.excerpt }}}}</p>{{% endif %}}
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
  <p><a href="/articles">Back to all articles</a></p>
</article>
{{% endblock %}}
"#
    )
}

const BLOCK_HERO_HTML: &str = r#"<section class="card block-hero" data-block-id="{{ block.id }}">
  <h1>{{ values.heading | widont }}</h1>
  {% if values.lead %}<p>{{ values.lead }}</p>{% endif %}
  {% if values.cta_label and values.cta_url %}
    <p><a class="cta" href="{{ values.cta_url }}">{{ values.cta_label }}</a></p>
  {% endif %}
</section>
"#;

const BLOCK_CALLOUT_HTML: &str = r#"<aside class="card block-callout" data-block-id="{{ block.id }}" data-tone="{{ values.tone | default('info') }}">
  <h2>{{ values.title }}</h2>
  <div class="prose">{{ values.body | markdown }}</div>
</aside>
"#;

const BLOCK_FEATURE_GRID_HTML: &str = r#"<section class="card block-feature-grid" data-block-id="{{ block.id }}">
  <h2>{{ values.heading | widont }}</h2>
  {% if values.summary %}<p>{{ values.summary }}</p>{% endif %}
  <div class="prose">{{ values.highlights | markdown }}</div>
</section>
"#;

const TAGS_INDEX_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<section>
  <h1>{{ taxonomy.title }}</h1>
  <ul>
    {% for item in taxonomy('tags') %}
      <li><a href="{{ item.uri }}">{{ item.title }}</a></li>
    {% endfor %}
  </ul>
</section>
{% endblock %}
"#;

const TAGS_TERM_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<section>
  <h1>{{ term.title }}</h1>
  {% if term.description %}<p>{{ term.description }}</p>{% endif %}
  {% set tagged = collection('articles', taxonomy='tags', term=term.slug, sort='published_at:desc') %}
  {% for post in tagged %}
    <article class="card">
      <h2><a href="{{ post.uri }}">{{ post.title }}</a></h2>
      {% if post.excerpt %}<p>{{ post.excerpt }}</p>{% endif %}
    </article>
  {% endfor %}
  <p><a href="/tags">All tags</a></p>
</section>
{% endblock %}
"#;

const CASE_STUDIES_INDEX_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<section>
  <h1>{{ collection.title }}</h1>
  {% set items = collection('case_studies', sort='title:asc', limit=20) %}
  {% for item in items %}
    <article class="card">
      <h2><a href="{{ item.uri }}">{{ item.title | widont }}</a></h2>
      <p><strong>{{ item.client }}</strong> — {{ item.outcome }}</p>
      <p>{{ item.summary }}</p>
    </article>
  {% endfor %}
</section>
{% endblock %}
"#;

const CASE_STUDIES_SHOW_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<article class="prose">
  <header>
    <h1 {{ stoke_field('title') }}>{{ entry.title | widont }}</h1>
    <p><strong {{ stoke_field('client') }}>{{ entry.client }}</strong> — <span {{ stoke_field('outcome') }}>{{ entry.outcome }}</span></p>
    <p {{ stoke_field('summary') }}>{{ entry.summary }}</p>
  </header>
  {% if entry.blocks %}
    {{ render_blocks(entry.blocks) }}
  {% endif %}
  {% if entry.body and entry.body.html %}
  <div {{ stoke_field('body') }}>
    {{ entry.body.html | safe }}
  </div>
  {% elif entry.body_html %}
  <div {{ stoke_field('body') }}>
    {{ entry.body_html | safe }}
  </div>
  {% endif %}
  <p><a href="/work">Back to Case Studies</a></p>
</article>
{% endblock %}
"#;

const ERROR_404_HTML: &str = r#"{% extends "layouts/base.html" %}

{% block content %}
<section class="prose">
  <h1>Page Not Found</h1>
  <p>The page you requested could not be found.</p>
  <p><a href="/">Return home</a></p>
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

fn render_agents_md(clean_name: &str, preset: ScaffoldPreset) -> String {
    format!(
        r#"# {clean_name} — Stoke CMS Agent Guide

> Initialized with `stoke init --preset {preset}`. Keep this file concise; load domain skills from `.agents/skills/` on demand.

## Directory Map

| Path | Role |
| :--- | :--- |
| `config/stoke.yaml` | Brand, sites, media presets, storage, git, cache, and MCP security settings. |
| `blueprints/` | YAML 1.2 schemas for collections, taxonomies, and globals (compiled to JSON Schema 2020-12). |
| `fieldsets/` | Reusable field groups imported via `import:` (e.g. `fieldsets/seo.yaml`). |
| `blocks/` | Global Replicator and Aesop block schemas (e.g. `blocks/hero.yaml`). |
| `content/` | Flat-file Markdown entries, taxonomy terms, globals, and navigation/page trees. |
| `templates/` | Zero-JS server-rendered MiniJinja HTML layouts, pages, and `blocks/*.html` partials. |
| `storage/app/public/assets/` | Uploaded media files and `.meta/<filename>.yaml` sidecars. |

## Essential CLI Commands

- `stoke validate --strict` — Validate YAML syntax, Blueprints, content, templates, and internal links.
- `stoke mcp` (or `--draft-only` / `--read-only`) — Start the embedded `stdio` MCP server (`.mcp.json`).
- `stoke token:create --name "<agent>" --scopes "mcp:read,mcp:write" --draft-only` — Mint a scoped HTTP `/mcp` PAT.
- `stoke skills:sync` — Refresh `.agents/skills/stoke-*/SKILL.md` after upgrading Stoke.
- `laravel dev` — Run the local Rust web server and Vite dev server together.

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
| Blueprints, fieldsets, global blocks, 18 fieldtypes, `show_when`, validation | `.agents/skills/stoke-blueprints/SKILL.md` |
| MiniJinja templates, Data Cascade, filters, global functions, block partials | `.agents/skills/stoke-templating/SKILL.md` |
| Collections, taxonomies, globals, navs, structured trees, multi-site entries | `.agents/skills/stoke-content-modeling/SKILL.md` |
| Media assets, `.meta/*.yaml`, focal points, `/img/*`, `seo_head()`, sitemaps | `.agents/skills/stoke-media-seo/SKILL.md` |
| Control Panel React/Inertia, 3-layer design tokens, Reverb, Durable Workflows | `.agents/skills/stoke-control-panel/SKILL.md` |

## Safety Invariants

- Never edit `storage/stoke.sqlite` directly; use CLI commands, CP routes, or MCP tools.
- Never use YAML anchors/aliases (`&`/`*`) or merge keys (`<<`) in schemas or frontmatter.
- Never inject SPA/React `<script>` bundles into public `templates/layouts/base.html`.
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
